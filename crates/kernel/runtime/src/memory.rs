//! What one run may hold of its computer's memory. Where a network's limit covers all of it, tables
//! too, the limit alone refuses a run memory, alike on every node. A node whose system refuses memory the
//! limit allows ends, since no other node would come to that run's result.

use rustix::io::Errno;
use wasmtime::{OutOfMemory, ResourceLimiter, StoreLimits, StoreLimitsBuilder};

use crate::{Limits, Rules};

pub(crate) struct Held {
    memories: StoreLimits,
    tables_most: usize,
    tables: usize,
}

impl Held {
    pub(crate) fn under(limits: Limits, rules: Rules) -> Held {
        let most = limits.memory_bytes.unwrap_or(u64::MAX);
        Held {
            memories: StoreLimitsBuilder::new().memory_size(most as usize).build(),
            tables_most: match rules {
                Rules::Native | Rules::Counted => usize::MAX,
                Rules::Bounded => most as usize,
            },
            tables: 0,
        }
    }

    pub(crate) fn tables(&self) -> usize {
        self.tables
    }

    /// Ends the node where a run failed for want of memory its network's limit allows.
    pub(crate) fn hold_to_the_limit(&self, error: &wasmtime::Error) {
        let a_limit_covers_all_it_holds = self.tables_most < usize::MAX;
        let the_system_refused = error.is::<Errno>() || error.is::<OutOfMemory>();
        if a_limit_covers_all_it_holds && the_system_refused {
            panic!("this computer refused a run memory that its network's limit allows: {error}");
        }
    }
}

impl ResourceLimiter for Held {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        self.memories.memory_growing(current, desired, maximum)
    }

    /// Told of a growth past what the memory's type holds too, which every node refuses.
    fn memory_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        self.hold_to_the_limit(&error);
        Ok(())
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let added = desired
            .saturating_sub(current)
            .saturating_mul(size_of::<usize>());
        let held = self.tables.saturating_add(added);
        let most = maximum.unwrap_or(usize::MAX);
        let fits = desired <= most && held <= self.tables_most;
        if !fits {
            return Ok(false);
        }
        self.tables = held;
        Ok(true)
    }
}
