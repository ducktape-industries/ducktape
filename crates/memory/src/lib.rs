//! The memory of this computer, as its kernel says it: how much this process uses, how much more it can
//! before the kernel holds it back or ends it, and what the processes of a cgroup hold together. None is
//! what this computer does not say.
mod cgroup;
#[cfg(test)]
mod tests;

use sysinfo::{MemoryRefreshKind, ProcessRefreshKind, ProcessesToUpdate, System};

pub use cgroup::{Held, held};

#[derive(Default)]
pub struct Memory(System);

impl Memory {
    /// What the computer has in all.
    pub fn whole(&mut self) -> Option<u64> {
        let read = MemoryRefreshKind::nothing().with_ram();
        self.0.refresh_memory_specifics(read);
        Some(self.0.total_memory()).filter(|whole| *whole > 0)
    }

    /// What this process can still take: what is left below the limit it would meet first, or on the
    /// whole computer where that is less.
    pub fn left(&mut self) -> Option<u64> {
        let on_the_computer = self.whole()?.saturating_sub(self.0.used_memory());
        let below_a_limit = cgroup::left_here().ok()?;
        let lefts = below_a_limit.into_iter().chain([on_the_computer]);
        lefts.min()
    }

    /// What this process has in memory, the files it maps too.
    pub fn used(&mut self) -> Option<u64> {
        let this = sysinfo::get_current_pid().ok()?;
        let read = ProcessRefreshKind::nothing().with_memory();
        let this_one = ProcessesToUpdate::Some(&[this]);
        self.0.refresh_processes_specifics(this_one, false, read);
        let used = self.0.process(this)?.memory();
        Some(used).filter(|used| *used > 0)
    }
}
