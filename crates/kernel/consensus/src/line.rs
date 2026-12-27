//! What a validator lets its next block hold. Its own line carries each block it makes to every other,
//! whole or as the list of its frames with those the other lacks, and what became of the blocks before
//! is all that tells how large a one arrives in time. A validator starts from little, lets a block hold
//! more as its blocks arrive and less where one was late.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use abi::chain::ANCHOR_WINDOW;
use chain_frame::block::{BLOCK_BYTES, Digest, Load};
use commonware_actor::Feedback;
use commonware_consensus::Reporter;
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::simplex::types::Activity;
use commonware_consensus::types::Round;
use commonware_cryptography::ed25519::PublicKey;
use commonware_runtime::Clock;

use crate::Cadence;
use crate::elector::Makers;

/// What a block holds before any arrived, and after a late one at least: little enough for a line of
/// two megabits a second to carry to a hundred validators before a view ends.
const FIRST: usize = 64 << 10;

/// How many blocks arrive after one that did not before a frame larger than any shown to arrive is
/// tried again: half of those its anchor lets it wait for.
const HELD_BACK: u64 = ANCHOR_WINDOW / 2;

#[derive(Clone)]
pub struct Line {
    cadence: Cadence,
    /// Whether nobody else is to get its blocks, which then tell nothing of its line.
    sole: bool,
    known: Kept,
}

pub(crate) type Kept = Arc<Mutex<Known>>;

pub(crate) struct Known {
    /// How large a block its line brings to a quorum in time.
    carries: usize,
    made: Option<Made>,
    /// The rounds not over yet in which a block was proposed, and its maker.
    proposed: BTreeMap<Round, PublicKey>,
    /// How many blocks arrived, of anybody's.
    arrived: u64,
    /// `arrived` as a block that did not arrive last held large frames back.
    held_back: Option<u64>,
    /// `arrived` as each other validator's last did.
    held_back_by: BTreeMap<PublicKey, u64>,
}

/// The block this validator made last, until it hears what became of it.
#[derive(Clone, Copy)]
struct Made {
    round: Round,
    bytes: usize,
    at: SystemTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Arrived,
    Missed,
}

impl Default for Known {
    fn default() -> Known {
        Known {
            carries: FIRST,
            made: None,
            proposed: BTreeMap::new(),
            arrived: 0,
            held_back: None,
            held_back_by: BTreeMap::new(),
        }
    }
}

impl Known {
    fn holds_back(&self) -> bool {
        self.held_back
            .is_some_and(|since| self.arrived - since < HELD_BACK)
    }

    /// Whether a block of `maker`'s that did not arrive holds large frames back: once in as many
    /// blocks as an anchor lasts. One that fails again tells of itself and not of size, and however
    /// often it does, half the blocks stay open to such frames.
    fn heeds(&mut self, maker: PublicKey) -> bool {
        let arrived = self.arrived;
        self.held_back_by
            .retain(|_, since| arrived - *since < ANCHOR_WINDOW);
        let Entry::Vacant(first) = self.held_back_by.entry(maker) else {
            return false;
        };
        first.insert(arrived);
        true
    }
}

impl Line {
    pub fn new(cadence: Cadence) -> Line {
        Line::keeping(cadence, Kept::default())
    }

    pub(crate) fn keeping(cadence: Cadence, known: Kept) -> Line {
        Line {
            cadence,
            sole: false,
            known,
        }
    }

    pub fn among(&self, validators: usize) -> Line {
        Line {
            sole: validators == 1,
            ..self.clone()
        }
    }

    /// What the next block may hold. Frames go together as far as they arrive in time. A larger one
    /// goes by itself, unless a block did not arrive lately and nothing shows that this one would.
    pub(crate) fn load(&self) -> Load {
        if self.sole {
            return Load::WHOLE;
        }
        let known = self.known();
        let together = known.carries;
        let shown = carried(
            together,
            self.in_time(),
            self.cadence.certification_timeout() / 2,
        );
        Load {
            together,
            alone: if known.holds_back() {
                shown
            } else {
                BLOCK_BYTES
            },
        }
    }

    pub(crate) fn made(&self, round: Round, bytes: usize, at: SystemTime) {
        if self.sole {
            return;
        }
        self.known().made = Some(Made { round, bytes, at });
    }

    /// A reporter that hands every activity to `next` and first hears what it says of a round.
    pub(crate) fn hearing<E, R>(&self, clock: E, makers: Makers, next: R) -> Hearing<E, R> {
        Hearing {
            line: self.clone(),
            clock: Arc::new(clock),
            makers: Arc::new(makers),
            next,
        }
    }

    /// What a view gives a validator nobody hears from, so a full block holds the chain up no longer
    /// than one that is off. Less would leave a line between continents mostly unused: its connections
    /// take several round trips to reach their pace.
    fn in_time(&self) -> Duration {
        self.cadence.leader_timeout()
    }

    fn proposed(&self, round: Round, maker: PublicKey) {
        self.known().proposed.insert(round, maker);
    }

    fn ended(&self, round: Round, end: End, now: SystemTime) {
        let mut known = self.known();
        known.proposed = known.proposed.split_off(&round);
        let proposed = known.proposed.remove(&round);
        let made = known.made.take_if(|made| made.round == round);
        let holds_back = match (end, &made, proposed) {
            (End::Arrived, _, _) => {
                known.arrived += 1;
                false
            }
            (End::Missed, Some(made), _) => made.bytes > FIRST,
            (End::Missed, None, Some(maker)) => known.heeds(maker),
            (End::Missed, None, None) => false,
        };
        if holds_back {
            known.held_back = Some(known.arrived);
        }
        if let Some(made) = made {
            self.learns(&mut known, made, end, now);
        }
    }

    fn learns(&self, known: &mut Known, made: Made, end: End, now: SystemTime) {
        let took = now.duration_since(made.at).unwrap_or_default();
        let took = took.min(self.cadence.certification_timeout());
        let shown = carried(made.bytes, took, self.in_time());
        let in_time = end == End::Arrived && took <= self.in_time();
        if in_time {
            known.carries = known.carries.max(shown);
            return;
        }
        let was_full = made.bytes * 2 > known.carries;
        if !was_full {
            return;
        }
        known.carries = match end {
            End::Arrived => shown.max(known.carries.min(FIRST)),
            End::Missed => shown.min(known.carries),
        };
        tracing::info!(
            target: "ducktape::consensus",
            event = "block_was_too_large",
            view = made.round.view().get(),
            bytes = made.bytes,
            took_ms = took.as_millis() as u64,
            arrived = end == End::Arrived,
            next_bytes = known.carries,
            "this node's block did not reach the other validators in time, so its next one holds less"
        );
    }

    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What a line that carried `bytes` in `took` carries `within`.
fn carried(bytes: usize, took: Duration, within: Duration) -> usize {
    let carried = bytes as u128 * within.as_nanos() / took.as_nanos().max(1);
    carried.min(BLOCK_BYTES as u128) as usize
}

/// An engine's reporter. The engine tells it each vote it hears and how each round ended.
pub(crate) struct Hearing<E, R> {
    line: Line,
    clock: Arc<E>,
    makers: Arc<Makers>,
    next: R,
}

impl<E, R: Clone> Clone for Hearing<E, R> {
    fn clone(&self) -> Self {
        Hearing {
            line: self.line.clone(),
            clock: self.clock.clone(),
            makers: self.makers.clone(),
            next: self.next.clone(),
        }
    }
}

impl<E, R> Reporter for Hearing<E, R>
where
    E: Clock,
    R: Reporter<Activity = Activity<Scheme, Digest>>,
{
    type Activity = Activity<Scheme, Digest>;

    fn report(&mut self, activity: Self::Activity) -> Feedback {
        let line = &self.line;
        match &activity {
            Activity::Notarize(vote) => {
                if let Some(maker) = self.makers.proposing(vote) {
                    line.proposed(vote.proposal.round, maker.clone());
                }
            }
            Activity::Notarization(certificate) => {
                let round = certificate.proposal.round;
                line.ended(round, End::Arrived, self.clock.current());
            }
            Activity::Nullification(certificate) => {
                line.ended(certificate.round, End::Missed, self.clock.current());
            }
            _ => {}
        }
        self.next.report(activity)
    }
}

#[cfg(test)]
mod tests;
