// The blobs blocks marked released, and the holds that keep their bytes: a follower's signed hold, a
// row until the block past which it lapses, or one of this process (a snapshot), until it is dropped.
// The store's sweep claims a page of what no hold keeps; a block naming a claimed blob waits for it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use abi::BlobId;
use fluent31::{Db, Options, WriteBatch};

use super::{Blobs, Error, Result, index_writing};

pub(super) const DIR: &str = "retention";
const RETAINED: &str = "retained";
const WRITING: &str = "retained.writing";
const KEPT: u8 = b'k';
const RELEASED: u8 = b'r';
const HOLD: u8 = b'h';

pub struct Retention {
    db: Db,
    index: Mutex<Index>,
    left: Condvar,
}

/// Which of the blobs it is asked about the state a block committed names.
pub type Names =
    Arc<dyn Fn(&[BlobId]) -> std::result::Result<BTreeSet<BlobId>, String> + Send + Sync>;

#[derive(Clone)]
struct Committed {
    height: u64,
    names: Names,
}

struct Leaving {
    ids: BTreeSet<BlobId>,
    newest: u64,
}

/// A page of released blobs the sweep has in hand until it drops.
pub(super) struct Claim<'a> {
    rows: Vec<(u64, BlobId)>,
    names: Names,
    retention: &'a Retention,
}

/// The holds the rows and this process name, held beside the rows, and a key no kept row lies below,
/// where a read of the kept rows starts: a deleted row costs a read as much as a live one until the
/// store compacts it away. `naming` is what a block names and `committed` does not hold yet.
struct Index {
    floors: BTreeMap<(u64, u64), usize>,
    signed: BTreeSet<(u64, u64)>,
    lapsing: BTreeSet<(u64, u64)>,
    first_kept: Vec<u8>,
    committed: Option<Committed>,
    naming: BTreeSet<BlobId>,
    leaving: Option<Leaving>,
    #[cfg(test)]
    waited: bool,
}

impl Default for Index {
    fn default() -> Index {
        Index {
            floors: BTreeMap::new(),
            signed: BTreeSet::new(),
            lapsing: BTreeSet::new(),
            first_kept: vec![KEPT],
            committed: None,
            naming: BTreeSet::new(),
            leaving: None,
            #[cfg(test)]
            waited: false,
        }
    }
}

pub struct Retaining {
    floor: (u64, u64),
    store: Blobs,
}

impl Blobs {
    pub fn hold(&self, from: u64, lapses_past: u64) -> Retaining {
        let floor = (from, lapses_past);
        let mut index = self.retention().once_left(|leaving| leaving.newest > from);
        *index.floors.entry(floor).or_default() += 1;
        drop(index);
        Retaining {
            floor,
            store: self.clone(),
        }
    }
}

impl Retention {
    pub(super) fn fork_to(&self, to: &Path) -> Result<()> {
        Blobs::fork_rows(&self.db, to, DIR)
    }

    pub(super) fn open(dir: PathBuf) -> Result<Retention> {
        let options = Options {
            wasm_enabled: false,
            ..Options::default()
        };
        let db = Db::open(dir.join(DIR), options)?;
        let retention = Retention {
            db,
            index: Mutex::default(),
            left: Condvar::new(),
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
        self.db.write(batch)?;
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
            .db
            .iter(Some(&[HOLD][..]), Some(&[HOLD + 1][..]), false)?
        {
            let (key, _) = row?;
            if let Some((from, lapses_past)) = hold_of(&key) {
                index.sign(from, lapses_past);
            }
        }
        *self.index() = index;
        Ok(())
    }

    /// The blobs a block names, told before it writes their bytes: no claim takes one from here until
    /// claims read the state it commits, and it waits for the one claim that may have some in hand.
    pub fn naming(&self, ids: BTreeSet<BlobId>) {
        self.index().naming.extend(ids.iter().copied());
        let taken = |leaving: &Leaving| ids.iter().any(|id| leaving.ids.contains(id));
        drop(self.once_left(taken));
    }

    /// A block committed this state and marked what it released: claims read it from here on.
    pub fn committed(&self, height: u64, names: Names) {
        let mut index = self.index();
        index.committed = Some(Committed { height, names });
        index.naming.clear();
    }

    /// The state last committed is about to be replaced: once this returns no claim reads it, and
    /// none is taken until a block commits.
    pub fn uncommitted(&self) {
        self.once_left(|_| true).committed = None;
    }

    /// Takes the next marked blobs, then the `freed`: their marks went while a delta still needed them,
    /// so they are past every hold, unless a block has marked or is naming one again.
    pub(super) fn claim(&self, most: usize, freed: &[BlobId]) -> Result<Option<Claim<'_>>> {
        let mut index = self.index();
        let Some(Committed { height, names }) = index.committed.clone() else {
            return Ok(None);
        };
        let lapsed = index.lapse(height);
        let mut rows = self.due(&mut index, height, most)?;
        for id in freed {
            let again = index.naming.contains(id) || self.released(id)?.is_some();
            if !again && rows.len() < most {
                rows.push((0, *id));
            }
        }
        let newest = rows.iter().map(|(released, _)| *released).max();
        index.leaving = newest.map(|newest| Leaving {
            ids: rows.iter().map(|(_, id)| *id).collect(),
            newest,
        });
        drop(index);
        let claim = newest.map(|_| Claim {
            rows,
            names,
            retention: self,
        });
        self.unsign(&lapsed)?;
        Ok(claim)
    }

    #[cfg(test)]
    pub(super) fn unlocked(&self) -> bool {
        self.index.try_lock().is_ok()
    }

    /// Waits until the sweep, which a block woke, has nothing left that it may claim.
    #[cfg(any(test, feature = "testkit"))]
    pub fn swept(&self) {
        let mut index = self.index();
        while let Some(height) = index.committed.as_ref().map(|state| state.height) {
            let lapsed = index.lapse(height);
            self.unsign(&lapsed).expect("the rows are written");
            let left = self.due(&mut index, height, 1).expect("the rows are read");
            let clear = left.is_empty() && index.leaving.is_none();
            if clear {
                return;
            }
            index = self
                .left
                .wait(index)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub fn hold_until(&self, from: u64, lapses_past: u64) -> Result<()> {
        let mut index = self.once_left(|leaving| leaving.newest > from);
        self.db.put(hold_key(from, lapses_past), Vec::new())?;
        index.sign(from, lapses_past);
        Ok(())
    }

    /// Marks the blobs released at a height; a blob marked already keeps its newer mark.
    pub fn keep(&self, ids: &[BlobId], released: u64) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let ids: BTreeSet<&BlobId> = ids.iter().collect();
        let mut index = self.index();
        let mut batch = WriteBatch::new();
        for id in &ids {
            if let Some(before) = self.released(id)? {
                if before >= released {
                    continue;
                }
                batch.delete(kept_key(before, id));
            }
            let kept = kept_key(released, id);
            if kept < index.first_kept {
                index.first_kept.clone_from(&kept);
            }
            batch.put(kept, Vec::new());
            batch.put(released_key(id), released.to_be_bytes().to_vec());
        }
        Ok(self.db.write(batch)?)
    }

    pub fn kept(&self, id: &BlobId) -> Result<bool> {
        Ok(self.released(id)?.is_some())
    }

    /// The first rows marked at or below `height` that no hold keeps and no block is naming.
    fn due(&self, index: &mut Index, height: u64, most: usize) -> Result<Vec<(u64, BlobId)>> {
        let newest = index.lowest_live(height).unwrap_or(height).min(height);
        let to = match newest.checked_add(1) {
            Some(above) => kept_from(above),
            None => vec![KEPT + 1],
        };
        let from = index.first_kept.clone().min(to.clone());
        let mut rows = self
            .db
            .iter(Some(from.as_slice()), Some(to.as_slice()), false)?
            .peekable();
        match rows.peek() {
            Some(Ok((first, _))) => index.first_kept.clone_from(first),
            Some(Err(_)) => {}
            None if index.first_kept < to => index.first_kept = to,
            None => {}
        }
        let naming = &index.naming;
        rows.filter_map(|row| match row {
            Ok((key, _)) => kept_row(&key).map(Ok),
            Err(error) => Some(Err(error.into())),
        })
        .filter(|row| !matches!(row, Ok((_, id)) if naming.contains(id)))
        .take(most)
        .collect()
    }

    /// Drops these marks, and not a newer one a block left on the same blob since. A block marks
    /// blobs meanwhile and waits for nothing here: a mark it wrote under this one is read again.
    fn unmark(&self, rows: &[(u64, BlobId)]) -> Result<()> {
        loop {
            let mut marks = self.db.begin();
            for (released, id) in rows {
                marks.delete(kept_key(*released, id))?;
                let row = released_key(id);
                let newest = marks.get(&row)?.as_deref() == Some(&released.to_be_bytes()[..]);
                if newest {
                    marks.delete(row)?;
                }
            }
            index_writing();
            let done = marks.commit();
            let marked_since = matches!(done, Err(fluent31::Error::Conflict));
            if !marked_since {
                return Ok(done?);
            }
        }
    }

    fn index(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The index, once no claim in hand is one `taken` names.
    fn once_left(&self, taken: impl Fn(&Leaving) -> bool) -> MutexGuard<'_, Index> {
        self.left
            .wait_while(self.index(), |index| {
                let waits = index.leaving.as_ref().is_some_and(&taken);
                #[cfg(test)]
                {
                    index.waited |= waits;
                }
                waits
            })
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn released(&self, id: &BlobId) -> Result<Option<u64>> {
        let Some(row) = self.db.get(&released_key(id))? else {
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
        index_writing();
        Ok(self.db.write(batch)?)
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
}

impl Claim<'_> {
    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    /// The blobs the committed state names, and those it does not.
    pub(super) fn asked(&self) -> Result<(Vec<BlobId>, Vec<BlobId>)> {
        let ids: Vec<BlobId> = self.rows.iter().map(|(_, id)| *id).collect();
        let named = (self.names)(&ids).map_err(Error::Unread)?;
        Ok(ids.into_iter().partition(|id| named.contains(id)))
    }

    pub(super) fn unmark(&self) -> Result<()> {
        self.retention.unmark(&self.rows)
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.retention.index().leaving = None;
        self.retention.left.notify_all();
    }
}

impl Drop for Retaining {
    fn drop(&mut self) {
        let mut index = self.store.retention().index();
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
