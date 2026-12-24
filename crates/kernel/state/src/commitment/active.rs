//! Which operations of a commitment's log are active: where each key's latest write lies, and a bit
//! per location the log holds. A key's place is found in the store's rows by its digest's first
//! eight bytes, so the log tells apart keys that share them.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use commonware_cryptography::sha256::Digest;
use commonware_storage::Context;
use commonware_storage::journal::contiguous::Contiguous as _;
use commonware_utils::bitmap::Prunable;

use super::engine::Log;
use super::rows::{CHUNK_BYTES, Header, Index, Rows, Taken};
use crate::keys::Keys;
use crate::storage::Change;
use crate::{Error, Op, Result};

const CHUNK_BITS: u64 = CHUNK_BYTES as u64 * 8;
const TORN: &str = "the activity rows do not reach the size their header names";
const PRUNED: &str = "the log starts past a place the rows name";

pub struct Active {
    rows: Rows,
    changed: HashMap<u64, Chain>,
    bits: Prunable<CHUNK_BYTES>,
    keys: u64,
    commit: Option<u64>,
    written: Header,
    head: Head,
}

/// What the rows' header says of them. Rows without one are built again from the log.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Head {
    /// The size the rows were last written at, less than the log's by what rests in memory.
    Names,
    Missing,
    /// A size the log no longer reaches: it rests as it was, to tell that the log lost its end.
    Past(u64),
}

struct Chain {
    written: Vec<u64>,
    now: Vec<u64>,
}

impl Active {
    /// The index of a log that starts at `start` before any operation from `floor` on is taken in.
    pub fn empty(rows: Rows, start: u64, floor: u64, past: Option<u64>) -> Result<Active> {
        let head = match past {
            Some(size) => Head::Past(size),
            None => {
                rows.forget()?;
                Head::Missing
            }
        };
        rows.empty()?;
        let pruned_chunks = start / CHUNK_BITS;
        let mut bits = pruned(pruned_chunks)?;
        bits.extend_to(floor);
        Ok(Active {
            rows,
            changed: HashMap::new(),
            bits,
            keys: 0,
            commit: None,
            written: Header {
                size: start,
                active_keys: 0,
                pruned_chunks,
            },
            head,
        })
    }

    pub fn restored(rows: Rows, header: Header, start: u64) -> Result<Active> {
        let mut bits = pruned(header.pruned_chunks)?;
        for (expected, (n, chunk)) in (header.pruned_chunks..).zip(rows.chunks(header)?) {
            if n != expected {
                return Err(rows.unread(TORN));
            }
            bits.push_chunk(&chunk);
        }
        if bits.len() < header.size {
            return Err(rows.unread(TORN));
        }
        bits.truncate(header.size);
        let active = Active {
            rows,
            changed: HashMap::new(),
            bits,
            keys: header.active_keys,
            commit: header.size.checked_sub(1),
            written: header,
            head: Head::Names,
        };
        let first = active.hinted(header.pruned_chunks * CHUNK_BITS).next();
        if first.is_some_and(|first| first < start) {
            return Err(active.rows.unread(PRUNED));
        }
        Ok(active)
    }

    pub fn index(&self) -> &Index {
        self.rows.index()
    }

    pub fn keys(&self) -> u64 {
        self.keys
    }

    pub fn size(&self) -> u64 {
        self.bits.len()
    }

    pub fn named(&self) -> bool {
        self.head == Head::Names
    }

    pub fn past(&self) -> Option<u64> {
        match self.head {
            Head::Past(size) => Some(size),
            Head::Names | Head::Missing => None,
        }
    }

    fn header(&self) -> Header {
        Header {
            size: self.bits.len(),
            active_keys: self.keys,
            pruned_chunks: self.bits.pruned_chunks() as u64,
        }
    }

    fn written<'a>(
        &self,
        keys: impl IntoIterator<Item = &'a Digest>,
    ) -> Result<Vec<(u64, Vec<u64>)>> {
        let prefixes: BTreeSet<u64> = keys
            .into_iter()
            .map(prefix)
            .filter(|prefix| !self.changed.contains_key(prefix))
            .collect();
        let prefixes: Vec<u64> = prefixes.into_iter().collect();
        let chains = self.rows.chains(&prefixes)?;
        Ok(prefixes.into_iter().zip(chains).collect())
    }

    fn places<'a>(&self, keys: impl Iterator<Item = &'a Digest> + Clone) -> Result<BTreeSet<u64>> {
        let written = self.written(keys.clone())?;
        let changed = keys.filter_map(|key| self.changed.get(&prefix(key)));
        let changed = changed.flat_map(|chain| chain.now.iter().copied());
        let written = written.into_iter().flat_map(|(_, places)| places);
        Ok(changed.chain(written).collect())
    }

    pub fn touch<'a>(&mut self, keys: impl IntoIterator<Item = &'a Digest>) -> Result<()> {
        for (prefix, written) in self.written(keys)? {
            let now = written.clone();
            self.changed.insert(prefix, Chain { written, now });
        }
        Ok(())
    }

    fn touched(&mut self, key: &Digest) -> Result<&mut Vec<u64>> {
        let chain = self.changed.get_mut(&prefix(key));
        Ok(&mut chain.ok_or(Error::Unindexed)?.now)
    }

    pub async fn locate<E: Context>(
        &self,
        log: &Log<E>,
        keys: &BTreeSet<Digest>,
    ) -> Result<BTreeMap<u64, Digest>> {
        let candidates: Vec<u64> = self.places(keys.iter())?.into_iter().collect();
        let ops = log.read_many(&candidates).await?;
        let located = candidates.into_iter().zip(ops);
        Ok(located
            .filter_map(|(at, op)| match op {
                Op::Update(key, _) if keys.contains(&key) => Some((at, key)),
                _ => None,
            })
            .collect())
    }

    pub fn held(&self, places: &[u64], ops: &[Op]) -> Result<BTreeSet<u64>> {
        let keys = ops.iter().filter_map(|op| match op {
            Op::Update(key, _) => Some(key),
            Op::Delete(_) | Op::Commit(..) => None,
        });
        let named = self.places(keys)?;
        Ok(places
            .iter()
            .copied()
            .filter(|at| named.contains(at))
            .collect())
    }

    pub fn hinted(&self, from: u64) -> impl Iterator<Item = u64> + '_ {
        let mut at = from;
        std::iter::from_fn(move || {
            while at < self.bits.len() {
                let chunk = self.bits.get_chunk_containing(at);
                let byte = chunk[(at % CHUNK_BITS / 8) as usize] >> (at % 8);
                if byte != 0 {
                    let found = at + u64::from(byte.trailing_zeros());
                    at = found + 1;
                    return Some(found);
                }
                at = (at / 8 + 1) * 8;
            }
            None
        })
    }

    pub fn extend_to(&mut self, size: u64) {
        self.bits.extend_to(size);
    }

    pub fn moved(&mut self, key: &Digest, from: Option<u64>, to: Option<u64>) -> Result<()> {
        let places = self.touched(key)?;
        places.retain(|at| Some(*at) != from);
        places.extend(to);
        if let Some(from) = from {
            self.bits.set_bit(from, false);
            self.keys -= 1;
        }
        if let Some(to) = to {
            self.bits.set_bit(to, true);
            self.keys += 1;
        }
        Ok(())
    }

    pub fn committed(&mut self, at: u64) {
        if let Some(last) = self.commit.replace(at) {
            self.bits.set_bit(last, false);
        }
        self.bits.set_bit(at, true);
    }

    /// Takes in the log's operations `ops`, the first of them at `start`, and has `keys` take in
    /// what each one changed.
    pub async fn follow<E: Context>(
        &mut self,
        log: &Log<E>,
        start: u64,
        ops: &[Op],
        mut keys: Option<&mut Keys>,
    ) -> Result<()> {
        self.extend_to(start + ops.len() as u64);
        self.touch(ops.iter().filter_map(|op| match op {
            Op::Update(key, _) | Op::Delete(key) => Some(key),
            Op::Commit(..) => None,
        }))?;
        let mut places = BTreeSet::new();
        for op in ops {
            if let Op::Update(key, _) | Op::Delete(key) = op {
                places.extend(self.touched(key)?.iter().copied());
            }
        }
        let places: Vec<u64> = places.into_iter().collect();
        let read = log.read_many(&places).await?;
        let earlier: HashMap<u64, Op> = places.into_iter().zip(read).collect();
        for (at, op) in (start..).zip(ops) {
            let (key, leaf) = match op {
                Op::Update(key, leaf) => (key, Some(leaf)),
                Op::Delete(key) => (key, None),
                Op::Commit(..) => {
                    self.committed(at);
                    continue;
                }
            };
            let before = self.touched(key)?.iter().find_map(|place| {
                let op = match place.checked_sub(start) {
                    Some(own) => ops.get(own as usize),
                    None => earlier.get(place),
                };
                match op {
                    Some(Op::Update(name, leaf)) if name == key => Some((*place, leaf)),
                    _ => None,
                }
            });
            let (from, before) = before.unzip();
            self.moved(key, from, leaf.map(|_| at))?;
            if let Some(keys) = &mut keys {
                keys.moved(before.map(Vec::as_slice), leaf.map(Vec::as_slice))?;
            }
        }
        Ok(())
    }

    pub fn prune(&mut self, to: u64) {
        self.bits.prune_to_bit(to);
    }

    fn taken(&mut self) -> Taken {
        let mut taken = Taken::default();
        let first = self.bits.pruned_chunks() as u64;
        let last = self.bits.len().saturating_sub(1) / CHUNK_BITS;
        let since = self.written.size.saturating_sub(1) / CHUNK_BITS;
        let mut touched: BTreeSet<u64> = (since..=last).collect();
        for (key, chain) in self.changed.drain() {
            if chain.now == chain.written {
                continue;
            }
            let left = chain.written.iter().filter(|at| !chain.now.contains(at));
            touched.extend(left.map(|at| at / CHUNK_BITS));
            taken.chains.push((key, chain.now));
        }
        let held = touched.into_iter().filter(|n| *n >= first);
        taken.chunks = held
            .map(|n| (n, *self.bits.get_chunk(n as usize)))
            .collect();
        taken
    }

    /// Writes what moved since the last write in one batch with `change`. Only a write at the
    /// log's end leaves a header, so rows cut short of it are built again.
    pub fn write(&mut self, mut change: Change, at_the_end: bool) -> Result<()> {
        let header = self.header();
        let taken = self.taken();
        let pruned = self.written.pruned_chunks..header.pruned_chunks;
        self.rows.stage(&mut change, taken, pruned);
        self.head = match self.head {
            Head::Past(size) if header.size < size => Head::Past(size),
            _ if at_the_end => {
                self.rows.name(&mut change, header);
                Head::Names
            }
            _ => {
                self.rows.unname(&mut change);
                Head::Missing
            }
        };
        self.rows.write(change)?;
        self.written = header;
        Ok(())
    }
}

pub(super) fn prefix(key: &Digest) -> u64 {
    let [a, b, c, d, e, f, g, h, ..] = key.0;
    u64::from_be_bytes([a, b, c, d, e, f, g, h])
}

fn pruned(chunks: u64) -> Result<Prunable<CHUNK_BYTES>> {
    Prunable::new_with_pruned_chunks(chunks as usize)
        .map_err(|error| Error::Corrupt(error.to_string()))
}
