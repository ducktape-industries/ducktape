//! The most memory one run of each program held since the node started, whatever the run was for: a
//! block, a query a client or the node asked, or one a program asked through `$reads`. A network's
//! memory limit holds every one of them, each alone.
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::ProgramId;

#[derive(Debug, Default)]
pub(crate) struct MostHeld(Mutex<BTreeMap<ProgramId, u64>>);

impl MostHeld {
    pub(crate) fn held(&self, program: &str, bytes: u64) {
        let mut programs = self.programs();
        match programs.get_mut(program) {
            Some(most) => *most = bytes.max(*most),
            None => {
                programs.insert(program.to_owned(), bytes);
            }
        }
    }

    pub(crate) fn told(&self) -> BTreeMap<ProgramId, u64> {
        self.programs().clone()
    }

    fn programs(&self) -> MutexGuard<'_, BTreeMap<ProgramId, u64>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
