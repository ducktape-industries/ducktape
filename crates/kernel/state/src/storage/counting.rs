//! Counting what a namespace holds while blocks go on. The count reads one snapshot, and whatever
//! blocks move meanwhile is kept beside it and joins it as it ends, so no start and no block waits
//! for one. One namespace is counted at a time.
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use abi::ProgramId;

use super::{Reads, Totals, totals_key};
use crate::Result;

/// What writes brought to a namespace's rows, and what they took from them.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Moved {
    pub(crate) came: Totals,
    pub(crate) went: Totals,
}

impl Moved {
    fn and(self, later: Moved) -> Moved {
        Moved {
            came: self.came.and(later.came),
            went: self.went.and(later.went),
        }
    }
}

struct Count {
    program: ProgramId,
    moved: Moved,
}

/// The count under way, if one is, and the namespaces an op log is followed into.
#[derive(Default)]
pub(super) struct Now {
    count: Option<Count>,
    followed: BTreeSet<ProgramId>,
}

impl Now {
    pub(super) fn counts(&self, program: &str) -> bool {
        self.count
            .as_ref()
            .is_some_and(|count| count.program == program)
    }

    pub(super) fn follow(&mut self, moved: Moved) {
        if let Some(count) = &mut self.count {
            count.moved = count.moved.and(moved);
        }
    }

    pub(super) fn give_up(&mut self, program: &str) {
        if self.counts(program) {
            self.count = None;
        }
    }

    pub(super) fn give_up_any(&mut self) {
        self.count = None;
    }
}

#[derive(Default)]
pub(super) struct Counting {
    turn: Mutex<()>,
    now: Mutex<Now>,
}

impl Counting {
    /// Whoever moves rows holds this while it does, so a count begins and ends between two writes
    /// and misses no part of one. An op log followed into a namespace is `Followed` instead: its
    /// programs write their steps at once, and one lock over them all would sync each alone.
    pub(super) fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn turn(&self) -> MutexGuard<'_, ()> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A namespace while an op log is followed into it. A count of it answers what it read and leaves
/// no row, so none ever stands for rows half followed.
pub(crate) struct Followed {
    counting: Arc<Counting>,
    program: ProgramId,
}

impl Drop for Followed {
    fn drop(&mut self) {
        self.counting.now().followed.remove(&self.program);
    }
}

impl Reads {
    pub(crate) fn followed(&self, program: &str) -> Followed {
        let mut now = self.counting.now();
        now.give_up(program);
        now.followed.insert(program.to_owned());
        Followed {
            counting: self.counting.clone(),
            program: program.to_owned(),
        }
    }

    /// What a namespace holds, read in one row. One no release counted yet is counted here, as
    /// the newest block leaves it, and its row stands from then on.
    pub fn totals(&self, program: &str) -> Result<Totals> {
        if let Some(standing) = self.counted(program)? {
            return Ok(standing);
        }
        let newest = self.newest();
        let _turn = self.counting.turn();
        if let Some(standing) = newest.counted(program)? {
            return Ok(standing);
        }
        let from = newest.begin(program);
        newest.finish(program, &from)
    }

    pub(super) fn begin(&self, program: &str) -> Reads {
        let mut now = self.counting.now();
        let followed = now.followed.contains(program);
        now.count = (!followed).then(|| Count {
            program: program.to_owned(),
            moved: Moved::default(),
        });
        self.pinned()
    }

    /// A count the store gave up meanwhile, since the namespace was cleared or is followed from a
    /// log, answers what it read and leaves no row.
    pub(super) fn finish(&self, program: &str, from: &Reads) -> Result<Totals> {
        let read = from.read_whole(program);
        let mut now = self.counting.now();
        let count = now.count.take();
        let read = read?;
        let Some(count) = count else {
            return Ok(read);
        };
        let totals = read.after(count.moved);
        self.db.put(totals_key(program), stored::encode(&totals))?;
        Ok(totals)
    }

    pub(super) fn read_whole(&self, program: &str) -> Result<Totals> {
        let mut totals = Totals::default();
        for entry in self.iter(program, b"", None, false)? {
            let (key, value) = entry?;
            totals.came(&key, &value);
        }
        Ok(totals)
    }
}

#[cfg(test)]
mod tests;
