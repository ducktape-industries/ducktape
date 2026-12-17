//! The state root each applied block left, from the floor of the epoch the next block is in, and
//! the protocol schedule the newest left: consensus stamps and checks proposals with the roots, and
//! asks the schedule whether this binary executes a height once the decisions governing it apply.
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use host::protocol::{Schedule, governing};
use node::Settled;
use tokio::sync::watch;

pub struct Settling {
    roots: Mutex<BTreeMap<u64, [u8; 32]>>,
    schedule: Mutex<Schedule>,
    applied: watch::Sender<u64>,
}

impl Settling {
    pub fn new(tip: Settled, schedule: Schedule) -> Settling {
        Settling {
            roots: Mutex::new(BTreeMap::from([(tip.height, tip.root)])),
            schedule: Mutex::new(schedule),
            applied: watch::Sender::new(tip.height),
        }
    }

    pub fn applied(&self, settled: Settled, floor: u64, schedule: Schedule) {
        {
            let mut roots = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
            let kept = roots.split_off(&floor);
            *roots = kept;
            roots.insert(settled.height, settled.root);
        }
        *self.schedule() = schedule;
        self.applied.send_replace(settled.height);
    }

    pub fn adopted(&self, tip: Settled, schedule: Schedule) {
        {
            let mut roots = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
            *roots = BTreeMap::from([(tip.height, tip.root)]);
        }
        *self.schedule() = schedule;
        self.applied.send_replace(tip.height);
    }

    pub fn tip(&self) -> Option<Settled> {
        let roots = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
        roots.last_key_value().map(|(height, root)| Settled {
            height: *height,
            root: *root,
        })
    }

    pub async fn at(&self, height: u64) -> Option<[u8; 32]> {
        let mut applied = self.applied.subscribe();
        applied.wait_for(|tip| *tip >= height).await.ok()?;
        let roots = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
        roots.get(&height).copied()
    }

    pub async fn supports(&self, height: u64, epoch_length: u64) -> bool {
        if let Some(last) = governing(height, epoch_length) {
            let mut applied = self.applied.subscribe();
            if applied.wait_for(|tip| *tip >= last).await.is_err() {
                return false;
            }
        }
        let schedule = *self.schedule();
        schedule.execution(height).is_ok()
    }

    fn schedule(&self) -> MutexGuard<'_, Schedule> {
        self.schedule.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
