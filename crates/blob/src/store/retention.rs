// The blobs blocks marked released, and the holds that keep their bytes: a signed one, a row until the
// block it lapses past, or one of this process, until it is dropped. The sweep claims what no hold keeps
// and the oldest of what outgrows the disk's room, and deletes it a blob at a time: a block, a hold or a
// takeover takes back what it has not come to and waits for the one it is deleting, never for a page,
// nor for the read that finds one.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use abi::BlobId;
use disk::{Table, Together};
use fluent31::{Options, WriteBatch};
use tokio::sync::watch;

use super::{Blobs, Error, Result, index_reading, index_writing, reopened};

pub(super) const DIR: &str = "retention";
const RETAINED: &str = "retained";
const WRITING: &str = "retained.writing";
const KEPT: u8 = b'k';
const RELEASED: u8 = b'r';
const HOLD: u8 = b'h';

pub struct Retention {
    db: Table,
    index: Mutex<Index>,
    left: Condvar,
    /// The newest release height some of whose blobs may have left. One released past it is here or still
    /// marked, so a reader is never told that it was not. This process says it of what it saw itself, from
    /// the state it opened on, so no row has to be right beside a delete, a stop or an older release.
    let_go: watch::Sender<u64>,
}

/// Which of the blobs it is asked about the state a block committed names.
pub type Names =
    Arc<dyn Fn(&[BlobId]) -> std::result::Result<BTreeSet<BlobId>, String> + Send + Sync>;

#[derive(Clone)]
struct Committed {
    height: u64,
    names: Names,
}

/// The blobs a claim took and still has, and the one it is deleting.
struct Leaving {
    ids: BTreeMap<BlobId, Claimed>,
    hand: Option<BlobId>,
}

struct Claimed {
    mark: Mark,
    reached: bool,
    marked_again: bool,
}

/// A released blob, and the bytes it takes on the disk once the sweep has weighed it.
#[derive(Clone, Copy)]
struct Mark {
    released: u64,
    id: BlobId,
    weighs: Option<u64>,
}

/// The weighed bytes of released blobs still here, and the height the lowest hold keeps from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lingering {
    pub bytes: u64,
    pub held_from: Option<u64>,
}

/// The bytes of every kept row whose key lies below `to`. The rows from there on wait to be weighed.
struct Weighed {
    to: Vec<u8>,
    bytes: u64,
}

/// A page of released blobs the sweep goes through, and the marks of those it came to.
pub(super) struct Claim<'a> {
    marks: Vec<Mark>,
    names: Names,
    retention: &'a Retention,
    reached: Vec<Mark>,
    unmarked: bool,
}

/// The holds the rows and this process name, held beside the rows, and a key no kept row lies below,
/// where a read of the kept rows starts: a deleted row costs a read as much as a live one until the
/// store compacts it away. Of the signed holds that lapse past one block it holds the lowest alone,
/// so however many ask, their rows are no more than the blocks a hold outlives. `naming` is what a
/// block names and `committed` does not hold yet.
struct Index {
    floors: BTreeMap<(u64, u64), usize>,
    /// The height each signed hold keeps from, by the block past which it lapses.
    signed: BTreeMap<u64, u64>,
    first_kept: Vec<u8>,
    /// The lowest row marked since a read of the kept rows began, which that read may not have seen.
    marked_since: Option<Vec<u8>>,
    weighed: Weighed,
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
            signed: BTreeMap::new(),
            first_kept: vec![KEPT],
            marked_since: None,
            weighed: Weighed::default(),
            committed: None,
            naming: BTreeSet::new(),
            leaving: None,
            #[cfg(test)]
            waited: false,
        }
    }
}

impl Default for Weighed {
    fn default() -> Weighed {
        Weighed {
            to: vec![KEPT],
            bytes: 0,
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
        let mut index = self.retention().taken_back(|mark| mark.released > from);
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
        Ok(self.db.fork_to(to, DIR)?)
    }

    pub(super) fn open(dir: &Path) -> Result<Retention> {
        reopened(|| Retention::read(dir))
    }

    fn read(dir: &Path) -> Result<Retention> {
        let options = || Options {
            wasm_enabled: false,
            ..Options::default()
        };
        let db = Table::open(&dir.join(DIR), options)?;
        let retention = Retention {
            db,
            index: Mutex::default(),
            left: Condvar::new(),
            let_go: watch::Sender::new(0),
        };
        retention.fold(dir)?;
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
        let mut covered = Vec::new();
        for row in self
            .db
            .iter(Some(&[HOLD][..]), Some(&[HOLD + 1][..]), false)?
        {
            let (key, _) = row?;
            if let Some((from, lapses_past)) = hold_of(&key) {
                covered.extend(index.sign(from, lapses_past));
            }
        }
        *self.index() = index;
        self.unsign(&covered)
    }

    /// The blobs a block names, told before it writes their bytes: no claim takes one from here until
    /// claims read the state it commits, and the one claim there may be gives back those it has not
    /// deleted.
    pub fn naming(&self, ids: BTreeSet<BlobId>) {
        self.index().naming.extend(ids.iter().copied());
        drop(self.taken_back(|mark| ids.contains(&mark.id)));
    }

    /// A block committed this state and marked what it released: claims read it from here on.
    pub fn committed(&self, height: u64, names: Names) {
        let mut index = self.index();
        index.committed = Some(Committed { height, names });
        index.naming.clear();
    }

    /// The state last committed is about to be replaced: once this returns no claim deletes what it
    /// says, and none is taken until a block commits.
    pub fn uncommitted(&self) {
        self.taken_back(|_| true).committed = None;
    }

    /// Blobs that came only after a block named them, once they are in the store: marks those the state
    /// last committed names no more, since the block that released them had nothing here to mark. While no
    /// state is committed it marks them all, for the sweep asks the state again before one goes.
    pub fn came(&self, ids: &[BlobId]) -> Result<()> {
        let committed = self.index().committed.clone();
        let (height, named) = match committed {
            Some(Committed { height, names }) => (height, names(ids).map_err(Error::Unread)?),
            None => (0, BTreeSet::new()),
        };
        let unnamed: Vec<BlobId> = ids
            .iter()
            .filter(|id| !named.contains(id))
            .copied()
            .collect();
        self.keep(&unnamed, height)
    }

    /// Takes the next marked blobs, then the `freed`: their marks went while a delta still needed them,
    /// so they are past every hold, unless a block has marked or is naming one again.
    pub(super) fn claim(&self, most: usize, freed: &[BlobId]) -> Result<Option<Claim<'_>>> {
        let mut index = self.index();
        let Some(height) = index.committed.as_ref().map(|state| state.height) else {
            return Ok(None);
        };
        let lapsed = index.lapse(height);
        let to = index.due_below(height);
        drop(index);
        self.unsign(&lapsed)?;
        let (index, mut marks) = self.first(to, most, |_| true)?;
        let Some(Committed { height, names }) = index.committed.clone() else {
            return Ok(None);
        };
        let to = index.due_below(height);
        marks.retain(|mark| mark.key() < to);
        for id in freed {
            let again = index.naming.contains(id) || self.released(id)?.is_some();
            if !again && marks.len() < most {
                marks.push(Mark {
                    released: 0,
                    id: *id,
                    weighs: None,
                });
            }
        }
        Ok(self.taken(index, marks, names))
    }

    /// Takes the oldest blobs that holds keep, as many as outweigh the `room`. No hold stands against
    /// it, whoever has it, so no number of holds keeps more.
    pub(super) fn claim_over(&self, room: u64, most: usize) -> Result<Option<Claim<'_>>> {
        let index = self.index();
        let mut over = index.weighed.bytes.saturating_sub(room);
        if over == 0 {
            return Ok(None);
        }
        let to = index.weighed.to.clone();
        drop(index);
        let (index, marks) = self.first(to, most, |mark| {
            let wanted = over > 0;
            over = over.saturating_sub(mark.weighs.unwrap_or(0));
            wanted
        })?;
        let Some(Committed { names, .. }) = index.committed.clone() else {
            return Ok(None);
        };
        Ok(self.taken(index, marks, names))
    }

    /// Blobs released up to this height may be gone from here on.
    fn leaves(&self, height: u64) {
        self.let_go.send_if_modified(|let_go| {
            let further = height > *let_go;
            *let_go = height.max(*let_go);
            further
        });
    }

    /// The blocks from here on run on the state at this height. What the ones before released may have
    /// left while another process ran them, or never have been here where another node gave the state.
    pub fn opened(&self, height: u64) {
        self.uncommitted();
        self.leaves(height);
    }

    fn taken(
        &self,
        mut index: MutexGuard<'_, Index>,
        marks: Vec<Mark>,
        names: Names,
    ) -> Option<Claim<'_>> {
        let newest = marks.iter().map(|mark| mark.released).max()?;
        let weighed = marks.iter().map(|mark| index.weighed.holds(mark)).sum();
        index.weighed.bytes = index.weighed.bytes.saturating_sub(weighed);
        let claimed = |mark: &Mark| Claimed {
            mark: *mark,
            reached: false,
            marked_again: false,
        };
        index.leaving = Some(Leaving {
            ids: marks.iter().map(|mark| (mark.id, claimed(mark))).collect(),
            hand: None,
        });
        self.leaves(newest);
        drop(index);
        Some(Claim {
            marks,
            names,
            retention: self,
            reached: Vec::new(),
            unmarked: false,
        })
    }

    /// Writes beside each of the next `most` kept marks what its blob `weighs` and counts it, up to the
    /// newest block, which may still mark more. Whether every mark below that block is weighed now.
    pub(super) fn weigh(
        &self,
        most: usize,
        weighs: impl Fn(&BlobId) -> Result<u64>,
    ) -> Result<bool> {
        let (from, to) = {
            let index = self.index();
            let Some(Committed { height, .. }) = &index.committed else {
                return Ok(true);
            };
            let from = index.weighed.to.clone().max(index.first_kept.clone());
            (from, kept_from(*height))
        };
        if from >= to {
            return Ok(true);
        }
        let mut marks = self
            .rows(&from, &to)?
            .take(most)
            .collect::<Result<Vec<Mark>>>()?;
        let mut fresh = Vec::new();
        for mark in marks.iter_mut().filter(|mark| mark.weighs.is_none()) {
            let bytes = weighs(&mark.id)?;
            mark.weighs = Some(bytes);
            fresh.push((mark.key(), bytes));
        }
        self.write_weights(&fresh)?;
        let all = marks.len() < most;
        let mut index = self.index();
        for mark in &marks {
            if self.db.get(&mark.key())?.is_some() {
                index.weighed.bytes += mark.weighs.unwrap_or(0);
            }
        }
        index.weighed.to = match marks.last() {
            Some(last) if !all => [last.key(), vec![0]].concat(),
            _ => to,
        };
        Ok(all)
    }

    fn write_weights(&self, fresh: &[(Vec<u8>, u64)]) -> Result<()> {
        if fresh.is_empty() {
            return Ok(());
        }
        self.together(|marks| {
            for (key, bytes) in fresh {
                if marks.get(key)?.is_some() {
                    marks.put(key.clone(), bytes.to_be_bytes().to_vec())?;
                }
            }
            Ok(())
        })
    }

    /// Every blob a block released past the height this holds is in the store, or marked as to come.
    pub fn let_go(&self) -> watch::Receiver<u64> {
        self.let_go.subscribe()
    }

    pub fn lingering(&self) -> Lingering {
        let index = self.index();
        let height = index.committed.as_ref().map_or(0, |state| state.height);
        Lingering {
            bytes: index.weighed.bytes,
            held_from: index.lowest_live(height),
        }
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
            let to = index.due_below(height);
            let from = index.first_kept.clone().min(to.clone());
            let mut due = self.rows(&from, &to).expect("the rows are read");
            let none_due = due.all(|row| {
                let mark = row.expect("the rows are read");
                index.naming.contains(&mark.id)
            });
            drop(due);
            let clear = none_due && index.leaving.is_none();
            if clear {
                return;
            }
            index = self
                .left
                .wait(index)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Keeps the blobs released past `from` until the block past which this lapses, for as long as the
    /// disk has the room, and answers how far back that reaches: to `from`, or only to the height past
    /// which none has left yet.
    pub fn hold_until(&self, from: u64, lapses_past: u64) -> Result<u64> {
        let mut index = self.taken_back(|mark| mark.released > from);
        let covered = |held: &u64| *held <= from;
        if !index.signed.get(&lapses_past).is_some_and(covered) {
            let mut batch = WriteBatch::new();
            batch.put(hold_key(from, lapses_past), Vec::new());
            if let Some((higher, _)) = index.sign(from, lapses_past) {
                batch.delete(hold_key(higher, lapses_past));
            }
            self.db.write(batch)?;
        }
        Ok(from.max(*self.let_go.borrow()))
    }

    /// Marks the blobs released at a height, or at the newest committed one where that is past it: what
    /// is kept of the blocks before was weighed already. A blob marked already keeps its newer mark.
    pub fn keep(&self, ids: &[BlobId], released: u64) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let ids: BTreeSet<&BlobId> = ids.iter().collect();
        let mut index = self.index();
        let committed = index.committed.as_ref().map(|state| state.height);
        let released = released.max(committed.unwrap_or(0));
        let mut moved = 0;
        let mut batch = WriteBatch::new();
        for id in &ids {
            let mut released = released;
            let its_mark_goes = index.marks_again(id);
            if let Some(before) = self.released(id)? {
                let stays_marked = before >= released && !its_mark_goes;
                if stays_marked {
                    continue;
                }
                moved += self.counted(&index, before, id)?;
                batch.delete(kept_key(before, id));
                released = released.max(before);
            }
            let kept = kept_key(released, id);
            index.marks(&kept);
            batch.put(kept, Vec::new());
            batch.put(released_key(id), released.to_be_bytes().to_vec());
        }
        self.db.write(batch)?;
        index.weighed.bytes = index.weighed.bytes.saturating_sub(moved);
        Ok(())
    }

    /// What a mark adds to the bytes weighed: nothing while a claim has it in hand, which took it out.
    fn counted(&self, index: &Index, released: u64, id: &BlobId) -> Result<u64> {
        let leaving = index.leaving.as_ref();
        if leaving.is_some_and(|leaving| leaving.ids.contains_key(id)) {
            return Ok(0);
        }
        let key = kept_key(released, id);
        let mark = self.db.get(&key)?.and_then(|row| marked(&key, &row));
        Ok(mark.map_or(0, |mark| index.weighed.holds(&mark)))
    }

    pub fn kept(&self, id: &BlobId) -> Result<bool> {
        Ok(self.released(id)?.is_some())
    }

    /// Whether a mark stands that takes this blob with it. One the sweep came to already is about to go,
    /// so it takes nothing that landed since.
    pub fn will_take(&self, id: &BlobId) -> Result<bool> {
        let index = self.index();
        Ok(!index.mark_goes(id) && self.released(id)?.is_some())
    }

    /// The first kept rows below `to`, as far as `wanted` goes along, but for those a block is naming or
    /// marked again meanwhile, and the index as that says. The rows are read with the index let go: the
    /// first read after an open passes every row deleted since the store last compacted them away, and
    /// each block takes the index.
    fn first(
        &self,
        to: Vec<u8>,
        most: usize,
        mut wanted: impl FnMut(&Mark) -> bool,
    ) -> Result<(MutexGuard<'_, Index>, Vec<Mark>)> {
        let from = self.index().begins_to_read().min(to.clone());
        let mut rows = self.rows(&from, &to)?.peekable();
        index_reading();
        let reached = match rows.peek() {
            Some(Ok(first)) => first.key(),
            Some(Err(_)) | None => to,
        };
        let mut marks = rows
            .take_while(|row| row.as_ref().map_or(true, &mut wanted))
            .take(most)
            .collect::<Result<Vec<Mark>>>()?;
        let mut index = self.index();
        index.has_read(reached);
        marks.retain(|mark| !index.naming.contains(&mark.id));
        let mut still_marked = Vec::with_capacity(marks.len());
        for mark in marks {
            if self.db.get(&mark.key())?.is_some() {
                still_marked.push(mark);
            }
        }
        Ok((index, still_marked))
    }

    fn rows(&self, from: &[u8], to: &[u8]) -> Result<impl Iterator<Item = Result<Mark>> + use<>> {
        let rows = self.db.iter(Some(from), Some(to), false)?;
        Ok(rows.filter_map(|row| match row {
            Ok((key, value)) => marked(&key, &value).map(Ok),
            Err(error) => Some(Err(error.into())),
        }))
    }

    /// Drops these marks, and not one left on the same blob since.
    fn unmark(&self, gone: &[Mark]) -> Result<()> {
        self.together(|marks| {
            for mark in gone {
                if self.index().marked_again(&mark.id) {
                    continue;
                }
                marks.delete(mark.key())?;
                let row = released_key(&mark.id);
                let newest = marks.get(&row)?.as_deref() == Some(&mark.released.to_be_bytes()[..]);
                if newest {
                    marks.delete(row)?;
                }
            }
            Ok(())
        })
    }

    /// Writes to the marks beside the blocks, which mark blobs meanwhile and wait for nothing here: a
    /// row one wrote under this is read again.
    fn together(&self, write: impl Fn(&mut Together<'_>) -> Result<()>) -> Result<()> {
        loop {
            let mut marks = self.db.begin();
            write(&mut marks)?;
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

    /// The index, once no claim deletes a blob `kept` names: one it has not come to is its no more, and
    /// the one it is deleting is waited for.
    fn taken_back(&self, kept: impl Fn(&Mark) -> bool) -> MutexGuard<'_, Index> {
        self.left
            .wait_while(self.index(), |index| {
                let waits = index.gives_back(&kept);
                #[cfg(test)]
                {
                    index.waited |= waits;
                }
                waits
            })
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn released(&self, id: &BlobId) -> Result<Option<u64>> {
        let row = self.db.get(&released_key(id))?;
        row.map(|row| number_of(&row)).transpose()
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
    /// Takes from the claim every blob `kept` names that it has not come to; whether it is deleting one.
    fn gives_back(&mut self, kept: impl Fn(&Mark) -> bool) -> bool {
        let Index {
            leaving, weighed, ..
        } = self;
        let Some(Leaving { ids, hand }) = leaving else {
            return false;
        };
        ids.retain(|_, claimed| {
            let back = !claimed.reached && kept(&claimed.mark);
            if back {
                weighed.bytes += weighed.holds(&claimed.mark);
            }
            !back
        });
        hand.and_then(|id| ids.get(&id))
            .is_some_and(|claimed| kept(&claimed.mark))
    }

    /// Whether the claim came to this blob, so its mark goes; the one left now is no longer the claim's.
    fn marks_again(&mut self, id: &BlobId) -> bool {
        let leaving = self.leaving.as_mut();
        let claimed = leaving.and_then(|leaving| leaving.ids.get_mut(id));
        let Some(claimed) = claimed.filter(|claimed| claimed.reached) else {
            return false;
        };
        claimed.marked_again = true;
        true
    }

    fn mark_goes(&self, id: &BlobId) -> bool {
        let leaving = self.leaving.as_ref();
        let claimed = leaving.and_then(|leaving| leaving.ids.get(id));
        claimed.is_some_and(|claimed| claimed.reached && !claimed.marked_again)
    }

    fn marked_again(&self, id: &BlobId) -> bool {
        let leaving = self.leaving.as_ref();
        let claimed = leaving.and_then(|leaving| leaving.ids.get(id));
        claimed.is_some_and(|claimed| claimed.marked_again)
    }

    /// The key below which every kept row was marked at or below `height` and is kept by no hold.
    fn due_below(&self, height: u64) -> Vec<u8> {
        let newest = self.lowest_live(height).unwrap_or(height).min(height);
        match newest.checked_add(1) {
            Some(above) => kept_from(above),
            None => vec![KEPT + 1],
        }
    }

    fn marks(&mut self, row: &[u8]) {
        if row < &self.first_kept[..] {
            self.first_kept = row.to_vec();
        }
        let lowest = self.marked_since.as_deref();
        if lowest.is_none_or(|lowest| row < lowest) {
            self.marked_since = Some(row.to_vec());
        }
    }

    /// Where a read of the kept rows starts. What is marked from here on it may not see.
    fn begins_to_read(&mut self) -> Vec<u8> {
        self.marked_since = None;
        self.first_kept.clone()
    }

    /// A read found no row below `reached`.
    fn has_read(&mut self, reached: Vec<u8>) {
        let first = std::mem::take(&mut self.first_kept).max(reached);
        self.first_kept = match self.marked_since.take() {
            Some(marked) => marked.min(first),
            None => first,
        };
    }

    /// Of two holds that lapse together, the one the lower covers.
    fn sign(&mut self, from: u64, lapses_past: u64) -> Option<(u64, u64)> {
        let held = self.signed.entry(lapses_past).or_insert(from);
        let higher = from.max(*held);
        *held = from.min(*held);
        (higher > *held).then_some((higher, lapses_past))
    }

    fn lapse(&mut self, height: u64) -> Vec<(u64, u64)> {
        let live = self.signed.split_off(&height);
        std::mem::replace(&mut self.signed, live)
            .into_iter()
            .map(|(lapses_past, from)| (from, lapses_past))
            .collect()
    }

    fn lowest_live(&self, height: u64) -> Option<u64> {
        let live = |(from, lapses_past): &(u64, u64)| (*lapses_past >= height).then_some(*from);
        let held = self.floors.keys().find_map(live);
        let signed = self.signed.range(height..).map(|(_, from)| *from).min();
        match (held, signed) {
            (Some(held), Some(signed)) => Some(held.min(signed)),
            (held, signed) => held.or(signed),
        }
    }
}

impl Mark {
    fn key(&self) -> Vec<u8> {
        kept_key(self.released, &self.id)
    }
}

impl Weighed {
    /// What a mark adds to the bytes: nothing where it still waits to be weighed.
    fn holds(&self, mark: &Mark) -> u64 {
        match mark.key() < self.to {
            true => mark.weighs.unwrap_or(0),
            false => 0,
        }
    }
}

impl Claim<'_> {
    pub(super) fn len(&self) -> usize {
        self.marks.len()
    }

    /// The blobs the committed state names, and those it does not.
    pub(super) fn asked(&self) -> Result<(Vec<BlobId>, Vec<BlobId>)> {
        let ids: Vec<BlobId> = self.marks.iter().map(|mark| mark.id).collect();
        let named = (self.names)(&ids).map_err(Error::Unread)?;
        Ok(ids.into_iter().partition(|id| named.contains(id)))
    }

    /// These of its blobs, each in hand until the next is asked for, but for those taken back since.
    pub(super) fn going<'c>(&'c mut self, ids: &'c [BlobId]) -> impl Iterator<Item = &'c BlobId> {
        let mut ids = ids.iter();
        std::iter::from_fn(move || {
            loop {
                let id = ids.next();
                let in_hand = self.reaches(id);
                if in_hand || id.is_none() {
                    return id;
                }
            }
        })
    }

    /// Lets go of the blob in hand and takes this one, unless it was taken back.
    fn reaches(&mut self, id: Option<&BlobId>) -> bool {
        let mut index = self.retention.index();
        let reached = index.leaving.as_mut().and_then(|Leaving { ids, hand }| {
            *hand = None;
            let claimed = ids.get_mut(id?)?;
            claimed.reached = true;
            *hand = Some(claimed.mark.id);
            Some(claimed.mark)
        });
        drop(index);
        self.retention.left.notify_all();
        self.reached.extend(reached);
        reached.is_some()
    }

    /// Drops the marks of the blobs it came to.
    pub(super) fn unmark(mut self) -> Result<()> {
        self.retention.unmark(&self.reached)?;
        self.unmarked = true;
        Ok(())
    }
}

/// A claim that keeps its marks leaves bytes in the store it took out of the count, so every mark is
/// counted again.
impl Drop for Claim<'_> {
    fn drop(&mut self) {
        let mut index = self.retention.index();
        index.leaving = None;
        if !self.unmarked {
            index.weighed = Weighed::default();
        }
        drop(index);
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

/// The mark a kept row holds. An empty value is one the sweep has not weighed.
fn marked(key: &[u8], value: &[u8]) -> Option<Mark> {
    let released = key.get(1..1 + size_of::<u64>())?.try_into().ok()?;
    Some(Mark {
        released: u64::from_be_bytes(released),
        id: abi::decode(key.get(1 + size_of::<u64>()..)?).ok()?,
        weighs: value.try_into().ok().map(u64::from_be_bytes),
    })
}

fn number_of(row: &[u8]) -> Result<u64> {
    let number = row.try_into().map(u64::from_be_bytes).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "a height the retention rows hold is not eight bytes",
        )
    })?;
    Ok(number)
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
