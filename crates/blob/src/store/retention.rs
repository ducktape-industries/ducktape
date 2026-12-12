// The bytes of released blobs a node keeps while something that has not yet applied their release
// holds them: a follower's signed hold, kept as a row until the block past which it lapses, or a
// hold of this process (a snapshot), which ends when it is dropped.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use abi::BlobId;
use fluent31::{Db, Options, WriteBatch};

use super::Result;

const DIR: &str = "retention";
const RETAINED: &str = "retained";
const WRITING: &str = "retained.writing";
const KEPT: u8 = b'k';
const RELEASED: u8 = b'r';
const HOLD: u8 = b'h';

#[derive(Clone)]
pub struct Retention {
    shared: Arc<Shared>,
}

struct Shared {
    db: Db,
    floors: Mutex<BTreeMap<(u64, u64), usize>>,
}

pub struct Retaining {
    floor: (u64, u64),
    shared: Arc<Shared>,
}

impl Retention {
    pub(super) fn open(dir: PathBuf) -> Result<Retention> {
        let options = Options {
            wasm_enabled: false,
            ..Options::default()
        };
        let db = Db::open(dir.join(DIR), options)?;
        let retention = Retention {
            shared: Arc::new(Shared {
                db,
                floors: Mutex::default(),
            }),
        };
        retention.fold(&dir)?;
        Ok(retention)
    }

    fn fold(&self, dir: &Path) -> Result<()> {
        let path = dir.join(RETAINED);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let kept = abi::decode::<Vec<(BlobId, u64)>>(&bytes).map_err(|refusal| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, refusal.sentence)
        })?;
        let mut batch = WriteBatch::new();
        for (id, released) in kept {
            batch.put(kept_key(released, &id), Vec::new());
            batch.put(released_key(&id), released.to_be_bytes().to_vec());
        }
        self.shared.db.write(batch)?;
        for name in [RETAINED, WRITING] {
            match fs::remove_file(dir.join(name)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error.into());
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn hold(&self, from: u64, lapses_past: u64) -> Retaining {
        let floor = (from, lapses_past);
        *self.shared.floors().entry(floor).or_default() += 1;
        Retaining {
            floor,
            shared: self.shared.clone(),
        }
    }

    pub fn hold_until(&self, from: u64, lapses_past: u64) -> Result<()> {
        Ok(self
            .shared
            .db
            .put(hold_key(from, lapses_past), Vec::new())?)
    }

    pub fn keeps(&self, released: u64) -> Result<bool> {
        let lowest = self.lowest_live(released, false)?;
        Ok(lowest.is_some_and(|lowest| lowest < released))
    }

    pub fn keep(&self, ids: &[BlobId], released: u64) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut batch = WriteBatch::new();
        for id in ids {
            if let Some(before) = self.released(id)? {
                batch.delete(kept_key(before, id));
            }
            batch.put(kept_key(released, id), Vec::new());
            batch.put(released_key(id), released.to_be_bytes().to_vec());
        }
        Ok(self.shared.db.write(batch)?)
    }

    pub fn kept(&self, id: &BlobId) -> Result<bool> {
        Ok(self.released(id)?.is_some())
    }

    pub fn due(&self, height: u64) -> Result<Vec<BlobId>> {
        let lowest = self.lowest_live(height, true)?;
        let to = match lowest.and_then(|lowest| lowest.checked_add(1)) {
            Some(above) => [&[KEPT][..], &above.to_be_bytes()].concat(),
            None => vec![KEPT + 1],
        };
        let mut due = Vec::new();
        for row in self
            .shared
            .db
            .iter(Some(&[KEPT][..]), Some(to.as_slice()), false)?
        {
            let (key, _) = row?;
            if let Some(id) = kept_id(&key) {
                due.push(id);
            }
        }
        Ok(due)
    }

    pub fn forget(&self, ids: &[BlobId]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut batch = WriteBatch::new();
        for id in ids {
            let Some(released) = self.released(id)? else {
                continue;
            };
            batch.delete(kept_key(released, id));
            batch.delete(released_key(id));
        }
        Ok(self.shared.db.write(batch)?)
    }

    fn released(&self, id: &BlobId) -> Result<Option<u64>> {
        let Some(row) = self.shared.db.get(&released_key(id))? else {
            return Ok(None);
        };
        let height = row.try_into().map(u64::from_be_bytes).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "a kept blob's release height is not eight bytes",
            )
        })?;
        Ok(Some(height))
    }

    fn lowest_live(&self, height: u64, prune: bool) -> Result<Option<u64>> {
        let held = self
            .shared
            .floors()
            .keys()
            .find(|(_, lapses_past)| *lapses_past >= height)
            .map(|(from, _)| *from);
        let mut lapsed = WriteBatch::new();
        let mut pruned = false;
        let mut signed = None;
        for row in self
            .shared
            .db
            .iter(Some(&[HOLD][..]), Some(&[HOLD + 1][..]), false)?
        {
            let (key, _) = row?;
            let Some((from, lapses_past)) = hold_of(&key) else {
                continue;
            };
            if lapses_past >= height {
                signed = Some(from);
                break;
            }
            if prune {
                lapsed.delete(key);
                pruned = true;
            }
        }
        if pruned {
            self.shared.db.write(lapsed)?;
        }
        Ok(match (held, signed) {
            (Some(held), Some(signed)) => Some(held.min(signed)),
            (held, signed) => held.or(signed),
        })
    }
}

impl Shared {
    fn floors(&self) -> MutexGuard<'_, BTreeMap<(u64, u64), usize>> {
        self.floors.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Retaining {
    fn drop(&mut self) {
        let mut floors = self.shared.floors();
        let Some(count) = floors.get_mut(&self.floor) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            floors.remove(&self.floor);
        }
    }
}

fn kept_key(released: u64, id: &BlobId) -> Vec<u8> {
    [&[KEPT][..], &released.to_be_bytes(), &abi::encode(id)].concat()
}

fn kept_id(key: &[u8]) -> Option<BlobId> {
    abi::decode(key.get(1 + size_of::<u64>()..)?).ok()
}

fn released_key(id: &BlobId) -> Vec<u8> {
    [&[RELEASED][..], &abi::encode(id)].concat()
}

fn hold_key(from: u64, lapses_past: u64) -> Vec<u8> {
    [&[HOLD][..], &from.to_be_bytes(), &lapses_past.to_be_bytes()].concat()
}

fn hold_of(key: &[u8]) -> Option<(u64, u64)> {
    let from = key.get(1..9)?.try_into().ok()?;
    let lapses_past = key.get(9..17)?.try_into().ok()?;
    Some((u64::from_be_bytes(from), u64::from_be_bytes(lapses_past)))
}

#[cfg(test)]
mod tests;
