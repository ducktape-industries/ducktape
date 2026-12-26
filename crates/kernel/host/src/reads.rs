// What a standing query read, recorded by the host as it runs: each key it got, the range each scan
// covered and each program it read whole, so a block's writes tell whether its answer moved. What it
// read as of the last block or whole (a root, a query not run) moves even where a row lands as told.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::sync::{Mutex, PoisonError};

use abi::{Entry, ProgramId, Scan};
use state::Writes;

use crate::query::Rows;

pub type Written = BTreeMap<ProgramId, BTreeSet<Vec<u8>>>;

pub fn written(writes: &Writes) -> Written {
    writes
        .programs
        .iter()
        .map(|(program, keys)| (program.clone(), keys.keys().cloned().collect()))
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadSet {
    keys: Keys,
    committed: Keys,
    wholes: BTreeSet<ProgramId>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keys {
    points: BTreeMap<ProgramId, BTreeSet<Vec<u8>>>,
    spans: BTreeMap<ProgramId, Vec<Span>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Span {
    lo: Vec<u8>,
    hi: Option<Vec<u8>>,
}

impl ReadSet {
    pub fn point(&mut self, program: &str, key: &[u8]) {
        self.keys.point(program, key);
    }

    pub fn scanned(&mut self, program: &str, scan: &Scan, entries: &[Entry]) {
        self.keys.scanned(program, scan, entries);
    }

    pub fn whole(&mut self, program: &str) {
        self.wholes.insert(program.to_owned());
    }

    pub fn of(&mut self, rows: Rows) -> &mut Keys {
        match rows {
            Rows::Newest => &mut self.keys,
            Rows::Committed => &mut self.committed,
        }
    }

    pub fn union(&mut self, other: ReadSet) {
        self.keys.union(other.keys);
        self.committed.union(other.committed);
        self.wholes.extend(other.wholes);
    }

    pub fn as_of_the_last_block_too(mut self) -> ReadSet {
        self.committed.union(self.keys.clone());
        self
    }

    pub fn programs(&self) -> impl Iterator<Item = &str> {
        self.keys
            .programs()
            .chain(self.committed.programs())
            .chain(&self.wholes)
            .map(String::as_str)
    }

    pub fn touched(&self, written: &Written) -> bool {
        written.iter().any(|(program, keys)| {
            let whole = self.wholes.contains(program);
            whole || self.keys.touched(program, keys) || self.committed.touched(program, keys)
        })
    }

    pub fn moved_by_landing(&self, landed_as_predicted: &Written) -> bool {
        landed_as_predicted.iter().any(|(program, keys)| {
            self.wholes.contains(program) || self.committed.touched(program, keys)
        })
    }
}

impl Keys {
    pub fn point(&mut self, program: &str, key: &[u8]) {
        self.points
            .entry(program.to_owned())
            .or_default()
            .insert(key.to_vec());
    }

    pub fn scanned(&mut self, program: &str, scan: &Scan, entries: &[Entry]) {
        let full = scan
            .limit
            .is_some_and(|limit| entries.len() as u64 >= limit);
        let last = entries.last().filter(|_| full);
        let span = match (last, scan.reverse) {
            (None, _) => Span {
                lo: scan.lo.clone(),
                hi: scan.hi.clone(),
            },
            (Some(last), false) => Span {
                lo: scan.lo.clone(),
                hi: Some([last.key.as_slice(), &[0]].concat()),
            },
            (Some(last), true) => Span {
                lo: last.key.clone(),
                hi: scan.hi.clone(),
            },
        };
        self.spans.entry(program.to_owned()).or_default().push(span);
    }

    fn programs(&self) -> impl Iterator<Item = &ProgramId> {
        self.points.keys().chain(self.spans.keys())
    }

    fn union(&mut self, other: Keys) {
        for (program, keys) in other.points {
            self.points.entry(program).or_default().extend(keys);
        }
        for (program, spans) in other.spans {
            self.spans.entry(program).or_default().extend(spans);
        }
    }

    fn touched(&self, program: &str, keys: &BTreeSet<Vec<u8>>) -> bool {
        let pointed = self
            .points
            .get(program)
            .is_some_and(|points| meet(points, keys));
        let spanned = self
            .spans
            .get(program)
            .is_some_and(|spans| spans.iter().any(|span| span.holds_any(keys)));
        pointed || spanned
    }
}

fn meet(points: &BTreeSet<Vec<u8>>, keys: &BTreeSet<Vec<u8>>) -> bool {
    let (fewer, more) = match points.len() <= keys.len() {
        true => (points, keys),
        false => (keys, points),
    };
    fewer.iter().any(|key| more.contains(key))
}

impl Span {
    fn holds_any(&self, keys: &BTreeSet<Vec<u8>>) -> bool {
        let empty = self.hi.as_ref().is_some_and(|hi| *hi <= self.lo);
        if empty {
            return false;
        }
        let hi = match &self.hi {
            Some(hi) => Bound::Excluded(hi.as_slice()),
            None => Bound::Unbounded,
        };
        let range = (Bound::Included(self.lo.as_slice()), hi);
        keys.range::<[u8], _>(range).next().is_some()
    }
}

#[derive(Default)]
pub struct Recorder(Mutex<ReadSet>);

impl Recorder {
    pub fn note(&self, note: impl FnOnce(&mut ReadSet)) {
        let mut reads = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        note(&mut reads);
    }

    pub fn into_reads(self) -> ReadSet {
        self.0.into_inner().unwrap_or_else(PoisonError::into_inner)
    }
}
