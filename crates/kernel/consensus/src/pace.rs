//! What a validator makes of the times blocks carry: which it votes for, which it writes and how
//! long it rests on a parent. Its own clock may be the wrong one, so it keeps what the network made
//! of the last time it wrote, and leaves the time to the others where they passed that over.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chain_frame::block::Block;
use commonware_utils::{Faults, N3f1};

use crate::Cadence;

#[derive(Clone)]
pub struct Pace {
    cadence: Cadence,
    every_vote_counts: bool,
    seen: Kept,
}

pub(crate) type Kept = Arc<Mutex<Seen>>;

#[derive(Default)]
pub(crate) struct Seen {
    wrote: Option<u64>,
    passed_over: bool,
    others_far_behind: bool,
    undated: Option<u64>,
}

impl Seen {
    fn settle(&mut self, height: u64) {
        if let Some(wrote) = self.wrote.take() {
            self.passed_over = height <= wrote;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dated {
    Taken { after: Duration },
    Ahead(Duration),
}

impl Pace {
    pub fn new(cadence: Cadence) -> Pace {
        Pace::keeping(cadence, Kept::default())
    }

    pub(crate) fn keeping(cadence: Cadence, seen: Kept) -> Pace {
        Pace {
            cadence,
            every_vote_counts: false,
            seen,
        }
    }

    pub(crate) fn cadence(&self) -> Cadence {
        self.cadence
    }

    pub fn among(&self, validators: usize) -> Pace {
        Pace {
            every_vote_counts: N3f1::max_faults(validators) == 0,
            ..self.clone()
        }
    }

    pub(crate) fn rest(&self, parent: &Block, now: u64) -> Duration {
        let dated = self.seen().undated != Some(parent.height);
        let since_the_parent = now.checked_sub(parent.time).filter(|_| dated);
        let rested = Duration::from_millis(since_the_parent.unwrap_or_default());
        Duration::from_millis(self.cadence.block_time_ms()).saturating_sub(rested)
    }

    pub(crate) fn writes(&self, parent: &Block, now: u64) -> u64 {
        let height = parent.height.saturating_add(1);
        let mut seen = self.seen();
        seen.settle(height);
        let others_far_behind = std::mem::take(&mut seen.others_far_behind);
        let left_to_the_others = seen.passed_over && others_far_behind;
        if left_to_the_others || now <= parent.time {
            return parent.time;
        }
        seen.wrote = Some(height);
        now
    }

    pub(crate) fn takes(&self, block: &Block, parent: &Block, now: u64) -> Dated {
        let ahead = until(block, now);
        let advances = block.time > parent.time;
        let outrun = until(parent, now) > self.cadence.certification_timeout();
        let judges = !(outrun && self.every_vote_counts);
        let refused = advances && judges && ahead > self.cadence.certification_timeout();
        if refused {
            return Dated::Ahead(ahead);
        }
        let since = Duration::from_millis(now.saturating_sub(block.time));
        let far_behind = since >= self.cadence.leader_timeout();
        let mut seen = self.seen();
        seen.settle(block.height);
        seen.undated = (!advances || far_behind).then_some(block.height);
        if advances {
            seen.others_far_behind = far_behind;
        }
        let near = advances && ahead < self.cadence.leader_timeout();
        Dated::Taken {
            after: if near { ahead } else { Duration::ZERO },
        }
    }

    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn until(block: &Block, now: u64) -> Duration {
    Duration::from_millis(block.time.saturating_sub(now))
}

#[cfg(test)]
mod tests;
