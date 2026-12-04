//! A placed program's locks: names its runs take and give back without waiting, kept in this
//! halo's memory for its placement alone, each given back at the latest when its run ends.
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard};

use abi::role::halo::{Lock, LockAsk};
use abi::{Refusal, reason};

#[derive(Default)]
pub(crate) struct Locks {
    held: Mutex<BTreeSet<Vec<u8>>>,
}

pub(crate) struct Taken<'a> {
    locks: &'a Locks,
    names: Mutex<BTreeSet<Vec<u8>>>,
}

impl Locks {
    pub(crate) fn taken(&self) -> Taken<'_> {
        Taken {
            locks: self,
            names: Mutex::default(),
        }
    }

    fn held(&self) -> MutexGuard<'_, BTreeSet<Vec<u8>>> {
        self.held.lock().expect("the held locks are never poisoned")
    }
}

impl Taken<'_> {
    pub(crate) fn asked(&self, payload: &[u8]) -> Result<Vec<u8>, Refusal> {
        let ask: LockAsk = abi::decode(payload)?;
        match ask {
            LockAsk::Take { name } => Ok(abi::encode(&self.take(name))),
            LockAsk::Release { name } => self.release(&name).map(|()| abi::encode(&())),
        }
    }

    fn take(&self, name: Vec<u8>) -> Lock {
        let taken_now = self.locks.held().insert(name.clone());
        if !taken_now {
            return Lock::Busy;
        }
        self.names().insert(name);
        Lock::Taken
    }

    fn release(&self, name: &[u8]) -> Result<(), Refusal> {
        let held_by_this_run = self.names().remove(name);
        if !held_by_this_run {
            return Err(Refusal::new(
                reason::WRONG_STATE,
                format!(
                    "this run holds no lock named {}",
                    String::from_utf8_lossy(name)
                ),
            ));
        }
        self.locks.held().remove(name);
        Ok(())
    }

    fn names(&self) -> MutexGuard<'_, BTreeSet<Vec<u8>>> {
        self.names.lock().expect("a run's locks are never poisoned")
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        let names = std::mem::take(
            self.names
                .get_mut()
                .expect("a run's locks are never poisoned"),
        );
        let mut held = self.locks.held();
        for name in names {
            held.remove(&name);
        }
    }
}
