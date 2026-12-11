//! A commitment's snapshot index in its store's database: a row per translated key's chain, a row
//! per activity chunk, and a header naming the log size they stand at, written as each commit lands.

use commonware_storage::{
    index::persisted::Backing,
    qmdb::any::{
        BITMAP_CHUNK_BYTES, Persisted,
        db::{Persist, Taking, Written},
    },
};

use crate::{Error, Result, Storage, storage::Chunks};

const LAYOUT: u8 = 1;
const HEADER: u8 = b'h';
const CHAIN: u8 = b'k';
const CHUNK: u8 = b'c';

pub type Chunk = [u8; BITMAP_CHUNK_BYTES];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub size: u64,
    pub active_keys: u64,
    pub pruned_chunks: u64,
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

    pub fn persisted(&self, header: Header) -> Result<Persisted<'static, BITMAP_CHUNK_BYTES>> {
        let chunks = self.chunks(header.pruned_chunks)?;
        Ok(Persisted {
            size: header.size,
            active_keys: header.active_keys,
            chunks: Box::new(chunks.into_iter()),
        })
    }

    fn chunks(&self, from: u64) -> Result<Vec<(u64, Chunk)>> {
        let mut end = self.prefix.clone();
        end.push(CHUNK + 1);
        let at = self.prefix.len() + 1;
        self.storage
            .rows(&self.key(CHUNK, from), &end)?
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
    pub fn write(&self, taking: Taking<BITMAP_CHUNK_BYTES>, last: Header) -> Result<Header> {
        let mut puts = Vec::new();
        let mut deletes = Vec::new();
        self.stage(&taking, &mut puts, &mut deletes);
        deletes.extend((last.pruned_chunks..taking.pruned_chunks).map(|n| self.key(CHUNK, n)));
        let header = header_of(&taking);
        puts.push((self.key(HEADER, 0), encode(header)));
        self.storage.write_rows(puts, deletes)?;
        Ok(header)
    }

    /// Replaces every row with the whole index `persist` streams through a filling: the header
    /// goes first and comes back last, so a write cut short leaves none and the next open builds
    /// the index again.
    pub fn replace(
        &self,
        persist: impl FnOnce(&mut Filling<'_>) -> Result<Written>,
    ) -> Result<Header> {
        self.forget()?;
        let mut filling = Filling {
            rows: self,
            chunks: self.storage.rewrite_rows(&self.prefix, &self.end())?,
        };
        let written = persist(&mut filling)?;
        let header = Header {
            size: written.size,
            active_keys: written.active_keys,
            pruned_chunks: written.pruned_chunks,
        };
        filling.chunks.put(self.key(HEADER, 0), encode(header))?;
        filling.chunks.write()?;
        Ok(header)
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

    fn stage(
        &self,
        taking: &Taking<BITMAP_CHUNK_BYTES>,
        puts: &mut Vec<(Vec<u8>, Vec<u8>)>,
        deletes: &mut Vec<Vec<u8>>,
    ) {
        for (key, chain) in &taking.chains {
            let row = self.key(CHAIN, *key);
            match chain.is_empty() {
                true => deletes.push(row),
                false => puts.push((row, chain.iter().flat_map(|at| at.to_le_bytes()).collect())),
            }
        }
        for (n, chunk) in &taking.chunks {
            puts.push((self.key(CHUNK, *n), chunk.to_vec()));
        }
    }
}

/// A whole index on its way into a commitment's rows, put in batches as it is read.
pub struct Filling<'a> {
    rows: &'a Rows,
    chunks: Chunks<'a>,
}

impl Persist<BITMAP_CHUNK_BYTES> for Filling<'_> {
    type Error = Error;

    fn chunk(&mut self, n: u64, chunk: Chunk) -> Result<()> {
        self.chunks.put(self.rows.key(CHUNK, n), chunk.to_vec())
    }

    fn chain(&mut self, key: u64, chain: &[u64]) -> Result<()> {
        let row = chain.iter().flat_map(|at| at.to_le_bytes()).collect();
        self.chunks.put(self.rows.key(CHAIN, key), row)
    }
}

impl Backing for Rows {
    fn chain(&self, key: u64) -> Vec<u64> {
        let row = self
            .storage
            .row(&self.key(CHAIN, key))
            .expect("the store reads a commitment's index chain");
        row.map(|row| (0..row.len() / 8).map(|at| u64_at(&row, at * 8)).collect())
            .unwrap_or_default()
    }
}

fn header_of(taking: &Taking<BITMAP_CHUNK_BYTES>) -> Header {
    Header {
        size: taking.size,
        active_keys: taking.active_keys,
        pruned_chunks: taking.pruned_chunks,
    }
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
