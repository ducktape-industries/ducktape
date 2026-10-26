// The bytes of released blobs a node keeps while a follower that has not yet applied their
// release holds them: each hold names the height it has applied, and a blob released above the
// lowest one stays on disk and served until no hold is below its release.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use abi::BlobId;

use super::Result;

const RETAINED: &str = "retained";
const WRITING: &str = "retained.writing";

#[derive(Clone)]
pub struct Retention {
    shared: Arc<Shared>,
}

struct Shared {
    dir: PathBuf,
    state: Mutex<Retained>,
}

#[derive(Default)]
struct Retained {
    floors: BTreeMap<u64, usize>,
    kept: BTreeMap<BlobId, u64>,
}

pub struct Retaining {
    from: u64,
    shared: Arc<Shared>,
}

impl Retention {
    pub(super) fn open(dir: PathBuf) -> Result<Retention> {
        let kept = match fs::read(dir.join(RETAINED)) {
            Ok(bytes) => abi::decode::<Vec<(BlobId, u64)>>(&bytes)
                .map_err(|refusal| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, refusal.sentence)
                })?
                .into_iter()
                .collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error.into()),
        };
        let state = Mutex::new(Retained {
            floors: BTreeMap::new(),
            kept,
        });
        Ok(Retention {
            shared: Arc::new(Shared { dir, state }),
        })
    }

    pub fn hold(&self, from: u64) -> Retaining {
        *self.shared.state().floors.entry(from).or_default() += 1;
        Retaining {
            from,
            shared: self.shared.clone(),
        }
    }

    pub fn keeps(&self, released: u64) -> bool {
        let state = self.shared.state();
        state
            .floors
            .keys()
            .next()
            .is_some_and(|lowest| *lowest < released)
    }

    pub fn keep(&self, id: BlobId, released: u64) -> Result<()> {
        let mut state = self.shared.state();
        state.kept.insert(id, released);
        self.shared.write(&state)
    }

    pub fn kept(&self, id: &BlobId) -> bool {
        self.shared.state().kept.contains_key(id)
    }

    pub fn due(&self) -> Vec<BlobId> {
        let state = self.shared.state();
        let lowest = state.floors.keys().next().copied();
        state
            .kept
            .iter()
            .filter(|(_, released)| lowest.is_none_or(|lowest| **released <= lowest))
            .map(|(id, _)| *id)
            .collect()
    }

    pub fn forget(&self, ids: &[BlobId]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut state = self.shared.state();
        for id in ids {
            state.kept.remove(id);
        }
        self.shared.write(&state)
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, Retained> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self, state: &Retained) -> Result<()> {
        let path = self.dir.join(RETAINED);
        if state.kept.is_empty() {
            return match fs::remove_file(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
                _ => Ok(()),
            };
        }
        let rows: Vec<(BlobId, u64)> = state.kept.iter().map(|(id, at)| (*id, *at)).collect();
        let writing = self.dir.join(WRITING);
        fs::write(&writing, abi::encode(&rows))?;
        fs::File::open(&writing)?.sync_all()?;
        fs::rename(&writing, &path)?;
        Ok(())
    }
}

impl Drop for Retaining {
    fn drop(&mut self) {
        let mut state = self.shared.state();
        let Some(count) = state.floors.get_mut(&self.from) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            state.floors.remove(&self.from);
        }
    }
}
#[cfg(test)]
mod tests;
