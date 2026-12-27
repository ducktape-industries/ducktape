use std::time::{Duration, SystemTime, UNIX_EPOCH};

use abi::chain::ANCHOR_WINDOW;
use chain_frame::block::{BLOCK_BYTES, Load};
use commonware_consensus::types::{Epoch, Round, View};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};

use super::{End, FIRST, HELD_BACK, Line};
use crate::{Cadence, Timeouts};

const BLOCK_TIME: u64 = 1_000;
/// What a view gives its leader, and so what a block takes at most to be in time.
const IN_TIME: u64 = 2 * BLOCK_TIME;
/// What a view gives its block.
const VIEW: u64 = 31 * BLOCK_TIME;
const MIB: usize = 1 << 20;
/// The validator whose line it is, and another.
const ME: u64 = 0;
const OTHER: u64 = 1;

fn key(validator: u64) -> PublicKey {
    PrivateKey::from_seed(validator).public_key()
}

/// One validator's line, over the rounds as it sees them pass.
struct Seen {
    line: Line,
    view: u64,
    now: SystemTime,
}

impl Seen {
    fn among(validators: usize) -> Seen {
        let block_time = Duration::from_millis(BLOCK_TIME);
        let cadence = Cadence::new(block_time, Timeouts::default()).unwrap();
        Seen {
            line: Line::new(cadence).among(validators),
            view: 0,
            now: UNIX_EPOCH,
        }
    }

    fn next(&mut self) -> Round {
        self.view += 1;
        Round::new(Epoch::new(0), View::new(self.view))
    }

    /// This validator makes a block of `bytes`, whose view ends so after `took` milliseconds.
    fn makes(&mut self, bytes: usize, end: End, took: u64) -> Load {
        let round = self.next();
        self.line.made(round, bytes, self.now);
        self.line.proposed(round, key(ME));
        self.now += Duration::from_millis(took);
        self.line.ended(round, end, self.now);
        self.line.load()
    }

    /// The block of another validator, `maker`, arrives, or is heard of and does not.
    fn hears(&mut self, maker: u64, end: End) {
        let round = self.next();
        self.line.proposed(round, key(maker));
        self.line.ended(round, end, self.now);
    }

    /// The view of a validator that is off ends without a block.
    fn passes_over_one_that_is_off(&mut self) {
        let round = self.next();
        self.line.ended(round, End::Missed, self.now);
    }

    fn together(&self) -> usize {
        self.line.load().together
    }

    /// Makes full blocks over a line that carries `rate` bytes a second, and answers how many missed
    /// their view.
    fn makes_full(&mut self, blocks: usize, rate: u64) -> usize {
        let mut missed = 0;
        for _ in 0..blocks {
            let bytes = self.together();
            let took = 200 + bytes as u64 * 1_000 / rate;
            let end = if took < VIEW {
                End::Arrived
            } else {
                End::Missed
            };
            missed += usize::from(end == End::Missed);
            self.makes(bytes, end, took.min(VIEW));
        }
        missed
    }
}

#[test]
fn a_block_nobody_else_is_to_get_holds_all_it_may() {
    let mut seen = Seen::among(1);
    assert_eq!(seen.line.load(), Load::WHOLE);
    let after = seen.makes(BLOCK_BYTES, End::Missed, VIEW);
    assert_eq!(after, Load::WHOLE);
}

#[test]
fn blocks_nobody_else_got_tell_nothing_once_others_join() {
    let mut seen = Seen::among(1);
    seen.makes(BLOCK_BYTES, End::Arrived, 1);
    seen.line = seen.line.among(4);
    assert_eq!(seen.together(), FIRST);
}

#[test]
fn a_validator_starts_from_little_and_soon_fills_whole_blocks_over_a_fast_line() {
    let mut seen = Seen::among(4);
    assert_eq!(seen.together(), FIRST);
    assert_eq!(seen.makes_full(3, 100 * MIB as u64), 0);
    assert_eq!(seen.together(), BLOCK_BYTES);
}

#[test]
fn over_a_slow_line_blocks_settle_at_what_arrives_in_time_and_none_misses_its_view() {
    for rate in [40_000, 200_000, 1_000_000] {
        let mut seen = Seen::among(4);
        assert_eq!(seen.makes_full(40, rate), 0, "{rate}");
        let took = 200 + seen.together() as u64 * 1_000 / rate;
        let close = IN_TIME * 9 / 10..=IN_TIME * 11 / 10;
        assert!(close.contains(&took), "{rate}: {took} ms");
    }
}

#[test]
fn a_line_that_becomes_slow_costs_its_maker_one_view_and_one_that_becomes_fast_is_used_again() {
    let mut seen = Seen::among(4);
    seen.makes_full(3, 100 * MIB as u64);
    assert_eq!(seen.makes_full(20, 400_000), 1);
    assert!(seen.together() < MIB);
    assert_eq!(seen.makes_full(8, 100 * MIB as u64), 0);
    assert_eq!(seen.together(), BLOCK_BYTES);
}

#[test]
fn a_line_too_slow_for_the_first_block_carries_smaller_ones() {
    let mut seen = Seen::among(4);
    let missed = seen.makes_full(20, 1_000);
    assert!(missed <= 2, "{missed}");
    assert!((500..FIRST).contains(&seen.together()));
}

#[test]
fn a_late_block_that_held_little_says_nothing_of_a_full_one() {
    let mut seen = Seen::among(4);
    seen.makes_full(3, 100 * MIB as u64);
    for (end, took) in [(End::Arrived, 9_000), (End::Missed, VIEW)] {
        assert_eq!(seen.makes(2_000, end, took).together, BLOCK_BYTES);
    }
}

#[test]
fn late_blocks_that_arrive_never_hold_less_than_the_first() {
    let mut seen = Seen::among(4);
    for _ in 0..20 {
        seen.makes(seen.together(), End::Arrived, 5 * IN_TIME);
    }
    assert_eq!(seen.together(), FIRST);
}

#[test]
fn a_large_frame_goes_by_itself_until_a_block_does_not_arrive() {
    let mut seen = Seen::among(4);
    assert_eq!(seen.line.load().alone, BLOCK_BYTES);
    let after = seen.makes(BLOCK_BYTES, End::Missed, VIEW);
    assert_eq!(after.together, FIRST, "a frame by itself is no full block");
    assert!((FIRST..MIB).contains(&after.alone));
}

#[test]
fn what_another_validators_block_missed_holds_back_only_what_nothing_shows_to_arrive() {
    let mut seen = Seen::among(4);
    seen.hears(OTHER, End::Missed);
    let held_back = seen.line.load().alone;
    assert!((FIRST..MIB).contains(&held_back));
    let shown = seen.makes(FIRST, End::Arrived, 100);
    assert!(shown.alone > 8 * MIB, "{shown:?}");
}

#[test]
fn a_large_frame_is_tried_again_once_enough_blocks_arrived_and_not_before() {
    let mut seen = Seen::among(4);
    seen.hears(OTHER, End::Missed);
    for _ in 1..HELD_BACK {
        seen.hears(OTHER, End::Arrived);
    }
    assert!(seen.line.load().alone < MIB);
    seen.hears(OTHER, End::Arrived);
    assert_eq!(seen.line.load().alone, BLOCK_BYTES);
}

#[test]
fn a_validator_that_always_fails_keeps_a_large_frame_waiting_for_half_its_anchor_at_most() {
    let mut seen = Seen::among(4);
    let (mut waited, mut longest) = (0, 0);
    for _ in 0..ANCHOR_WINDOW {
        seen.hears(OTHER, End::Missed);
        for maker in [ME, 2, 3] {
            let goes = seen.line.load().alone == BLOCK_BYTES;
            waited = if goes { 0 } else { waited + 1 };
            longest = longest.max(waited);
            seen.hears(maker, End::Arrived);
        }
    }
    assert_eq!(longest, HELD_BACK);
}

#[test]
fn after_a_miss_is_over_only_another_validators_holds_frames_back_before_an_anchors_time_is() {
    let mut seen = Seen::among(4);
    let pass = |seen: &mut Seen, blocks: u64| {
        for _ in 0..blocks {
            seen.hears(3, End::Arrived);
        }
        seen.line.load().alone == BLOCK_BYTES
    };
    let missed = |seen: &mut Seen, maker: u64| {
        seen.hears(maker, End::Missed);
        seen.line.load().alone < BLOCK_BYTES
    };
    assert!(missed(&mut seen, OTHER));
    assert!(pass(&mut seen, HELD_BACK));
    assert!(!missed(&mut seen, OTHER));
    assert!(missed(&mut seen, 2));
    assert!(pass(&mut seen, ANCHOR_WINDOW - HELD_BACK));
    assert!(missed(&mut seen, OTHER));
}

#[test]
fn a_validator_that_is_off_and_a_small_block_that_missed_hold_no_frame_back() {
    let mut seen = Seen::among(4);
    seen.passes_over_one_that_is_off();
    seen.makes(2_000, End::Missed, VIEW);
    assert_eq!(seen.line.load().alone, BLOCK_BYTES);
}

#[test]
fn a_block_is_judged_by_its_own_round_and_what_became_of_it_first() {
    let mut seen = Seen::among(4);
    let before = seen.line.load();
    let round = seen.next();
    seen.line.made(round, FIRST, seen.now);
    seen.line.proposed(round, key(ME));
    seen.hears(OTHER, End::Arrived);
    assert_eq!(seen.line.load(), before);
    let later = seen.now + Duration::from_millis(100);
    seen.line.ended(round, End::Arrived, later);
    let after = seen.line.load();
    assert!(after.together > before.together);
    seen.line.ended(round, End::Missed, later);
    assert_eq!(seen.line.load(), after);
}
