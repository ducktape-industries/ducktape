//! Which operations of a commitment's log are active: where each key's latest write lies, and a bit
//! per location the log holds. A key's place is found by its digest's first eight bytes where the
//! index lives in rows, so the log tells apart keys that share them.
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;

use commonware_cryptography::sha256::Digest;
use commonware_storage::journal::contiguous::Contiguous as _;
use commonware_utils::bitmap::Prunable;

use super::engine::Log;
use super::rows::{CHUNK_BYTES, Chunk, Header, Rows, Taken};
use crate::{Error, Op, Result};

const CHUNK_BITS: u64 = CHUNK_BYTES as u64 * 8;

pub struct Active {
    index: Index,
    bits: Prunable<CHUNK_BYTES>,
    keys: u64,
    commit: Option<u64>,
}

enum Index {
    Built(HashMap<Digest, u64>),
    Kept {
        rows: Rows,
        changed: HashMap<u64, Chain>,
    },
}

struct Chain {
    written: Vec<u64>,
    now: Vec<u64>,
}

impl Active {
    pub fn from(start: u64, floor: u64) -> Result<Active> {
        let mut bits = pruned(start / CHUNK_BITS)?;
        bits.extend_to(floor);
        Ok(Active {
            index: Index::Built(HashMap::new()),
            bits,
            keys: 0,
            commit: None,
        })
    }

    pub fn restored(rows: Rows, header: Header) -> Result<Active> {
        let mut bits = pruned(header.pruned_chunks)?;
        for (expected, (n, chunk)) in (header.pruned_chunks..).zip(rows.chunks(header)?) {
            if n != expected {
                return Err(torn());
            }
            bits.push_chunk(&chunk);
        }
        if bits.len() < header.size {
            return Err(torn());
        }
        bits.truncate(header.size);
        Ok(Active {
            index: Index::Kept {
                rows,
                changed: HashMap::new(),
            },
            bits,
            keys: header.active_keys,
            commit: header.size.checked_sub(1),
        })
    }

    pub fn keys(&self) -> u64 {
        self.keys
    }

    pub fn kept(&self) -> bool {
        matches!(self.index, Index::Kept { .. })
    }

    pub fn header(&self) -> Header {
        Header {
            size: self.bits.len(),
            active_keys: self.keys,
            pruned_chunks: self.bits.pruned_chunks() as u64,
        }
    }

    pub async fn locate<E: commonware_storage::Context>(
        &self,
        log: &Log<E>,
        keys: &BTreeSet<Digest>,
    ) -> Result<BTreeMap<u64, Digest>> {
        if let Index::Built(places) = &self.index {
            let placed = keys
                .iter()
                .filter_map(|key| Some((*places.get(key)?, *key)));
            return Ok(placed.collect());
        }
        let mut candidates = BTreeSet::new();
        for key in keys {
            candidates.extend(self.index.chain(key)?);
        }
        let candidates: Vec<u64> = candidates.into_iter().collect();
        let ops = log.read_many(&candidates).await?;
        let located = candidates.into_iter().zip(ops);
        Ok(located
            .filter_map(|(at, op)| match op {
                Op::Update(key, _) if keys.contains(&key) => Some((at, key)),
                _ => None,
            })
            .collect())
    }

    pub fn holds(&self, key: &Digest, at: u64) -> Result<bool> {
        match &self.index {
            Index::Built(places) => Ok(places.get(key) == Some(&at)),
            Index::Kept { .. } => Ok(self.index.chain(key)?.contains(&at)),
        }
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
        self.index.moved(key, from, to)?;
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

    pub fn prune(&mut self, to: u64) {
        self.bits.prune_to_bit(to);
    }

    pub fn take(&mut self, since: u64) -> Taken {
        let mut taken = Taken::default();
        let Index::Kept { changed, .. } = &mut self.index else {
            return taken;
        };
        let first = self.bits.pruned_chunks() as u64;
        let last = self.bits.len().saturating_sub(1) / CHUNK_BITS;
        let mut touched: BTreeSet<u64> = (since.saturating_sub(1) / CHUNK_BITS..=last).collect();
        for (key, chain) in changed.drain() {
            if chain.now == chain.written {
                continue;
            }
            let left = chain.written.iter().filter(|at| !chain.now.contains(at));
            touched.extend(left.map(|at| at / CHUNK_BITS));
            taken.chains.push((key, chain.now));
        }
        taken.chunks = self.chunks(touched.into_iter().filter(|n| *n >= first));
        taken
    }

    pub fn keep(&mut self, rows: &Rows) -> Result<Header> {
        let Index::Built(places) = &self.index else {
            return Ok(self.header());
        };
        let mut placed: Vec<(u64, u64)> =
            places.iter().map(|(key, at)| (prefix(key), *at)).collect();
        placed.sort_unstable();
        let chains = placed
            .chunk_by(|(one, _), (other, _)| one == other)
            .map(|chain| (chain[0].0, chain.iter().map(|(_, at)| *at).collect()));
        let header = self.header();
        let chunks = self.chunks(self.held());
        rows.replace(header, chunks, chains)?;
        self.index = Index::Kept {
            rows: rows.clone(),
            changed: HashMap::new(),
        };
        Ok(header)
    }

    fn held(&self) -> Range<u64> {
        let first = self.bits.pruned_chunks() as u64;
        first..self.bits.len().div_ceil(CHUNK_BITS)
    }

    fn chunks(&self, of: impl Iterator<Item = u64>) -> Vec<(u64, Chunk)> {
        of.map(|n| (n, *self.bits.get_chunk(n as usize))).collect()
    }
}

impl Index {
    fn chain(&self, key: &Digest) -> Result<Vec<u64>> {
        match self {
            Index::Built(places) => Ok(places.get(key).copied().into_iter().collect()),
            Index::Kept { rows, changed } => match changed.get(&prefix(key)) {
                Some(chain) => Ok(chain.now.clone()),
                None => rows.chain(prefix(key)),
            },
        }
    }

    fn moved(&mut self, key: &Digest, from: Option<u64>, to: Option<u64>) -> Result<()> {
        let (rows, changed) = match self {
            Index::Built(places) => {
                match to {
                    Some(to) => places.insert(*key, to),
                    None => places.remove(key),
                };
                return Ok(());
            }
            Index::Kept { rows, changed } => (rows, changed),
        };
        let prefix = prefix(key);
        let chain = match changed.entry(prefix) {
            Entry::Occupied(held) => held.into_mut(),
            Entry::Vacant(empty) => {
                let written = rows.chain(prefix)?;
                let now = written.clone();
                empty.insert(Chain { written, now })
            }
        };
        chain.now.retain(|at| Some(*at) != from);
        chain.now.extend(to);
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

fn torn() -> Error {
    Error::Corrupt("a commitment's activity rows do not reach the size their header names".into())
}
