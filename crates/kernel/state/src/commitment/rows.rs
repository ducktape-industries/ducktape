//! A commitment's snapshot index in its store's database: a row per translated key's chain, a row
//! per activity chunk, and a header naming the log size they stand at, written as each commit lands.

use crate::{Error, Result, Storage};

const LAYOUT: u8 = 1;
const HEADER: u8 = b'h';
const CHAIN: u8 = b'k';
const CHUNK: u8 = b'c';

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

#[derive(Clone)]
pub struct Rows {
    storage: Storage,
    prefix: Vec<u8>,
}

impl Rows {
    pub fn of(storage: &Storage, name: &str) -> Rows {
        let mut prefix = b"\xffindex\0".to_vec();
        prefix.extend_from_slice(name.as_bytes());
        prefix.push(0);
        Rows {
            storage: storage.clone(),
            prefix,
        }
    }

    fn key(&self, kind: u8, n: u64) -> Vec<u8> {
        let mut key = self.prefix.clone();
        key.push(kind);
        key.extend_from_slice(&n.to_be_bytes());
        key
    }

    pub fn header(&self) -> Result<Option<Header>> {
        let Some(row) = self.storage.row(&self.key(HEADER, 0))? else {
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

    pub fn chain(&self, key: u64) -> Result<Vec<u64>> {
        let row = self.storage.row(&self.key(CHAIN, key))?;
        let row = row.unwrap_or_default();
        Ok((0..row.len() / 8).map(|at| u64_at(&row, at * 8)).collect())
    }

    pub fn chunks(&self, header: Header) -> Result<Vec<(u64, Chunk)>> {
        let mut end = self.prefix.clone();
        end.push(CHUNK + 1);
        let at = self.prefix.len() + 1;
        self.storage
            .rows(&self.key(CHUNK, header.pruned_chunks), &end)?
            .map(|row| {
                let (key, value) = row?;
                let index = key
                    .get(at..)
                    .and_then(|index| <[u8; 8]>::try_from(index).ok())
                    .map(u64::from_be_bytes);
                let chunk = Chunk::try_from(value.as_slice()).ok();
                index.zip(chunk).ok_or_else(|| {
                    Error::Corrupt("a commitment's activity chunk row does not read".into())
                })
            })
            .collect()
    }

    /// Writes what a commit changed since `last` in one batch, so the header and the rows it
    /// names land together.
    pub fn write(&self, taken: Taken, header: Header, last: Header) -> Result<()> {
        let mut puts = Vec::new();
        let mut deletes = Vec::new();
        for (key, chain) in taken.chains {
            let row = self.key(CHAIN, key);
            match chain.is_empty() {
                true => deletes.push(row),
                false => puts.push((row, encoded(&chain))),
            }
        }
        for (n, chunk) in taken.chunks {
            puts.push((self.key(CHUNK, n), chunk.to_vec()));
        }
        deletes.extend((last.pruned_chunks..header.pruned_chunks).map(|n| self.key(CHUNK, n)));
        puts.push((self.key(HEADER, 0), encode(header)));
        self.storage.write_rows(puts, deletes)
    }

    pub fn replace(
        &self,
        header: Header,
        chunks: Vec<(u64, Chunk)>,
        chains: impl Iterator<Item = (u64, Vec<u64>)>,
    ) -> Result<()> {
        self.forget()?;
        let mut rows = self.storage.rewrite_rows(&self.prefix, &self.end())?;
        for (n, chunk) in chunks {
            rows.put(self.key(CHUNK, n), chunk.to_vec())?;
        }
        for (key, chain) in chains {
            rows.put(self.key(CHAIN, key), encoded(&chain))?;
        }
        rows.put(self.key(HEADER, 0), encode(header))?;
        rows.write()
    }

    pub(crate) fn forget(&self) -> Result<()> {
        self.storage
            .write_rows(Vec::new(), vec![self.key(HEADER, 0)])
    }

    pub fn clear(&self) -> Result<()> {
        self.forget()?;
        self.storage
            .rewrite_rows(&self.prefix, &self.end())?
            .write()
    }

    fn end(&self) -> Vec<u8> {
        let mut end = self.prefix.clone();
        let last = end.len() - 1;
        end[last] = 1;
        end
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
