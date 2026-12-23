use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use abi::ProgramId;
use borsh::{BorshDeserialize, BorshSerialize};

use fluent31::{Db, Options, Snapshot, WriteBatch};
use stored::Stored;

use crate::{Error, LOCAL, Pending, Result, Slot, Writes};

mod counting;

use counting::{Counting, Moved};

const SEPARATOR: u8 = 0;
const HEIGHT: &[u8] = b"\xffheight";
const PENDING: &[u8] = b"\xffpending";
const TOTALS_AT: &[u8] = b"\xfftotals";
const TOTALS: &[u8] = b"\xfftotals\0";
const TOTALS_END: &[u8] = b"\xfftotals\x01";
const RECORD: u64 = 1 << 30;
const PUT_COST: u64 = 32;
const DELETE_COST: u64 = 16;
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
    fn came(&mut self, key: &[u8], value: &[u8]) {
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

    fn after(self, moved: Moved) -> Totals {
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
            At::Latest => At::Pinned(Arc::new(self.db.snapshot())),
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
        self.raw(HEIGHT)?.map(|bytes| decode(&bytes)).transpose()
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

    fn counted(&self, program: &str) -> Result<Option<Totals>> {
        self.raw(&totals_key(program))?
            .map(|bytes| record(&bytes))
            .transpose()
    }

    fn moved(&self, program: &str, keys: &BTreeMap<Vec<u8>, Slot>) -> Result<Moved> {
        let mut moved = Moved::default();
        for (key, slot) in keys {
            if let Some(before) = self.get(program, key)? {
                moved.went.came(key, &before);
            }
            if let Some(value) = slot {
                moved.came.came(key, value);
            }
        }
        Ok(moved)
    }

    pub(crate) fn raw(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let value = match &self.at {
            At::Latest => self.db.get(key)?,
            At::Pinned(snapshot) => self.db.get_at(key, snapshot)?,
        };
        Ok(value)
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
            ..Options::default()
        };
        Ok(Storage {
            reads: Reads {
                db: Arc::new(Db::open(dir, options)?),
                at: At::Latest,
                counting: Arc::default(),
            },
        })
    }

    fn db(&self) -> &Db {
        &self.reads.db
    }

    pub fn commit(&self, height: u64, writes: &Writes) -> Result<()> {
        let mut now = self.reads.counting.now();
        let mut meanwhile = Moved::default();
        let mut batch = WriteBatch::new();
        stage(&mut batch, writes);
        for (program, keys) in &writes.programs {
            let standing = self.counted(program)?;
            let being_counted = now.counts(program);
            if standing.is_none() && !being_counted {
                continue;
            }
            let moved = self.moved(program, keys)?;
            if let Some(totals) = standing {
                batch.put(totals_key(program), stored::encode(&totals.after(moved)));
            }
            if being_counted {
                meanwhile = moved;
            }
        }
        batch.put(TOTALS_AT, abi::encode(&height));
        batch.put(HEIGHT, abi::encode(&height));
        batch.put(PENDING, stored::encode(&Pending::of(height, writes)));
        self.db().write(batch)?;
        now.follow(meanwhile);
        Ok(())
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
        let mut chunks = self.rewrite_rows(TOTALS_AT, TOTALS_END)?;
        if let Some(height) = height {
            chunks.put(TOTALS_AT.to_vec(), abi::encode(&height))?;
        }
        chunks.write()
    }

    pub(crate) fn recount(&self, program: &str) -> Result<()> {
        let mut now = self.reads.counting.now();
        let totals = self.read_whole(program)?;
        self.write_rows(
            vec![(totals_key(program), stored::encode(&totals))],
            Vec::new(),
        )?;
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

    pub(crate) fn write_rows(
        &self,
        puts: Vec<(Vec<u8>, Vec<u8>)>,
        deletes: Vec<Vec<u8>>,
    ) -> Result<()> {
        let mut batch = WriteBatch::new();
        for key in deletes {
            batch.delete(key);
        }
        for (key, value) in puts {
            batch.put(key, value);
        }
        Ok(self.db().write(batch)?)
    }

    pub(crate) fn rewrite_rows(&self, from: &[u8], to: &[u8]) -> Result<Chunks<'_>> {
        let snapshot = self.db().snapshot();
        let mut chunks = Chunks::new(self.db());
        for entry in self.db().iter_at(Some(from), Some(to), false, &snapshot)? {
            let (key, _) = entry?;
            chunks.delete(key)?;
        }
        Ok(chunks)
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
        Ok(self.db().write(batch)?)
    }

    pub fn clear(&self, program: &str) -> Result<()> {
        let mut now = self.reads.counting.now();
        now.give_up(program);
        let mut chunks = self.rewrite_rows(&namespaced(program, b""), &namespace_end(program))?;
        chunks.delete(totals_key(program))?;
        chunks.write()
    }

    pub fn install(&self, height: u64, writes: &Writes) -> Result<()> {
        let mut now = self.reads.counting.now();
        now.give_up_any();
        self.unmark()?;
        let snapshot = self.db().snapshot();
        let mut chunks = Chunks::new(self.db());
        for entry in self.db().iter_at(None, None, false, &snapshot)? {
            let (key, _) = entry?;
            chunks.delete(key)?;
        }
        chunks.stage(writes)?;
        for (program, keys) in &writes.programs {
            chunks.total(program, whole(keys))?;
        }
        chunks.write()?;
        self.mark(height)
    }

    pub fn unmark(&self) -> Result<()> {
        let mut batch = WriteBatch::new();
        batch.delete(TOTALS_AT);
        batch.delete(HEIGHT);
        batch.delete(PENDING);
        Ok(self.db().write(batch)?)
    }

    fn mark(&self, height: u64) -> Result<()> {
        let mut batch = WriteBatch::new();
        batch.put(TOTALS_AT, abi::encode(&height));
        batch.put(HEIGHT, abi::encode(&height));
        Ok(self.db().write(batch)?)
    }

    pub fn clear_local(&self) -> Result<()> {
        self.rewrite_rows(&namespaced(LOCAL, b""), &namespace_end(LOCAL))?
            .write()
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
        Ok(self.db().write(batch)?)
    }

    pub fn advance(
        &self,
        height: u64,
        writes: &Writes,
        replaced: &BTreeSet<ProgramId>,
    ) -> Result<()> {
        let mut now = self.reads.counting.now();
        now.give_up_any();
        self.unmark()?;
        let pinned = self.reads.pinned();
        let mut chunks = Chunks::new(self.db());
        for program in replaced {
            for entry in pinned.iter(program, b"", None, false)? {
                let (key, _) = entry?;
                chunks.delete(namespaced(program, &key))?;
            }
            chunks.delete(totals_key(program))?;
        }
        chunks.stage(writes)?;
        for (program, keys) in &writes.programs {
            if replaced.contains(program) {
                chunks.total(program, whole(keys))?;
            } else if let Some(totals) = pinned.counted(program)? {
                let moved = pinned.moved(program, keys)?;
                chunks.total(program, totals.after(moved))?;
            }
        }
        chunks.write()?;
        self.mark(height)
    }
}

pub(crate) struct Chunks<'a> {
    db: &'a Db,
    batch: WriteBatch,
    estimate: u64,
}

impl<'a> Chunks<'a> {
    fn new(db: &'a Db) -> Chunks<'a> {
        Chunks {
            db,
            batch: WriteBatch::new(),
            estimate: 0,
        }
    }

    pub(crate) fn put(&mut self, key: Vec<u8>, value: Vec<u8>) -> Result<()> {
        let cost = (key.len() + value.len()) as u64 + PUT_COST;
        self.room(cost)?;
        self.batch.put(key, value);
        self.estimate += cost;
        Ok(())
    }

    fn delete(&mut self, key: Vec<u8>) -> Result<()> {
        let cost = key.len() as u64 + DELETE_COST;
        self.room(cost)?;
        self.batch.delete(key);
        self.estimate += cost;
        Ok(())
    }

    fn room(&mut self, cost: u64) -> Result<()> {
        let full = self.estimate + cost >= RECORD;
        if full {
            self.write()?;
        }
        Ok(())
    }

    pub(crate) fn write(&mut self) -> Result<()> {
        if self.batch.is_empty() {
            return Ok(());
        }
        let batch = std::mem::replace(&mut self.batch, WriteBatch::new());
        self.estimate = 0;
        Ok(self.db.write(batch)?)
    }

    fn slot(&mut self, key: Vec<u8>, slot: &Slot) -> Result<()> {
        match slot {
            Some(value) => self.put(key, value.clone()),
            None => self.delete(key),
        }
    }

    fn total(&mut self, program: &str, totals: Totals) -> Result<()> {
        self.put(totals_key(program), stored::encode(&totals))
    }

    fn stage(&mut self, writes: &Writes) -> Result<()> {
        for (program, keys) in &writes.programs {
            for (key, slot) in keys {
                self.slot(namespaced(program, key), slot)?;
            }
        }
        for (key, slot) in &writes.local {
            self.slot(namespaced(LOCAL, key), slot)?;
        }
        Ok(())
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

fn whole(keys: &BTreeMap<Vec<u8>, Slot>) -> Totals {
    let mut totals = Totals::default();
    for (key, slot) in keys {
        if let Some(value) = slot {
            totals.came(key, value);
        }
    }
    totals
}

fn record<T: Stored>(bytes: &[u8]) -> Result<T> {
    stored::decode(bytes).map_err(|unread| Error::Corrupt(unread.to_string()))
}

fn totals_key(program: &str) -> Vec<u8> {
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
