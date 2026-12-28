//! Which operations of a commitment's log are active: where each key's latest write lies, and a bit
//! per location the log holds. A key's place is found in the store's rows by its digest's first
//! eight bytes, so the log tells apart keys that share them. A chunk of bits is read from its row
//! when a block first needs it, so opening an index costs the same however many keys it holds.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;

use commonware_cryptography::sha256::Digest;
use commonware_storage::Context;

use super::engine::Log;
use super::rows::{CHUNK_BYTES, Chunk, Header, Index, Rows, Taken};
use crate::keys::Keys;
use crate::storage::Change;
use crate::{Error, Op, Result};

const CHUNK_BITS: u64 = CHUNK_BYTES as u64 * 8;
const TORN: &str = "the activity rows do not reach the size their header names";
const PRUNED: &str = "the log starts past a place the rows name";

pub struct Active {
    rows: Rows,
    changed: HashMap<u64, Chain>,
    bits: Bits,
    keys: u64,
    commit: Option<u64>,
    written: Header,
    head: Head,
}

/// The chunks in memory: each one that is not as its row has it, and each a block has needed.
struct Bits {
    held: BTreeMap<u64, Chunk>,
    first: u64,
    size: u64,
}

impl Bits {
    fn extend_to(&mut self, size: u64) {
        let laid = self.size.div_ceil(CHUNK_BITS).max(self.first);
        let added = laid..size.div_ceil(CHUNK_BITS);
        self.held.extend(added.map(|n| (n, [0; CHUNK_BYTES])));
        self.size = self.size.max(size);
    }

    fn chunk(&self, n: u64) -> Result<Chunk> {
        self.held.get(&n).copied().ok_or(Error::Unindexed)
    }

    fn set(&mut self, at: u64, active: bool) -> Result<()> {
        let chunk = self.held.get_mut(&(at / CHUNK_BITS));
        let byte = &mut chunk.ok_or(Error::Unindexed)?[(at % CHUNK_BITS / 8) as usize];
        let bit = 1 << (at % 8);
        match active {
            true => *byte |= bit,
            false => *byte &= !bit,
        }
        Ok(())
    }

    fn prune(&mut self, to: u64) {
        self.first = self.first.max(to / CHUNK_BITS);
        self.held = self.held.split_off(&self.first);
    }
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
        let mut bits = Bits {
            held: BTreeMap::new(),
            first: pruned_chunks,
            size: 0,
        };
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
        let commit = header.size.checked_sub(1);
        let mut active = Active {
            rows,
            changed: HashMap::new(),
            bits: Bits {
                held: BTreeMap::new(),
                first: header.pruned_chunks,
                size: header.size,
            },
            keys: header.active_keys,
            commit,
            written: header,
            head: Head::Names,
        };
        active.hold(commit)?;
        let pruned = active.hinted(header.pruned_chunks * CHUNK_BITS..start, 1)?;
        if !pruned.is_empty() {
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
        self.bits.size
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
            size: self.bits.size,
            active_keys: self.keys,
            pruned_chunks: self.bits.first,
        }
    }

    /// Reads into memory the chunks of `places` that are not there yet.
    fn hold(&mut self, places: impl IntoIterator<Item = u64>) -> Result<()> {
        let chunks: BTreeSet<u64> = places
            .into_iter()
            .map(|at| at / CHUNK_BITS)
            .filter(|n| !self.bits.held.contains_key(n))
            .collect();
        let chunks: Vec<u64> = chunks.into_iter().collect();
        let read = self.rows.chunks_at(&chunks)?;
        self.bits.held.extend(chunks.into_iter().zip(read));
        Ok(())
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
        let written = self.written(keys)?;
        let places = written.iter().flat_map(|(_, places)| places);
        self.hold(places.copied())?;
        for (prefix, written) in written {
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
        stood: Option<&BTreeSet<Digest>>,
    ) -> Result<BTreeMap<u64, Digest>> {
        let sought = stood.unwrap_or(keys);
        let written: HashMap<u64, Vec<u64>> = self.written(sought)?.into_iter().collect();
        let mut located = BTreeMap::new();
        let mut unsure = BTreeSet::new();
        for key in sought {
            let changed = self.changed.get(&prefix(key)).map(|chain| &chain.now);
            let places = changed.or_else(|| written.get(&prefix(key)));
            match (places.map_or(&[][..], Vec::as_slice), stood) {
                ([at], Some(_)) => {
                    located.insert(*at, *key);
                }
                (places, _) => unsure.extend(places.iter().copied()),
            }
        }
        let unsure: Vec<u64> = unsure.into_iter().collect();
        let ops = log.read_many(&unsure).await?;
        located.extend(unsure.into_iter().zip(ops).filter_map(|(at, op)| match op {
            Op::Update(key, _) if sought.contains(&key) => Some((at, key)),
            _ => None,
        }));
        Ok(located)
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

    /// The first `most` places of `within` whose bits are set.
    pub fn hinted(&self, within: Range<u64>, most: usize) -> Result<Vec<u64>> {
        let mut found = Vec::new();
        let mut rows = None;
        let mut at = within.start;
        while at < within.end && found.len() < most {
            let n = at / CHUNK_BITS;
            let chunk = match (self.bits.held.get(&n), &mut rows) {
                (Some(chunk), _) => *chunk,
                (None, Some(rows)) => self.next(rows, n)?,
                (None, unopened) => {
                    let rows = unopened.insert(self.rows.chunks_from(n)?);
                    self.next(rows, n)?
                }
            };
            let end = within.end.min((n + 1) * CHUNK_BITS);
            let set = (at..end).filter(|at| is_set(&chunk, *at));
            found.extend(set.take(most - found.len()));
            at = end;
        }
        Ok(found)
    }

    fn next(&self, rows: &mut impl Iterator<Item = Result<(u64, Chunk)>>, n: u64) -> Result<Chunk> {
        let from_n = |row: &Result<(u64, Chunk)>| row.as_ref().map_or(true, |(at, _)| *at >= n);
        match rows.find(from_n).transpose()? {
            Some((at, chunk)) if at == n => Ok(chunk),
            _ => Err(self.rows.unread(TORN)),
        }
    }

    pub fn extend_to(&mut self, size: u64) {
        self.bits.extend_to(size);
    }

    pub fn moved(&mut self, key: &Digest, from: Option<u64>, to: Option<u64>) -> Result<()> {
        let places = self.touched(key)?;
        places.retain(|at| Some(*at) != from);
        places.extend(to);
        if let Some(from) = from {
            self.bits.set(from, false)?;
            self.keys -= 1;
        }
        if let Some(to) = to {
            self.bits.set(to, true)?;
            self.keys += 1;
        }
        Ok(())
    }

    pub fn committed(&mut self, at: u64) -> Result<()> {
        if let Some(last) = self.commit.replace(at) {
            self.bits.set(last, false)?;
        }
        self.bits.set(at, true)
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
                    self.committed(at)?;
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

    pub fn settle(&self) -> Result<()> {
        self.rows.settle()
    }

    pub fn prune(&mut self, to: u64) {
        self.bits.prune(to);
    }

    fn taken(&mut self) -> Result<Taken> {
        let mut taken = Taken::default();
        let last = self.bits.size.saturating_sub(1) / CHUNK_BITS;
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
        let left = touched.into_iter().filter(|n| *n >= self.bits.first);
        taken.chunks = left
            .map(|n| Ok((n, self.bits.chunk(n)?)))
            .collect::<Result<_>>()?;
        Ok(taken)
    }

    /// Writes what moved since the last write in one batch with `change`. Only a write at the
    /// log's end leaves a header, so rows cut short of it are built again.
    pub fn write(&mut self, mut change: Change, at_the_end: bool) -> Result<()> {
        let header = self.header();
        let taken = self.taken()?;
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

fn is_set(chunk: &Chunk, at: u64) -> bool {
    chunk[(at % CHUNK_BITS / 8) as usize] >> (at % 8) & 1 == 1
}
