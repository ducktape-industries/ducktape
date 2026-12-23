//! Counting what a namespace holds while blocks go on. The count reads one snapshot, and whatever
//! blocks move meanwhile is kept beside it and joins it as it ends, so no start and no block waits
//! for one. One namespace is counted at a time.
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::ProgramId;

use super::{Reads, Totals, totals_key};
use crate::Result;

/// What writes brought to a namespace's rows, and what they took from them.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Moved {
    pub(super) came: Totals,
    pub(super) went: Totals,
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

/// The count under way, if one is.
#[derive(Default)]
pub(super) struct Now(Option<Count>);

impl Now {
    pub(super) fn counts(&self, program: &str) -> bool {
        self.0
            .as_ref()
            .is_some_and(|count| count.program == program)
    }

    pub(super) fn follow(&mut self, moved: Moved) {
        if let Some(count) = &mut self.0 {
            count.moved = count.moved.and(moved);
        }
    }

    pub(super) fn give_up(&mut self, program: &str) {
        if self.counts(program) {
            self.0 = None;
        }
    }

    pub(super) fn give_up_any(&mut self) {
        self.0 = None;
    }
}

#[derive(Default)]
pub(super) struct Counting {
    turn: Mutex<()>,
    now: Mutex<Now>,
}

impl Counting {
    /// Whoever moves rows holds this while it does, so a count begins and ends between two writes
    /// and misses no part of one.
    pub(super) fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn turn(&self) -> MutexGuard<'_, ()> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Reads {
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
        now.0 = Some(Count {
            program: program.to_owned(),
            moved: Moved::default(),
        });
        self.pinned()
    }

    /// A count the store gave up meanwhile, since the namespace was cleared or written whole,
    /// answers what it read and leaves no row.
    pub(super) fn finish(&self, program: &str, from: &Reads) -> Result<Totals> {
        let read = from.read_whole(program);
        let mut now = self.counting.now();
        let count = now.0.take();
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
