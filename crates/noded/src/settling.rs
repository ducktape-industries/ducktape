//! The state root each applied block left, from the floor of the epoch the next block is in: the
//! writer records one per block, and consensus stamps proposals with the newest and checks a
//! stamped proposal against the one at its height.
use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use node::Settled;
use tokio::sync::watch;

pub struct Settling {
    roots: Mutex<BTreeMap<u64, [u8; 32]>>,
    applied: watch::Sender<u64>,
}

impl Settling {
    pub fn new(tip: Settled) -> Settling {
        Settling {
            roots: Mutex::new(BTreeMap::from([(tip.height, tip.root)])),
            applied: watch::Sender::new(tip.height),
        }
    }

    pub fn applied(&self, settled: Settled, floor: u64) {
        {
            let mut roots = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
            let kept = roots.split_off(&floor);
            *roots = kept;
            roots.insert(settled.height, settled.root);
        }
        self.applied.send_replace(settled.height);
    }

    pub fn adopted(&self, tip: Settled) {
        {
            let mut roots = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
            *roots = BTreeMap::from([(tip.height, tip.root)]);
        }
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
}

#[cfg(test)]
mod tests;
