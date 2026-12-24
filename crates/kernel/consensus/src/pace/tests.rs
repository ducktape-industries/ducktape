use std::time::Duration;

use chain_frame::block::Block;

use super::{Dated, Kept, Pace};
use crate::{Cadence, Timeouts};

const BLOCK_TIME: u64 = 1_000;
const REACH: u64 = 31 * BLOCK_TIME;
const NOW: u64 = 1_000_000;
const DAY: u64 = 24 * 60 * 60 * 1_000;

fn pace(validators: usize) -> Pace {
    let cadence = Cadence::new(ms(BLOCK_TIME), Timeouts::default()).unwrap();
    Pace::new(cadence).among(validators)
}

fn block(height: u64, time: u64) -> Block {
    let mut parent = Block::genesis(b"pace", 0).tip();
    parent.height = height - 1;
    Block::next(parent, time, Vec::new())
}

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

fn taken(pace: &Pace, height: u64, parent: u64, time: u64, now: u64) {
    let verdict = pace.takes(&block(height, time), &block(height - 1, parent), now);
    assert_eq!(verdict, Dated::Taken { after: ms(0) });
}

#[test]
fn a_parent_the_clock_places_is_rested_on_from_its_own_time() {
    let parent = block(5, NOW);
    let pace = pace(4);
    assert_eq!(pace.rest(&parent, NOW), ms(1_000));
    assert_eq!(pace.rest(&parent, NOW + 250), ms(750));
    assert_eq!(pace.rest(&parent, NOW + 5_000), ms(0));
    taken(&pace, 5, NOW - 1_000, NOW, NOW + 250);
    assert_eq!(pace.rest(&parent, NOW + 250), ms(750));
}

#[test]
fn a_parent_dated_ahead_is_rested_on_one_block_time_however_far_ahead() {
    for time in [NOW + 1, NOW + DAY, u64::MAX] {
        assert_eq!(pace(4).rest(&block(5, time), NOW), ms(1_000));
    }
}

#[test]
fn a_parent_whose_time_is_not_when_it_was_made_is_rested_on_one_block_time() {
    let kept = pace(4);
    taken(&kept, 5, NOW - 9_000, NOW - 9_000, NOW);
    assert_eq!(kept.rest(&block(5, NOW - 9_000), NOW), ms(1_000));
    let by_a_slower_clock = pace(4);
    taken(&by_a_slower_clock, 5, NOW - 9_000, NOW - 8_000, NOW);
    assert_eq!(
        by_a_slower_clock.rest(&block(5, NOW - 8_000), NOW),
        ms(1_000)
    );
}

#[test]
fn what_a_validator_made_of_the_last_times_holds_through_a_change_of_the_block_time() {
    let seen = Kept::default();
    let paced = |block_time| {
        let cadence = Cadence::new(ms(block_time), Timeouts::default()).unwrap();
        Pace::keeping(cadence, seen.clone()).among(4)
    };
    taken(&paced(BLOCK_TIME), 5, NOW - 9_000, NOW - 9_000, NOW);
    assert_eq!(paced(250).rest(&block(5, NOW - 9_000), NOW), ms(250));
}

#[test]
fn a_time_less_ahead_than_a_view_gives_its_leader_is_waited_for() {
    for validators in [2, 4] {
        for ahead in [1, 250, 2 * BLOCK_TIME - 1] {
            let verdict = pace(validators).takes(&block(5, NOW + ahead), &block(4, NOW), NOW);
            assert_eq!(verdict, Dated::Taken { after: ms(ahead) });
        }
        taken(&pace(validators), 5, NOW, NOW + 2 * BLOCK_TIME, NOW);
        taken(&pace(validators), 5, NOW + 250, NOW + 250, NOW);
    }
}

#[test]
fn a_time_up_to_the_certification_timeout_ahead_is_taken_at_once_and_none_past_it() {
    for validators in [1, 2, 3, 4, 7] {
        let pace = pace(validators);
        taken(&pace, 5, NOW, NOW + REACH, NOW);
        for time in [NOW + REACH + 1, NOW + DAY, u64::MAX] {
            let verdict = pace.takes(&block(5, time), &block(4, NOW), NOW);
            assert_eq!(verdict, Dated::Ahead(ms(time - NOW)), "{validators}");
        }
    }
}

#[test]
fn a_block_dated_as_its_parent_is_taken_whatever_the_clock_says() {
    for (validators, time) in [(4, NOW + DAY), (4, u64::MAX), (2, NOW + DAY), (2, u64::MAX)] {
        taken(&pace(validators), 5, time, time, NOW);
    }
}

#[test]
fn a_clock_the_chain_has_outrun_judges_no_time_only_where_every_vote_counts() {
    let (parent, next) = (NOW + REACH + 1, NOW + REACH + 1_001);
    for validators in [2, 3] {
        taken(&pace(validators), 5, parent, next, NOW);
    }
    for validators in [4, 5] {
        let verdict = pace(validators).takes(&block(5, next), &block(4, parent), NOW);
        assert_eq!(verdict, Dated::Ahead(ms(next - NOW)));
    }
}

#[test]
fn a_proposer_writes_its_own_clock_and_never_a_time_before_its_parent() {
    let pace = pace(4);
    assert_eq!(pace.writes(&block(4, NOW - 1_000), NOW), NOW);
    assert_eq!(pace.writes(&block(4, NOW + DAY), NOW), NOW + DAY);
}

#[test]
fn a_proposer_whose_time_was_passed_over_leaves_the_time_to_the_others() {
    let pace = pace(2);
    let ahead = NOW + DAY;
    assert_eq!(pace.writes(&block(4, NOW), ahead), ahead);
    taken(&pace, 5, NOW, NOW + 1_000, ahead + 1_000);
    assert_eq!(
        pace.writes(&block(5, NOW + 1_000), ahead + 2_000),
        NOW + 1_000
    );
    taken(&pace, 7, NOW + 1_000, NOW + 3_000, ahead + 3_000);
    assert_eq!(
        pace.writes(&block(7, NOW + 3_000), ahead + 4_000),
        NOW + 3_000
    );
}

#[test]
fn a_proposer_writes_its_own_clock_again_once_the_others_agree_with_it() {
    let pace = pace(2);
    let ahead = NOW + DAY;
    pace.writes(&block(4, NOW), ahead);
    taken(&pace, 5, NOW, NOW + 1_000, ahead + 1_000);
    pace.writes(&block(5, NOW + 1_000), ahead + 2_000);
    taken(&pace, 7, NOW + 1_000, NOW + 3_000, NOW + 3_010);
    assert_eq!(
        pace.writes(&block(7, NOW + 3_000), NOW + 4_000),
        NOW + 4_000
    );
}

#[test]
fn a_proposer_whose_time_was_passed_over_writes_it_again_where_no_other_keeps_the_time() {
    let pace = pace(2);
    let ahead = NOW + DAY;
    pace.writes(&block(4, NOW), ahead);
    taken(&pace, 5, NOW, NOW, ahead + 1_000);
    assert_eq!(pace.writes(&block(5, NOW), ahead + 2_000), ahead + 2_000);
}

#[test]
fn a_block_that_took_long_to_come_does_not_change_what_a_proposer_writes() {
    let pace = pace(2);
    assert_eq!(pace.writes(&block(4, NOW), NOW + 1_000), NOW + 1_000);
    taken(&pace, 6, NOW + 1_000, NOW + 2_000, NOW + DAY);
    let after = NOW + DAY + 1_000;
    assert_eq!(pace.writes(&block(6, NOW + 2_000), after), after);
}

#[test]
fn what_the_network_made_of_a_time_outlives_the_epoch() {
    let pace = pace(2);
    let ahead = NOW + DAY;
    pace.writes(&block(4, NOW), ahead);
    let next = pace.among(4);
    taken(&next, 5, NOW, NOW + 1_000, ahead + 1_000);
    assert_eq!(
        next.writes(&block(5, NOW + 1_000), ahead + 2_000),
        NOW + 1_000
    );
}
