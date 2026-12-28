//! A closed stretch of a commitment's log as one file nothing writes again: its operations in
//! chunks, the tree nodes they complete and the peaks before them. It stands by itself, and it may be
//! another node's: no part of it unpacks to more than `MOST_FRAMED` or than the bytes it is.
use std::ops::Range;

use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::{Copying, DecodeExt as _, Encode as _, ReadExt as _, varint::UInt};
use commonware_cryptography::sha256::Digest;
use commonware_runtime::{Blob, IoBufs, ReadOptions, WriteOptions};
use commonware_storage::journal;
use commonware_storage::merkle::hasher::Hasher as _;
use commonware_storage::merkle::{self, Family as _, Position};
use state_proof::tree::Tree;
use stored::Stored;

use super::{Family, Location, digest};
use crate::Op;

pub type Result<T> = std::result::Result<T, merkle::Error<Family>>;

const CHUNK_BYTES: usize = 64 << 10;
const MOST_FRAMED: usize = 256 << 10;
const LEVEL: i32 = zstd::DEFAULT_COMPRESSION_LEVEL;
const LOWEST_KEPT_HEIGHT: u32 = 6;
const TAIL_BYTES: u64 = 32 << 10;
const TRAILER_BYTES: usize = 8;

pub fn runtime(error: commonware_runtime::Error) -> merkle::Error<Family> {
    journal::Error::from(error).into()
}

fn damaged(what: &'static str) -> merkle::Error<Family> {
    merkle::Error::DataCorrupted(what)
}

fn undecodable(what: &'static str) -> merkle::Error<Family> {
    journal::Error::Codec(commonware_codec::Error::Invalid("pack", what)).into()
}

#[derive(BorshSerialize, BorshDeserialize)]
struct Head {
    start: u64,
    peaks: Vec<[u8; 32]>,
    nodes: Vec<[u8; 32]>,
    chunks: Vec<Placed>,
}

impl Stored for Head {
    const RECORD: &'static str = "a pack's head";
}

/// Where a chunk's operations and bytes end, each counted from the pack's first, and how long the
/// chunk is unpacked.
#[derive(Clone, Copy, BorshSerialize, BorshDeserialize)]
struct Placed {
    ops_end: u64,
    bytes_end: u64,
    unpacked_bytes: u32,
}

impl Head {
    fn holds(&self, stretch: &Range<u64>, bytes: u64) -> bool {
        let in_order = self
            .chunks
            .is_sorted_by(|a, b| a.ops_end < b.ops_end && a.bytes_end < b.bytes_end);
        let ends = self.chunks.last();
        let ends = ends.map(|last| (last.ops_end, last.bytes_end));
        let is_its = self.start == stretch.start;
        is_its && in_order && ends == Some((stretch.end - stretch.start, bytes))
    }
}

fn kept_nodes(leaves: u64) -> u64 {
    let lowest = leaves >> LOWEST_KEPT_HEIGHT;
    2 * lowest - u64::from(lowest.count_ones())
}

fn kept_places(stretch: &Range<u64>) -> impl Iterator<Item = Position<Family>> + use<> {
    let first = (stretch.start >> LOWEST_KEPT_HEIGHT) + 1;
    let last = stretch.end >> LOWEST_KEPT_HEIGHT;
    let ends = (first..=last).map(|n| n << LOWEST_KEPT_HEIGHT);
    ends.flat_map(|end| {
        let heights = LOWEST_KEPT_HEIGHT..=end.trailing_zeros();
        heights.map(move |height| {
            Family::subtree_root_position(Location::new(end - (1 << height)), height)
        })
    })
}

/// A node of the tree by the operation that completes it, the last one under it.
#[derive(Clone, Copy)]
pub struct Node {
    pub position: Position<Family>,
    pub height: u32,
    pub first: u64,
    pub last: u64,
}

impl Node {
    pub fn at(position: Position<Family>) -> Node {
        let height = Family::pos_to_height(position);
        Node::over(position, height)
    }

    fn over(position: Position<Family>, height: u32) -> Node {
        let first = *Family::leftmost_leaf(position, height);
        Node {
            position,
            height,
            first,
            last: first + (1 << height) - 1,
        }
    }

    fn halves(&self) -> Option<(Node, Node)> {
        let below = self.height.checked_sub(1)?;
        let (left, right) = Family::children(self.position, self.height);
        Some((Node::over(left, below), Node::over(right, below)))
    }
}

fn unpackable(error: std::io::Error) -> merkle::Error<Family> {
    runtime(error.into())
}

type Compressor = zstd::bulk::Compressor<'static>;

fn framed(bytes: &[u8], compressor: &mut Compressor) -> Result<Vec<u8>> {
    match bytes.len() > MOST_FRAMED {
        true => Ok([bytes, &digest(bytes).0].concat()),
        false => compressor.compress(bytes).map_err(unpackable),
    }
}

fn unframed(framed: &[u8], unpacked: u32) -> Result<Vec<u8>> {
    let len = unpacked as usize;
    let bytes = match len > MOST_FRAMED {
        true => framed
            .split_at_checked(len)
            .filter(|(bytes, sum)| digest(bytes).0 == **sum)
            .map(|(bytes, _)| bytes.to_vec()),
        false => zstd::bulk::decompress(framed, len).ok(),
    };
    bytes
        .filter(|bytes| bytes.len() == len)
        .ok_or(damaged("a pack does not unpack to what was packed"))
}

/// A pack being written.
pub struct Packing<B> {
    blob: B,
    compressor: Compressor,
    start: u64,
    chunk: Vec<u8>,
    chunks: Vec<Placed>,
    ops: u64,
    bytes: u64,
}

impl<B: Blob> Packing<B> {
    pub fn new(blob: B, start: u64) -> Result<Packing<B>> {
        let mut compressor = zstd::bulk::Compressor::new(LEVEL).map_err(unpackable)?;
        compressor.include_checksum(true).map_err(unpackable)?;
        Ok(Packing {
            blob,
            compressor,
            start,
            chunk: Vec::with_capacity(CHUNK_BYTES),
            chunks: Vec::new(),
            ops: 0,
            bytes: 0,
        })
    }

    pub async fn append(&mut self, ops: &[Op]) -> Result<()> {
        for op in ops {
            let before = self.chunk.len();
            pack_op(op, &mut self.chunk);
            let outgrown = before > 0 && self.chunk.len() > MOST_FRAMED;
            if outgrown {
                let last = self.chunk.split_off(before);
                self.cut().await?;
                self.chunk = last;
            }
            self.ops += 1;
            if self.chunk.len() >= CHUNK_BYTES {
                self.cut().await?;
            }
        }
        Ok(())
    }

    async fn write(&mut self, bytes: Vec<u8>) -> Result<()> {
        let at = self.bytes;
        self.bytes += bytes.len() as u64;
        let written = self
            .blob
            .write_at(at, IoBufs::from(bytes), WriteOptions::DONT_CACHE);
        written.await.map_err(runtime)
    }

    async fn cut(&mut self) -> Result<()> {
        let unpacked = u32::try_from(self.chunk.len())
            .map_err(|_| damaged("an operation is longer than a pack's chunk may be"))?;
        let framed = framed(&self.chunk, &mut self.compressor)?;
        self.chunk.clear();
        self.write(framed).await?;
        self.chunks.push(Placed {
            ops_end: self.ops,
            bytes_end: self.bytes,
            unpacked_bytes: unpacked,
        });
        Ok(())
    }

    pub async fn finish(
        mut self,
        peaks: &[Digest],
        node: impl Fn(Position<Family>) -> Option<Digest>,
    ) -> Result<()> {
        if !self.chunk.is_empty() {
            self.cut().await?;
        }
        let stretch = self.start..self.start + self.ops;
        let nodes = kept_places(&stretch).map(|position| {
            let node = node(position).ok_or(merkle::Error::MissingNode(position))?;
            Ok(node.0)
        });
        let head = stored::encode(&Head {
            start: self.start,
            peaks: peaks.iter().map(|peak| peak.0).collect(),
            nodes: nodes.collect::<Result<_>>()?,
            chunks: std::mem::take(&mut self.chunks),
        });
        let mut framed = framed(&head, &mut self.compressor)?;
        let lengths = [framed.len(), head.len()];
        for length in lengths {
            let length = u32::try_from(length).map_err(|_| damaged("a pack's head is too long"))?;
            framed.extend_from_slice(&length.to_le_bytes());
        }
        self.write(framed).await?;
        self.blob.sync().await.map_err(runtime)
    }
}

/// A pack open to be read.
pub struct Pack<B> {
    blob: B,
    head: Head,
}

impl<B: Blob> Pack<B> {
    pub async fn open(blob: B, size: u64, stretch: &Range<u64>) -> Result<Pack<B>> {
        let from = size.saturating_sub(TAIL_BYTES);
        let mut tail = read(&blob, from..size).await?;
        let cut = || damaged("a pack ends before its head");
        let at = tail.len().checked_sub(TRAILER_BYTES).ok_or_else(cut)?;
        let trailer = tail.split_off(at);
        let (lengths, _) = trailer.as_chunks::<4>();
        let [framed, unpacked] = [0, 1].map(|n| u32::from_le_bytes(lengths[n]));
        let end = size - TRAILER_BYTES as u64;
        let begins = end.checked_sub(u64::from(framed)).ok_or_else(cut)?;
        let framed = match begins.checked_sub(from) {
            Some(within) => tail.split_off(within as usize),
            None => read(&blob, begins..end).await?,
        };
        let head: Head = stored::decode(&unframed(&framed, unpacked)?)
            .map_err(|_| undecodable("its head is none"))?;
        let is_its = head.holds(stretch, begins);
        is_its
            .then_some(Pack { blob, head })
            .ok_or(damaged("a pack's head is not the one its name asks for"))
    }

    pub fn bytes(&self) -> usize {
        let Head {
            start: _,
            peaks,
            nodes,
            chunks,
        } = &self.head;
        let digests = size_of_val(peaks.as_slice()) + size_of_val(nodes.as_slice());
        digests + size_of_val(chunks.as_slice())
    }

    pub fn chunk_of(&self, at: u64) -> usize {
        let within = at - self.head.start;
        self.head
            .chunks
            .partition_point(|chunk| chunk.ops_end <= within)
    }

    pub async fn chunk(&self, n: usize) -> Result<Chunk> {
        let placed = self.head.chunks.get(n);
        let placed = placed.ok_or(damaged("a pack holds fewer operations than its name says"))?;
        let before = n.checked_sub(1).and_then(|n| self.head.chunks.get(n));
        let (ops, bytes) = before.map_or((0, 0), |before| (before.ops_end, before.bytes_end));
        let framed = read(&self.blob, bytes..placed.bytes_end).await?;
        let unpacked = unframed(&framed, placed.unpacked_bytes)?;
        let chunk = Chunk::of(self.head.start + ops, unpacked)?;
        let is_whole = chunk.end() == self.head.start + placed.ops_end;
        is_whole.then_some(chunk).ok_or(damaged(
            "a pack's chunk holds other operations than its head says",
        ))
    }

    pub fn kept(&self, node: Node) -> Option<Result<Digest>> {
        if node.height < LOWEST_KEPT_HEIGHT {
            return None;
        }
        let before = kept_nodes(node.last) - kept_nodes(self.head.start);
        let at = before + u64::from(node.height - LOWEST_KEPT_HEIGHT);
        let kept = self.head.nodes.get(at as usize).copied().map(Digest);
        Some(kept.ok_or(merkle::Error::MissingNode(node.position)))
    }

    pub fn peak(&self, position: Position<Family>) -> Option<Digest> {
        let mut peaks = Family::nodes_to_pin(Location::new(self.head.start)).zip(&self.head.peaks);
        let (_, peak) = peaks.find(|(at, _)| *at == position)?;
        Some(Digest(*peak))
    }
}

async fn read<B: Blob>(blob: &B, range: Range<u64>) -> Result<Vec<u8>> {
    let len = range.end - range.start;
    let read = blob.read_at(range.start, len as usize, ReadOptions::default());
    let read = read.await.map_err(runtime)?.coalesce();
    Ok(read.as_ref().to_vec())
}

/// A pack's operations that were packed together, unpacked.
pub struct Chunk {
    first: u64,
    bytes: Vec<u8>,
    ends: Vec<u32>,
}

impl Chunk {
    fn of(first: u64, bytes: Vec<u8>) -> Result<Chunk> {
        let mut ends = Vec::new();
        let mut rest = bytes.as_slice();
        while !rest.is_empty() {
            split_op(&mut rest)?;
            ends.push((bytes.len() - rest.len()) as u32);
        }
        Ok(Chunk { first, bytes, ends })
    }

    pub fn end(&self) -> u64 {
        self.first + self.ends.len() as u64
    }

    pub fn bytes(&self) -> usize {
        self.bytes.len() + size_of_val(self.ends.as_slice())
    }

    pub fn op(&self, at: u64) -> Result<Op> {
        let n = (at - self.first) as usize;
        let start = n.checked_sub(1).map_or(0, |before| self.ends[before]);
        let end = self.ends.get(n).copied();
        let end = end.ok_or(damaged("a pack's chunk holds no operation asked of it"))?;
        let (named, body) = split_op(&mut &self.bytes[start as usize..end as usize])?;
        let unread = || undecodable("one of its operations is none");
        match named {
            true => {
                let key = key_of(body).ok_or_else(unread)?;
                Ok(Op::Update(digest(key), body.to_vec()))
            }
            false => Op::decode(Copying(body)).map_err(|_| unread()),
        }
    }
}

fn pack_op(op: &Op, chunk: &mut Vec<u8>) {
    let row = match op {
        Op::Update(name, row) if key_of(row).is_some_and(|key| digest(key) == *name) => Some(row),
        _ => None,
    };
    let (named, body) = match row {
        Some(row) => (true, std::borrow::Cow::Borrowed(row.as_slice())),
        None => (false, op.encode().to_vec().into()),
    };
    let length = (body.len() as u64) << 1 | u64::from(named);
    chunk.extend_from_slice(&UInt(length).encode());
    chunk.extend_from_slice(&body);
}

fn split_op<'a>(rest: &mut &'a [u8]) -> Result<(bool, &'a [u8])> {
    let cut = || undecodable("a chunk ends inside an operation");
    let mut read = Copying(rest);
    let length = UInt::<u64>::read(&mut read).map_err(|_| cut())?.0;
    let (body, after) = usize::try_from(length >> 1)
        .ok()
        .and_then(|length| read.0.split_at_checked(length))
        .ok_or_else(cut)?;
    *rest = after;
    Ok((length & 1 == 1, body))
}

fn key_of(row: &[u8]) -> Option<&[u8]> {
    let (length, rest) = row.split_first_chunk::<4>()?;
    rest.get(..u32::from_le_bytes(*length) as usize)
}

pub fn hashed_from_ops(
    node: Node,
    ops: &[Op],
    from: u64,
    peak: &impl Fn(Position<Family>) -> Option<Digest>,
) -> Result<Digest> {
    let missing = || merkle::Error::MissingNode(node.position);
    if node.last < from {
        return peak(node.position).ok_or_else(missing);
    }
    match node.halves() {
        None => {
            let op = ops.get((node.last - from) as usize).ok_or_else(missing)?;
            Ok(Tree::new().leaf_digest(node.position, &op.encode()))
        }
        Some((left, right)) => {
            let left = hashed_from_ops(left, ops, from, peak)?;
            let right = hashed_from_ops(right, ops, from, peak)?;
            Ok(Tree::new().node_digest(node.position, &left, &right))
        }
    }
}

#[cfg(test)]
mod tests;
