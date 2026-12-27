use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::Arc;

use abi::ProgramId;
use imbl::{OrdMap, Vector};

use crate::{LOCAL, Writes};

pub type Slot = Option<Vec<u8>>;
pub type Slotted<'a> = (&'a [u8], Option<&'a [u8]>);

type Bytes = Arc<[u8]>;
type Kept = Option<Bytes>;

#[derive(Clone, Default)]
pub struct Overlay {
    programs: OrdMap<ProgramId, OrdMap<Bytes, Kept>>,
    undo: Vector<Undo>,
    writes_and_undos: u64,
    moved: OrdMap<ProgramId, Moved>,
}

/// Which write or undo was the last of a program's rows, and which the last of each row.
#[derive(Clone, Default)]
struct Moved {
    last: u64,
    rows: OrdMap<Bytes, u64>,
}

#[derive(Clone)]
struct Undo {
    program: ProgramId,
    key: Bytes,
    before: Option<Kept>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checkpoint(usize);

pub struct Entry<'a> {
    pub program: &'a str,
    pub key: &'a [u8],
    pub slot: Option<&'a [u8]>,
}

impl Overlay {
    pub fn is_empty(&self) -> bool {
        self.programs.values().all(OrdMap::is_empty)
    }

    pub fn get(&self, program: &str, key: &[u8]) -> Option<Option<&[u8]>> {
        self.programs
            .get(program)
            .and_then(|writes| writes.get(key))
            .map(|slot| slot.as_deref())
    }

    pub fn set(&mut self, program: &str, key: Vec<u8>, value: Vec<u8>) {
        self.write(program, key.into(), Some(value.into()));
    }

    pub fn delete(&mut self, program: &str, key: Vec<u8>) {
        self.write(program, key.into(), None);
    }

    pub fn put(&mut self, program: &str, key: &[u8], slot: Option<&[u8]>) {
        self.write(program, key.into(), slot.map(Bytes::from));
    }

    fn write(&mut self, program: &str, key: Bytes, slot: Kept) {
        let unseen = !self.programs.contains_key(program);
        if unseen {
            self.programs.insert(program.to_owned(), OrdMap::new());
        }
        let Some(writes) = self.programs.get_mut(program) else {
            return;
        };
        let before = writes.insert(key.clone(), slot);
        self.undo.push_back(Undo {
            program: program.to_owned(),
            key: key.clone(),
            before,
        });
        self.note_write_or_undo(program, key);
    }

    fn note_write_or_undo(&mut self, program: &str, key: Bytes) {
        self.writes_and_undos += 1;
        let moved = self.moved.entry(program.to_owned()).or_default();
        moved.last = self.writes_and_undos;
        moved.rows.insert(key, self.writes_and_undos);
    }

    pub fn writes_and_undos(&self) -> u64 {
        self.writes_and_undos
    }

    pub fn written_or_undone_since(&self, program: &str, writes_and_undos: u64) -> bool {
        self.moved
            .get(program)
            .is_some_and(|moved| moved.last > writes_and_undos)
    }

    pub fn row_written_or_undone_since(
        &self,
        program: &str,
        key: &[u8],
        writes_and_undos: u64,
    ) -> bool {
        self.moved
            .get(program)
            .and_then(|moved| moved.rows.get(key))
            .is_some_and(|at| *at > writes_and_undos)
    }

    pub fn range_written_or_undone_since(
        &self,
        program: &str,
        range: (Bound<&[u8]>, Bound<&[u8]>),
        writes_and_undos: u64,
    ) -> bool {
        self.moved.get(program).is_some_and(|moved| {
            let mut rows = moved.rows.range::<_, [u8]>(range);
            rows.any(|(_, at)| *at > writes_and_undos)
        })
    }

    pub fn checkpoint(&self) -> Checkpoint {
        Checkpoint(self.undo.len())
    }

    pub fn restore(&mut self, checkpoint: Checkpoint) {
        while self.undo.len() > checkpoint.0 {
            let Some(undo) = self.undo.pop_back() else {
                return;
            };
            let Some(writes) = self.programs.get_mut(&undo.program) else {
                continue;
            };
            match undo.before {
                Some(slot) => writes.insert(undo.key.clone(), slot),
                None => writes.remove(&undo.key),
            };
            self.note_write_or_undo(&undo.program, undo.key);
        }
    }

    pub fn written_after(&self, checkpoint: Checkpoint) -> Vec<Entry<'_>> {
        let mut keys: BTreeMap<(&str, &[u8]), ()> = BTreeMap::new();
        for undo in self.undo.iter().skip(checkpoint.0) {
            keys.insert((undo.program.as_str(), &undo.key[..]), ());
        }
        keys.into_keys()
            .filter_map(|(program, key)| {
                let slot = self.get(program, key)?;
                Some(Entry { program, key, slot })
            })
            .collect()
    }

    pub fn entries(&self) -> impl Iterator<Item = Entry<'_>> {
        self.programs.iter().flat_map(|(program, writes)| {
            writes.iter().map(move |(key, slot)| Entry {
                program,
                key,
                slot: slot.as_deref(),
            })
        })
    }

    pub fn range<'a>(
        &'a self,
        program: &str,
        lo: &[u8],
        hi: Option<&[u8]>,
        reverse: bool,
    ) -> Box<dyn Iterator<Item = Slotted<'a>> + 'a> {
        let Some(writes) = self.programs.get(program) else {
            return Box::new(std::iter::empty());
        };
        let hi: Bound<&[u8]> = match hi {
            Some(hi) => Bound::Excluded(hi),
            None => Bound::Unbounded,
        };
        let bounds: (Bound<&[u8]>, Bound<&[u8]>) = (Bound::Included(lo), hi);
        let entries = writes
            .range::<_, [u8]>(bounds)
            .map(|(key, slot)| (&key[..], slot.as_deref()));
        if reverse {
            return Box::new(entries.rev());
        }
        Box::new(entries)
    }

    pub fn into_writes(self) -> Writes {
        let mut programs: BTreeMap<ProgramId, BTreeMap<Vec<u8>, Slot>> = self
            .programs
            .into_iter()
            .filter(|(_, writes)| !writes.is_empty())
            .map(|(program, writes)| (program, slots_of(writes)))
            .collect();
        let local = programs.remove(LOCAL).unwrap_or_default();
        Writes { programs, local }
    }
}

fn slots_of(writes: OrdMap<Bytes, Kept>) -> BTreeMap<Vec<u8>, Slot> {
    writes
        .into_iter()
        .map(|(key, slot)| (key.to_vec(), slot.map(|value| value.to_vec())))
        .collect()
}
