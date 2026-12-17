// The bytes of released blobs a node keeps while a hold below their release is live: a follower's
// signed hold, a row until the block past which it lapses, or one of this process (a snapshot),
// which ends when it is dropped. Its holds and kept heights are indexed in memory beside its rows.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use abi::BlobId;
use fluent31::{Db, Options, WriteBatch};

use super::Result;

pub(super) const DIR: &str = "retention";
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
    index: Mutex<Index>,
}

/// What the rows say, held beside them: every hold, and how many blobs are kept at each height.
#[derive(Default)]
struct Index {
    floors: BTreeMap<(u64, u64), usize>,
    signed: BTreeSet<(u64, u64)>,
    lapsing: BTreeSet<(u64, u64)>,
    kept_at: BTreeMap<u64, usize>,
}

pub struct Retaining {
    floor: (u64, u64),
    shared: Arc<Shared>,
}

impl Retention {
    pub(super) fn fork_to(&self, to: &Path) -> Result<()> {
        super::Blobs::fork_rows(&self.shared.db, to, DIR)
    }

    pub(super) fn open(dir: PathBuf) -> Result<Retention> {
        let options = Options {
            wasm_enabled: false,
            ..Options::default()
        };
        let db = Db::open(dir.join(DIR), options)?;
        let retention = Retention {
            shared: Arc::new(Shared {
                db,
                index: Mutex::default(),
            }),
        };
        retention.fold(&dir)?;
        retention.recall()?;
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

    fn recall(&self) -> Result<()> {
        let mut index = Index::default();
        for row in self
            .shared
            .db
            .iter(Some(&[KEPT][..]), Some(&[KEPT + 1][..]), false)?
        {
            let (key, _) = row?;
            if let Some((released, _)) = kept_row(&key) {
                *index.kept_at.entry(released).or_default() += 1;
            }
        }
        for row in self
            .shared
            .db
            .iter(Some(&[HOLD][..]), Some(&[HOLD + 1][..]), false)?
        {
            let (key, _) = row?;
            if let Some((from, lapses_past)) = hold_of(&key) {
                index.sign(from, lapses_past);
            }
        }
        *self.shared.index() = index;
        Ok(())
    }

    pub fn hold(&self, from: u64, lapses_past: u64) -> Retaining {
        let floor = (from, lapses_past);
        *self.shared.index().floors.entry(floor).or_default() += 1;
        Retaining {
            floor,
            shared: self.shared.clone(),
        }
    }

    pub fn hold_until(&self, from: u64, lapses_past: u64) -> Result<()> {
        self.shared
            .db
            .put(hold_key(from, lapses_past), Vec::new())?;
        self.shared.index().sign(from, lapses_past);
        Ok(())
    }

    pub fn keeps(&self, released: u64) -> bool {
        let lowest = self.shared.index().lowest_live(released);
        lowest.is_some_and(|lowest| lowest < released)
    }

    pub fn keep(&self, ids: &[BlobId], released: u64) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let ids: BTreeSet<&BlobId> = ids.iter().collect();
        let mut batch = WriteBatch::new();
        let mut left = Vec::new();
        for id in &ids {
            if let Some(before) = self.released(id)? {
                batch.delete(kept_key(before, id));
                left.push(before);
            }
            batch.put(kept_key(released, id), Vec::new());
            batch.put(released_key(id), released.to_be_bytes().to_vec());
        }
        self.shared.db.write(batch)?;
        let mut index = self.shared.index();
        index.left(&left);
        *index.kept_at.entry(released).or_default() += ids.len();
        Ok(())
    }

    pub fn kept(&self, id: &BlobId) -> Result<bool> {
        Ok(self.released(id)?.is_some())
    }

    pub fn due(&self, height: u64) -> Result<impl Iterator<Item = Result<BlobId>>> {
        let (lapsed, lowest, first) = {
            let mut index = self.shared.index();
            let lapsed = index.lapse(height);
            let first = index.kept_at.keys().next().copied();
            (lapsed, index.lowest_live(height), first)
        };
        self.unsign(&lapsed)?;
        let every_release_is_held = |first: &u64| lowest.is_some_and(|lowest| lowest < *first);
        let rows = match first.filter(|first| !every_release_is_held(first)) {
            Some(first) => {
                let from = kept_from(first);
                let to = match lowest.and_then(|lowest| lowest.checked_add(1)) {
                    Some(above) => kept_from(above),
                    None => vec![KEPT + 1],
                };
                let rows = self
                    .shared
                    .db
                    .iter(Some(from.as_slice()), Some(to.as_slice()), false)?;
                Some(rows)
            }
            None => None,
        };
        Ok(rows.into_iter().flatten().filter_map(|row| match row {
            Ok((key, _)) => kept_row(&key).map(|(_, id)| Ok(id)),
            Err(error) => Some(Err::<BlobId, super::Error>(error.into())),
        }))
    }

    pub fn forget(&self, ids: &[BlobId]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let ids: BTreeSet<&BlobId> = ids.iter().collect();
        let mut batch = WriteBatch::new();
        let mut left = Vec::new();
        for id in ids {
            let Some(released) = self.released(id)? else {
                continue;
            };
            batch.delete(kept_key(released, id));
            batch.delete(released_key(id));
            left.push(released);
        }
        self.shared.db.write(batch)?;
        self.shared.index().left(&left);
        Ok(())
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

    fn unsign(&self, lapsed: &[(u64, u64)]) -> Result<()> {
        if lapsed.is_empty() {
            return Ok(());
        }
        let mut batch = WriteBatch::new();
        for (from, lapses_past) in lapsed {
            batch.delete(hold_key(*from, *lapses_past));
        }
        Ok(self.shared.db.write(batch)?)
    }
}

impl Index {
    fn sign(&mut self, from: u64, lapses_past: u64) {
        self.signed.insert((from, lapses_past));
        self.lapsing.insert((lapses_past, from));
    }

    fn lapse(&mut self, height: u64) -> Vec<(u64, u64)> {
        let live = self.lapsing.split_off(&(height, 0));
        let lapsed = std::mem::replace(&mut self.lapsing, live);
        let lapsed: Vec<(u64, u64)> = lapsed
            .into_iter()
            .map(|(lapses_past, from)| (from, lapses_past))
            .collect();
        for hold in &lapsed {
            self.signed.remove(hold);
        }
        lapsed
    }

    fn lowest_live(&self, height: u64) -> Option<u64> {
        let live = |(from, lapses_past): &(u64, u64)| (*lapses_past >= height).then_some(*from);
        let held = self.floors.keys().find_map(live);
        let signed = self.signed.iter().find_map(live);
        match (held, signed) {
            (Some(held), Some(signed)) => Some(held.min(signed)),
            (held, signed) => held.or(signed),
        }
    }

    fn left(&mut self, heights: &[u64]) {
        for height in heights {
            let Some(rows) = self.kept_at.get_mut(height) else {
                continue;
            };
            *rows -= 1;
            if *rows == 0 {
                self.kept_at.remove(height);
            }
        }
    }
}

impl Shared {
    fn index(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Retaining {
    fn drop(&mut self) {
        let mut index = self.shared.index();
        let Some(count) = index.floors.get_mut(&self.floor) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            index.floors.remove(&self.floor);
        }
    }
}

fn kept_from(released: u64) -> Vec<u8> {
    [&[KEPT][..], &released.to_be_bytes()].concat()
}

fn kept_key(released: u64, id: &BlobId) -> Vec<u8> {
    [kept_from(released), abi::encode(id)].concat()
}

fn kept_row(key: &[u8]) -> Option<(u64, BlobId)> {
    let released = key.get(1..1 + size_of::<u64>())?.try_into().ok()?;
    let id = abi::decode(key.get(1 + size_of::<u64>()..)?).ok()?;
    Some((u64::from_be_bytes(released), id))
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
