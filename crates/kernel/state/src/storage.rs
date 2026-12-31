use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use abi::{ProgramId, Refusal};
use borsh::{BorshDeserialize, BorshSerialize};

use fluent31::{Compression, Db, Options, Snapshot, SyncMode, WriteBatch};
use stored::Stored;

use crate::{Error, LOCAL, Pending, Result, Slot, Tuning, Writes};

mod counting;

use counting::Counting;
pub(crate) use counting::{Followed, Moved};

const SEPARATOR: u8 = 0;
const HEIGHT: &[u8] = b"\xffheight";
const PENDING: &[u8] = b"\xffpending";
const WRITER: &[u8] = b"\xffwriter";
const STRETCHES: &[u8] = b"\xffstretches";
const TOTALS_AT: &[u8] = b"\xfftotals";
const TOTALS: &[u8] = b"\xfftotals\0";
const TOTALS_END: &[u8] = b"\xfftotals\x01";
pub const RESERVED_PREFIX: char = '$';

/// How many keys a program holds and their bytes, moved by the write that moves its rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Totals {
    pub keys: u64,
    pub key_bytes: u64,
    pub value_bytes: u64,
}

impl Stored for Totals {
    const RECORD: &'static str = "a namespace's totals";
}

impl Totals {
    pub(crate) fn came(&mut self, key: &[u8], value: &[u8]) {
        self.keys += 1;
        self.key_bytes += key.len() as u64;
        self.value_bytes += value.len() as u64;
    }

    fn and(self, more: Totals) -> Totals {
        Totals {
            keys: self.keys + more.keys,
            key_bytes: self.key_bytes + more.key_bytes,
            value_bytes: self.value_bytes + more.value_bytes,
        }
    }

    pub(crate) fn after(self, moved: Moved) -> Totals {
        let Totals {
            keys,
            key_bytes,
            value_bytes,
        } = self.and(moved.came);
        Totals {
            keys: keys - moved.went.keys,
            key_bytes: key_bytes - moved.went.key_bytes,
            value_bytes: value_bytes - moved.went.value_bytes,
        }
    }
}

/// Which cores open a store. The layout its height is written in says it: a core reads the height
/// first of all, so one from before that layout refuses the store and leaves it as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum OpenTo {
    Every,
    ReadersOfPacks,
    ReadersOfStretches,
}

/// The height of a store that holds packs.
#[derive(BorshSerialize, BorshDeserialize)]
struct OverPacks(u64);

impl Stored for OverPacks {
    const RECORD: &'static str = "the height of a store";
    const LAYOUT: u32 = 2;
}

/// The height of a store whose finalized blocks go into stretches, and of any store as this core
/// reads it.
#[derive(BorshSerialize, BorshDeserialize)]
struct OverStretches(u64);

impl Stored for OverStretches {
    const RECORD: &'static str = OverPacks::RECORD;
    const LAYOUT: u32 = 3;

    fn older(layout: u32, body: &[u8]) -> Option<std::result::Result<Self, Refusal>> {
        (layout < Self::LAYOUT).then(|| abi::decode(body).map(OverStretches))
    }
}

/// The core that did its work on a store last and whether the one before it reads packs too, kept
/// with each block by the cores that read them. A core from before packs moves the height alone,
/// and the row then counts for nothing.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
struct Writer {
    height: u64,
    core: String,
    after_a_reader: bool,
}

impl Stored for Writer {
    const RECORD: &'static str = "the core that worked on a store last";
}

/// The core that worked on a store last, if it reads finalized blocks in stretches, and the height at
/// which the first of such cores that worked here one after another had caught up with its network. A
/// core from before stretches names itself the writer and leaves this row as it was, and the row then
/// counts for nothing.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
struct StretchReader {
    core: String,
    since: u64,
}

impl Stored for StretchReader {
    const RECORD: &'static str =
        "the core that reads blocks in stretches and worked on a store last";
}

/// Of the rows a block wrote or deleted, by program, those that were there before it.
pub type Stood = BTreeMap<ProgramId, BTreeSet<Vec<u8>>>;

/// Of the rows a block wrote or deleted, by program, those it left other than they were. Each program
/// it wrote to is named, though with none.
pub type Changed = BTreeMap<ProgramId, BTreeSet<Vec<u8>>>;

/// What a block wrote.
#[derive(Debug)]
pub struct Landed {
    pub writes: Writes,
    pub stood: Stood,
    pub changed: Changed,
}

/// What a block's keys do to one namespace.
#[derive(Default)]
struct Rewritten {
    moved: Moved,
    stood: BTreeSet<Vec<u8>>,
    changed: BTreeSet<Vec<u8>>,
}

#[derive(Clone)]
pub struct Storage {
    reads: Reads,
}

#[derive(Clone)]
pub struct Reads {
    db: Arc<Db>,
    at: At,
    counting: Arc<Counting>,
}

#[derive(Clone)]
enum At {
    Latest,
    Pinned(Arc<Snapshot>),
}

impl Reads {
    pub fn pinned(&self) -> Reads {
        let at = match &self.at {
            At::Latest => At::Pinned(Arc::new(self.db.snapshot_alone())),
            At::Pinned(snapshot) => At::Pinned(snapshot.clone()),
        };
        Reads {
            db: self.db.clone(),
            at,
            counting: self.counting.clone(),
        }
    }

    fn newest(&self) -> Reads {
        Reads {
            db: self.db.clone(),
            at: At::Latest,
            counting: self.counting.clone(),
        }
    }

    pub fn height(&self) -> Result<Option<u64>> {
        let height = self
            .raw(HEIGHT)?
            .map(|bytes| record::<OverStretches>(&bytes));
        Ok(height.transpose()?.map(|OverStretches(height)| height))
    }

    pub fn open_to(&self) -> Result<OpenTo> {
        let Some(row) = self.raw(HEIGHT)? else {
            return Ok(OpenTo::Every);
        };
        let by_every = abi::decode::<u64>(&row).is_ok();
        let by_readers_of_packs = stored::decode::<OverPacks>(&row).is_ok();
        Ok(match (by_every, by_readers_of_packs) {
            (true, _) => OpenTo::Every,
            (false, true) => OpenTo::ReadersOfPacks,
            (false, false) => OpenTo::ReadersOfStretches,
        })
    }

    fn writer(&self) -> Result<Option<Writer>> {
        let writer = self.raw(WRITER)?.map(|bytes| record::<Writer>(&bytes));
        let height = self.height()?;
        Ok(writer
            .transpose()?
            .filter(|writer| height == Some(writer.height)))
    }

    pub(crate) fn is_run_by(&self, core: &str) -> Result<bool> {
        Ok(self.writer()?.is_some_and(|writer| writer.core == core))
    }

    pub(crate) fn may_pack(&self) -> Result<bool> {
        let after_a_reader = self.writer()?.is_some_and(|writer| writer.after_a_reader);
        Ok(after_a_reader || self.open_to()? >= OpenTo::ReadersOfPacks)
    }

    /// The height since which only cores that read finalized blocks in stretches worked on this store
    /// beside its network. A state taken anew moves the height without the writer, so this goes by the writer's name alone.
    pub(crate) fn stretches_read_since(&self) -> Result<Option<u64>> {
        let writer = self.raw(WRITER)?.map(|row| record::<Writer>(&row));
        let reader = self
            .raw(STRETCHES)?
            .map(|row| record::<StretchReader>(&row));
        let (writer, reader) = (writer.transpose()?, reader.transpose()?);
        let is_last = |core: &str| writer.is_some_and(|writer| writer.core == core);
        Ok(reader
            .filter(|reader| is_last(&reader.core))
            .map(|reader| reader.since))
    }

    pub fn pending(&self) -> Result<Option<Pending>> {
        let Some(bytes) = self.raw(PENDING)? else {
            return Ok(None);
        };
        let pending: Pending = record(&bytes)?;
        let height = self.height()?;
        if height != Some(pending.height) {
            return Err(Error::Corrupt(format!(
                "the pending row names block {} and storage is at {height:?}",
                pending.height
            )));
        }
        Ok(Some(pending))
    }

    pub fn written(
        &self,
        program: &str,
        keys: &BTreeSet<Vec<u8>>,
    ) -> Result<BTreeMap<Vec<u8>, Slot>> {
        keys.iter()
            .map(|key| Ok((key.clone(), self.get(program, key)?)))
            .collect()
    }

    pub fn pending_deleted(&self, program: &str) -> Result<Vec<Vec<u8>>> {
        let Some(pending) = self.pending()? else {
            return Ok(Vec::new());
        };
        let Some(keys) = pending.programs.get(program) else {
            return Ok(Vec::new());
        };
        Ok(self
            .written(program, keys)?
            .into_iter()
            .filter(|(_, slot)| slot.is_none())
            .map(|(key, _)| key)
            .collect())
    }

    pub fn get(&self, program: &str, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.raw(&namespaced(program, key))
    }

    pub(crate) fn counted(&self, program: &str) -> Result<Option<Totals>> {
        self.raw(&totals_key(program))?
            .map(|bytes| record(&bytes))
            .transpose()
    }

    /// What `keys` do to a namespace's rows, which takes out of them each deletion of a row the
    /// store does not hold.
    fn rewritten(&self, program: &str, keys: &mut BTreeMap<Vec<u8>, Slot>) -> Result<Rewritten> {
        let mut rewritten = Rewritten::default();
        let names: Vec<Vec<u8>> = keys.keys().map(|key| namespaced(program, key)).collect();
        let mut held = self.raw_many(&names)?.into_iter();
        keys.retain(|key, slot| {
            let before = held.next().flatten();
            if let Some(before) = &before {
                rewritten.moved.went.came(key, before);
                rewritten.stood.insert(key.clone());
            }
            if let Some(value) = slot {
                rewritten.moved.came.came(key, value);
            }
            if before != *slot {
                rewritten.changed.insert(key.clone());
            }
            before.is_some() || slot.is_some()
        });
        Ok(rewritten)
    }

    pub(crate) fn raw(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let value = match &self.at {
            At::Latest => self.db.get(key)?,
            At::Pinned(snapshot) => self.db.get_at(key, snapshot)?,
        };
        Ok(value)
    }

    pub(crate) fn raw_many(&self, keys: &[Vec<u8>]) -> Result<Vec<Option<Vec<u8>>>> {
        let keys: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
        let values = match &self.at {
            At::Latest => self.db.get_many(&keys)?,
            At::Pinned(snapshot) => self.db.get_many_at(&keys, snapshot)?,
        };
        Ok(values)
    }

    pub fn iter(
        &self,
        program: &str,
        lo: &[u8],
        hi: Option<&[u8]>,
        reverse: bool,
    ) -> Result<impl Iterator<Item = Result<(Vec<u8>, Vec<u8>)>> + use<>> {
        let lo = namespaced(program, lo);
        let hi = match hi {
            Some(hi) => namespaced(program, hi),
            None => namespace_end(program),
        };
        let strip = program.len() + 1;
        let entries = match &self.at {
            At::Latest => self.db.iter(Some(&lo), Some(&hi), reverse)?,
            At::Pinned(snapshot) => self.db.iter_at(Some(&lo), Some(&hi), reverse, snapshot)?,
        };
        Ok(entries.map(move |entry| {
            let (key, value) = entry?;
            Ok((key[strip..].to_vec(), value))
        }))
    }
}

impl Storage {
    pub fn open(dir: &Path) -> Result<Storage> {
        let options = Options {
            wasm_enabled: false,
            max_key_size: usize::MAX,
            max_value_size: usize::MAX,
            max_txn_write_bytes: usize::MAX,
            compression: Compression::Lz4,
            sync: SyncMode::Never,
            ..Options::default()
        };
        Ok(Storage {
            reads: Reads {
                db: Arc::new(disk::open_database(dir, options)?),
                at: At::Latest,
                counting: Arc::default(),
            },
        })
    }

    fn db(&self) -> &Db {
        &self.reads.db
    }

    fn write_durably(&self, batch: WriteBatch) -> Result<()> {
        self.db().write(batch)?;
        self.settle()
    }

    pub(crate) fn settle(&self) -> Result<()> {
        Ok(self.db().sync_wal()?)
    }

    /// Writes a block's rows and answers what it wrote: `writes` without the rows that came and went
    /// inside the block. A program left with no row stays named, since every block that names a
    /// program moves its root.
    pub fn commit(&self, height: u64, mut writes: Writes) -> Result<Landed> {
        let (mut stood, mut changed) = (Stood::new(), Changed::new());
        let mut now = self.reads.counting.now();
        let mut meanwhile = Moved::default();
        let mut batch = WriteBatch::new();
        for (program, keys) in &mut writes.programs {
            let rewritten = self.rewritten(program, keys)?;
            let moved = rewritten.moved;
            stood.insert(program.clone(), rewritten.stood);
            changed.insert(program.clone(), rewritten.changed);
            if let Some(standing) = self.counted(program)? {
                let totals = standing.after(moved);
                batch.put(totals_key(program), stored::encode(&totals));
            }
            if now.counts(program) {
                meanwhile = moved;
            }
        }
        stage(&mut batch, &writes);
        if let Some(writer) = self.writer()? {
            batch.put(WRITER, stored::encode(&Writer { height, ..writer }));
        }
        batch.put(TOTALS_AT, abi::encode(&height));
        batch.put(HEIGHT, height_row(height, self.open_to()?));
        batch.put(PENDING, stored::encode(&Pending::of(height, &writes)));
        self.write_durably(batch)?;
        now.follow(meanwhile);
        Ok(Landed {
            writes,
            stood,
            changed,
        })
    }

    pub fn flush(&self) -> Result<()> {
        Ok(self.db().flush()?)
    }

    pub(crate) fn forget_stale_totals(&self) -> Result<()> {
        let height = self.height()?;
        let at = self
            .raw(TOTALS_AT)?
            .map(|bytes| decode(&bytes))
            .transpose()?;
        let stand = height.is_some() && height == at;
        if stand {
            return Ok(());
        }
        self.delete_rows(TOTALS_AT, TOTALS_END)?;
        let stamp = height.map(|height| (TOTALS_AT.to_vec(), abi::encode(&height)));
        self.write_rows(Change::puts(stamp.into_iter().collect()))
    }

    pub(crate) fn recount(&self, program: &str) -> Result<()> {
        let mut now = self.reads.counting.now();
        let totals = self.read_whole(program)?;
        let row = (totals_key(program), stored::encode(&totals));
        self.write_rows(Change::puts(vec![row]))?;
        now.give_up(program);
        Ok(())
    }

    pub(crate) fn rows(
        &self,
        from: &[u8],
        to: &[u8],
    ) -> Result<impl Iterator<Item = Result<(Vec<u8>, Vec<u8>)>> + use<>> {
        Ok(self
            .db()
            .iter(Some(from), Some(to), false)?
            .map(|row| Ok(row?)))
    }

    pub(crate) fn write_rows(&self, change: Change) -> Result<()> {
        self.write_durably(change.batch())
    }

    pub(crate) fn write_rebuildable(&self, change: Change) -> Result<()> {
        Ok(self.db().write(change.batch())?)
    }

    pub(crate) fn delete_rows(&self, from: &[u8], to: &[u8]) -> Result<()> {
        self.delete(Some(from), Some(to))
    }

    /// Deletes every row between two keys, however many, a step of them at a time.
    fn delete(&self, from: Option<&[u8]>, to: Option<&[u8]>) -> Result<()> {
        let step = Tuning::default().replay_buffer.get();
        let snapshot = self.db().snapshot_alone();
        let mut batch = WriteBatch::new();
        for entry in self.db().iter_at(from, to, false, &snapshot)? {
            let (key, _) = entry?;
            batch.delete(key);
            if batch.byte_size() >= step {
                let full = std::mem::replace(&mut batch, WriteBatch::new());
                self.db().write(full)?;
            }
        }
        self.write_durably(batch)
    }

    pub fn fork_to(&self, dest: &Path, name: &str) -> Result<()> {
        let forked = self.db().fork(name)?;
        let restored = fluent31::restore_to(&forked.path, dest, Some(name));
        let deleted = self.db().delete_fork(name);
        restored?;
        Ok(deleted?)
    }

    pub fn clear_pending(&self) -> Result<()> {
        let mut batch = WriteBatch::new();
        batch.delete(PENDING);
        self.write_durably(batch)
    }

    pub fn clear(&self, program: &str) -> Result<()> {
        let mut now = self.reads.counting.now();
        now.give_up(program);
        self.remove(program)
    }

    pub(crate) fn remove(&self, program: &str) -> Result<()> {
        self.write_rows(Change::deletes(vec![totals_key(program)]))?;
        self.delete_rows(&namespaced(program, b""), &namespace_end(program))
    }

    pub(crate) fn empty(&self) -> Result<()> {
        let mut now = self.reads.counting.now();
        now.give_up_any();
        self.delete(None, None)
    }

    pub fn unmark(&self) -> Result<()> {
        let mut batch = WriteBatch::new();
        batch.delete(TOTALS_AT);
        batch.delete(HEIGHT);
        batch.delete(PENDING);
        self.write_durably(batch)
    }

    pub(crate) fn mark(&self, height: u64, open_to: OpenTo) -> Result<()> {
        let mut batch = WriteBatch::new();
        batch.put(TOTALS_AT, abi::encode(&height));
        batch.put(HEIGHT, height_row(height, open_to));
        self.write_durably(batch)
    }

    pub(crate) fn runs_as(&self, core: &str) -> Result<()> {
        let Some(height) = self.height()? else {
            return Ok(());
        };
        let before = self.writer()?;
        let after_a_reader =
            before.is_some_and(|before| before.core != core || before.after_a_reader);
        let writer = Writer {
            height,
            core: core.to_owned(),
            after_a_reader,
        };
        let mut batch = WriteBatch::new();
        batch.put(WRITER, stored::encode(&writer));
        match self.stretches_read_since()? {
            Some(since) => {
                let core = core.to_owned();
                batch.put(STRETCHES, stored::encode(&StretchReader { core, since }));
            }
            None => batch.delete(STRETCHES),
        }
        self.write_durably(batch)
    }

    /// Counts from this height on that `core`, which has caught up with its network here, reads
    /// finalized blocks in stretches, unless that counts already or it is not the one that names itself.
    pub(crate) fn reads_stretches(&self, core: &str) -> Result<()> {
        let is_owed = self.is_run_by(core)? && self.stretches_read_since()?.is_none();
        let Some(since) = self.height()?.filter(|_| is_owed) else {
            return Ok(());
        };
        let core = core.to_owned();
        let row = stored::encode(&StretchReader { core, since });
        self.write_rows(Change::puts(vec![(STRETCHES.to_vec(), row)]))
    }

    pub fn clear_local(&self) -> Result<()> {
        self.delete_rows(&namespaced(LOCAL, b""), &namespace_end(LOCAL))
    }

    pub fn write_local(&self, slots: impl IntoIterator<Item = (Vec<u8>, Slot)>) -> Result<()> {
        let mut batch = WriteBatch::new();
        for (key, slot) in slots {
            match slot {
                Some(value) => batch.put(namespaced(LOCAL, &key), value),
                None => batch.delete(namespaced(LOCAL, &key)),
            }
        }
        if batch.is_empty() {
            return Ok(());
        }
        self.write_durably(batch)
    }
}

/// Rows to write and rows to delete in one batch. A row it does both to is written.
#[derive(Default)]
pub(crate) struct Change {
    pub(crate) puts: Vec<(Vec<u8>, Vec<u8>)>,
    pub(crate) deletes: Vec<Vec<u8>>,
}

impl Change {
    pub(crate) fn puts(puts: Vec<(Vec<u8>, Vec<u8>)>) -> Change {
        Change {
            puts,
            deletes: Vec::new(),
        }
    }

    pub(crate) fn deletes(deletes: Vec<Vec<u8>>) -> Change {
        Change {
            puts: Vec::new(),
            deletes,
        }
    }

    fn batch(self) -> WriteBatch {
        let mut batch = WriteBatch::new();
        for key in self.deletes {
            batch.delete(key);
        }
        for (key, value) in self.puts {
            batch.put(key, value);
        }
        batch
    }
}

impl std::ops::Deref for Storage {
    type Target = Reads;

    fn deref(&self) -> &Reads {
        &self.reads
    }
}

fn stage(batch: &mut WriteBatch, writes: &Writes) {
    for (program, keys) in &writes.programs {
        for (key, slot) in keys {
            match slot {
                Some(value) => batch.put(namespaced(program, key), value.clone()),
                None => batch.delete(namespaced(program, key)),
            }
        }
    }
    for (key, slot) in &writes.local {
        match slot {
            Some(value) => batch.put(namespaced(LOCAL, key), value.clone()),
            None => batch.delete(namespaced(LOCAL, key)),
        }
    }
}

fn height_row(height: u64, open_to: OpenTo) -> Vec<u8> {
    match open_to {
        OpenTo::Every => abi::encode(&height),
        OpenTo::ReadersOfPacks => stored::encode(&OverPacks(height)),
        OpenTo::ReadersOfStretches => stored::encode(&OverStretches(height)),
    }
}

fn record<T: Stored>(bytes: &[u8]) -> Result<T> {
    stored::decode(bytes).map_err(|unread| Error::Corrupt(unread.to_string()))
}

pub(crate) fn totals_key(program: &str) -> Vec<u8> {
    [TOTALS, program.as_bytes()].concat()
}

pub fn namespaced(program: &str, key: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(program.len() + 1 + key.len());
    bytes.extend_from_slice(program.as_bytes());
    bytes.push(SEPARATOR);
    bytes.extend_from_slice(key);
    bytes
}

fn namespace_end(program: &str) -> Vec<u8> {
    let mut bytes = program.as_bytes().to_vec();
    bytes.push(SEPARATOR + 1);
    bytes
}

pub fn reserved(program: &str) -> bool {
    program.starts_with(RESERVED_PREFIX)
}

pub fn valid_program_id(program: &str) -> bool {
    let non_empty = !program.is_empty();
    let no_separator = !program.as_bytes().contains(&SEPARATOR);
    let shaped = abi::program_id_shaped(program);
    non_empty && no_separator && shaped && !reserved(program)
}

fn decode<T: borsh::BorshDeserialize>(bytes: &[u8]) -> Result<T> {
    abi::decode(bytes).map_err(|refusal| Error::Corrupt(refusal.sentence))
}

#[cfg(test)]
mod tests;
