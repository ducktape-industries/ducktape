//! A commitment's snapshot index in its store's database: a row per translated key's chain, a row
//! per activity chunk, and a header naming the log size they stand at, written as each commit lands.

use std::ops::Range;

use crate::storage::{Change, Reads};
use crate::{Error, Result, Storage};

const PREFIX: &[u8] = b"\xffindex\0";
const LAYOUT: u8 = 1;
const HEADER: u8 = b'h';
const CHAIN: u8 = b'k';
const CHUNK: u8 = b'c';
const UNREAD_CHUNK: &str = "an activity chunk's row is missing or does not read";

pub const CHUNK_BYTES: usize = 64;

pub type Chunk = [u8; CHUNK_BYTES];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub size: u64,
    pub active_keys: u64,
    pub pruned_chunks: u64,
}

#[derive(Default)]
pub struct Taken {
    pub chains: Vec<(u64, Vec<u64>)>,
    pub chunks: Vec<(u64, Chunk)>,
}

/// Where in a commitment's log each key it holds was last written, at the size its header names.
#[derive(Clone)]
pub struct Index {
    reads: Reads,
    prefix: Vec<u8>,
}

impl Index {
    pub fn of(reads: &Reads, name: &str) -> Index {
        let mut prefix = PREFIX.to_vec();
        prefix.extend_from_slice(name.as_bytes());
        prefix.push(0);
        Index {
            reads: reads.clone(),
            prefix,
        }
    }

    pub(crate) fn pinned(&self) -> Index {
        Index {
            reads: self.reads.pinned(),
            prefix: self.prefix.clone(),
        }
    }

    fn name(&self) -> std::borrow::Cow<'_, str> {
        let name = &self.prefix[PREFIX.len()..self.prefix.len() - 1];
        String::from_utf8_lossy(name)
    }

    fn key(&self, kind: u8, n: u64) -> Vec<u8> {
        let mut key = self.prefix.clone();
        key.push(kind);
        key.extend_from_slice(&n.to_be_bytes());
        key
    }

    pub fn header(&self) -> Result<Option<Header>> {
        let Some(row) = self.reads.raw(&self.key(HEADER, 0))? else {
            return Ok(None);
        };
        let [LAYOUT, rest @ ..] = row.as_slice() else {
            return Ok(None);
        };
        let [size, active_keys, pruned_chunks] = match rest.len() {
            24 => [0, 8, 16].map(|at| u64_at(rest, at)),
            _ => return Ok(None),
        };
        Ok(Some(Header {
            size,
            active_keys,
            pruned_chunks,
        }))
    }

    pub fn chain(&self, key: u64) -> Result<Option<Vec<u64>>> {
        Ok(places(self.reads.raw(&self.key(CHAIN, key))?))
    }

    fn chains(&self, keys: &[u64]) -> Result<Option<Vec<Vec<u64>>>> {
        let keys: Vec<Vec<u8>> = keys.iter().map(|key| self.key(CHAIN, *key)).collect();
        Ok(self
            .reads
            .raw_many(&keys)?
            .into_iter()
            .map(places)
            .collect())
    }
}

fn places(row: Option<Vec<u8>>) -> Option<Vec<u64>> {
    let row = row.unwrap_or_default();
    let (places, rest) = row.as_chunks::<8>();
    let reads = rest.is_empty();
    reads.then(|| places.iter().copied().map(u64::from_le_bytes).collect())
}

#[derive(Clone)]
pub struct Rows {
    storage: Storage,
    index: Index,
}

impl Rows {
    pub fn of(storage: &Storage, name: &str) -> Rows {
        Rows {
            storage: storage.clone(),
            index: Index::of(storage, name),
        }
    }

    pub(crate) fn index(&self) -> &Index {
        &self.index
    }

    fn key(&self, kind: u8, n: u64) -> Vec<u8> {
        self.index.key(kind, n)
    }

    pub fn header(&self) -> Result<Option<Header>> {
        self.index.header()
    }

    pub fn chains(&self, keys: &[u64]) -> Result<Vec<Vec<u64>>> {
        let chains = self.index.chains(keys)?;
        chains.ok_or_else(|| self.unread("a key's row ends inside a place"))
    }

    pub fn unread(&self, why: &str) -> Error {
        tracing::warn!(
            target: "ducktape::state",
            event = "commitment_index_unread",
            commitment = %self.index.name(),
            why,
            "a commitment's index does not read; the node builds it again from the log"
        );
        match self.forget() {
            Ok(()) => Error::Index(why.to_owned()),
            Err(error) => error,
        }
    }

    /// The chunks from the `from`th on, each read as it is taken.
    pub fn chunks_from(&self, from: u64) -> Result<impl Iterator<Item = Result<(u64, Chunk)>>> {
        let at = self.index.prefix.len() + 1;
        let rows = self
            .storage
            .rows(&self.key(CHUNK, from), &self.kind(CHUNK + 1))?;
        Ok(rows.map(move |row| {
            let (key, value) = row?;
            let index = key
                .get(at..)
                .and_then(|index| <[u8; 8]>::try_from(index).ok())
                .map(u64::from_be_bytes);
            let chunk = Chunk::try_from(value.as_slice()).ok();
            index.zip(chunk).ok_or_else(|| self.unread(UNREAD_CHUNK))
        }))
    }

    pub fn chunks_at(&self, chunks: &[u64]) -> Result<Vec<Chunk>> {
        let keys: Vec<Vec<u8>> = chunks.iter().map(|n| self.key(CHUNK, *n)).collect();
        let rows = self.index.reads.raw_many(&keys)?.into_iter();
        let chunks: Option<Vec<Chunk>> = rows
            .map(|row| Chunk::try_from(row?.as_slice()).ok())
            .collect();
        chunks.ok_or_else(|| self.unread(UNREAD_CHUNK))
    }

    pub(crate) fn stage(&self, change: &mut Change, taken: Taken, pruned: Range<u64>) {
        for (key, chain) in taken.chains {
            let row = self.key(CHAIN, key);
            match chain.is_empty() {
                true => change.deletes.push(row),
                false => change.puts.push((row, encoded(&chain))),
            }
        }
        for (n, chunk) in taken.chunks {
            change.puts.push((self.key(CHUNK, n), chunk.to_vec()));
        }
        change.deletes.extend(pruned.map(|n| self.key(CHUNK, n)));
    }

    pub(crate) fn name(&self, change: &mut Change, header: Header) {
        change.puts.push((self.key(HEADER, 0), encode(header)));
    }

    pub(crate) fn unname(&self, change: &mut Change) {
        change.deletes.push(self.key(HEADER, 0));
    }

    pub(crate) fn write(&self, change: Change) -> Result<()> {
        self.storage.write_rebuildable(change)
    }

    pub(crate) fn settle(&self) -> Result<()> {
        self.storage.settle()
    }

    pub(crate) fn forget(&self) -> Result<()> {
        let mut change = Change::default();
        self.unname(&mut change);
        self.write(change)
    }

    /// Removes every row but the header.
    pub(crate) fn empty(&self) -> Result<()> {
        for kind in [CHAIN, CHUNK] {
            self.storage
                .delete_rows(&self.kind(kind), &self.kind(kind + 1))?;
        }
        Ok(())
    }

    pub fn clear(&self) -> Result<()> {
        self.forget()?;
        self.empty()
    }

    fn kind(&self, kind: u8) -> Vec<u8> {
        let mut from = self.index.prefix.clone();
        from.push(kind);
        from
    }
}

fn encoded(chain: &[u64]) -> Vec<u8> {
    chain.iter().flat_map(|at| at.to_le_bytes()).collect()
}

fn encode(header: Header) -> Vec<u8> {
    let mut row = vec![LAYOUT];
    for n in [header.size, header.active_keys, header.pruned_chunks] {
        row.extend_from_slice(&n.to_le_bytes());
    }
    row
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    let mut word = [0u8; 8];
    word.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(word)
}
