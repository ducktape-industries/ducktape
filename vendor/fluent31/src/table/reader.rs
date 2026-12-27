//! SSTable reader: an open reads nothing; the key range, then the index and
//! bloom, are read, verified and pinned the first time a read needs them; data
//! blocks go through the shared block cache, except those a rewrite reads.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use super::{
    read_block_verified, verified, verified_payload, BlockRef, Footer, TableStats, FOOTER_LEN,
};
use crate::block::{Block, BlockIter};
use crate::bloom;
use crate::cache::BlockCache;
use crate::coding::Reader;
use crate::error::{corrupt, Result};
use crate::io::{DbFile, ReadReq};
use crate::iter::InternalIterator;
use crate::types::{cmp_ikey, ikey_kind, ikey_seqno, ikey_ukey, make_seek_ikey, SeqNo, ValueKind};

/// The pinned block index, flat: one keys arena, one ends vector and one
/// block-ref vector instead of a heap `Vec<u8>` per entry. It lives for the
/// table's whole life with one entry per data block, so it must cost its key
/// bytes and nothing more — no per-entry allocator header or size-class
/// rounding, nothing to churn.
#[derive(Default)]
struct TableIndex {
    /// Concatenated last-ikeys, in index order.
    keys: Vec<u8>,
    /// `ends[i]` = exclusive end of entry i's key in `keys` (entry i starts at `ends[i-1]`).
    ends: Vec<u32>,
    blocks: Vec<BlockRef>,
}

impl TableIndex {
    fn len(&self) -> usize {
        self.blocks.len()
    }

    fn key(&self, i: usize) -> &[u8] {
        let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        &self.keys[start..self.ends[i] as usize]
    }

    fn block(&self, i: usize) -> BlockRef {
        self.blocks[i]
    }

    /// First entry whose key is `>= target` (the partition point of `< target`).
    fn lower_bound(&self, target: &[u8]) -> usize {
        let (mut lo, mut hi) = (0, self.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if cmp_ikey(self.key(mid), target) == std::cmp::Ordering::Less {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

fn index_of(payload: &[u8]) -> Result<TableIndex> {
    let mut index = TableIndex::default();
    let mut r = Reader::new(payload);
    while !r.is_empty() {
        let last_ikey = r.len_prefixed()?;
        if last_ikey.len() < crate::types::TRAILER_LEN {
            return Err(corrupt("index key shorter than trailer"));
        }
        let off = r.uvarint()?;
        let len = r.uvarint()?;
        index.keys.extend_from_slice(last_ikey);
        let end =
            u32::try_from(index.keys.len()).map_err(|_| corrupt("index keys exceed u32 arena"))?;
        index.ends.push(end);
        index.blocks.push(BlockRef {
            off,
            len: len as u32,
        });
    }
    if index.blocks.is_empty() {
        return Err(corrupt("table has no data blocks"));
    }
    index.keys.shrink_to_fit();
    Ok(index)
}

struct Pinned {
    index: TableIndex,
    filter: Vec<u8>,
}

struct Described {
    filter_at: BlockRef,
    index_at: BlockRef,
    stats: TableStats,
}

pub(crate) type Found = (ValueKind, SeqNo, Vec<u8>);

/// Where a table would hold a key's newest version: the entry to seek, and the block it is in.
struct Place {
    target: Vec<u8>,
    block: usize,
}

impl Place {
    fn found(&self, block: &Block, ukey: &[u8]) -> Result<Option<Found>> {
        let i = block.lower_bound(&self.target)?;
        if i >= block.count() {
            return Ok(None);
        }
        let (ik, repr) = block.entry(i)?;
        if ikey_ukey(ik) != ukey {
            return Ok(None);
        }
        Ok(Some((ikey_kind(ik)?, ikey_seqno(ik), repr.to_vec())))
    }
}

pub(crate) struct Table {
    pub id: u64,
    file: Arc<dyn DbFile>,
    cache: Arc<BlockCache>,
    described: OnceLock<Described>,
    pinned: OnceLock<Pinned>,
}

impl Table {
    pub fn new(file: Arc<dyn DbFile>, id: u64, cache: Arc<BlockCache>) -> Table {
        Table {
            id,
            file,
            cache,
            described: OnceLock::new(),
            pinned: OnceLock::new(),
        }
    }

    fn described(&self) -> Result<&Described> {
        if let Some(described) = self.described.get() {
            return Ok(described);
        }
        let file = self.file.as_ref();
        let flen = file.len()?;
        if flen < FOOTER_LEN as u64 {
            return Err(corrupt("table smaller than footer"));
        }
        let mut fbuf = vec![0u8; FOOTER_LEN];
        file.read_exact_at(flen - FOOTER_LEN as u64, &mut fbuf)?;
        let footer = Footer::decode(&fbuf)?;
        let stats = TableStats::decode(&read_block_verified(file, footer.stats)?)?;
        Ok(self.described.get_or_init(|| Described {
            filter_at: footer.filter,
            index_at: footer.index,
            stats,
        }))
    }

    pub fn stats(&self) -> Result<&TableStats> {
        Ok(&self.described()?.stats)
    }

    fn pinned(&self) -> Result<&Pinned> {
        if let Some(pinned) = self.pinned.get() {
            return Ok(pinned);
        }
        let described = self.described()?;
        let file = self.file.as_ref();
        let filter = read_block_verified(file, described.filter_at)?;
        let index = index_of(&read_block_verified(file, described.index_at)?)?;
        Ok(self.pinned.get_or_init(|| Pinned { index, filter }))
    }

    #[cfg(test)]
    pub fn has_read_its_filter(&self) -> bool {
        self.pinned.get().is_some()
    }

    #[allow(dead_code)] // debugging/inspection helper, kept intentionally
    pub fn block_count(&self) -> Result<usize> {
        Ok(self.pinned()?.index.len())
    }

    /// Raw byte range of the table file (replication chunk serving); `len`
    /// is clamped to the file end.
    pub fn read_chunk(&self, off: u64, len: usize) -> Result<Vec<u8>> {
        let flen = self.file.len()?;
        if off >= flen {
            return Err(corrupt(format!(
                "chunk offset {off} beyond table end {flen}"
            )));
        }
        let n = (len as u64).min(flen - off) as usize;
        let mut buf = vec![0u8; n];
        self.file.read_exact_at(off, &mut buf)?;
        Ok(buf)
    }

    /// The verified bytes of block `r`, through the shared cache: a miss reads
    /// the file and charges the cache under `(id, r.off)`.
    fn cached(&self, r: BlockRef) -> Result<Arc<Vec<u8>>> {
        if let Some(payload) = self.cache.get(self.id, r.off) {
            return Ok(payload);
        }
        let payload = Arc::new(read_block_verified(self.file.as_ref(), r)?);
        self.cache.insert(self.id, r.off, payload.clone());
        Ok(payload)
    }

    fn load_block(&self, idx: usize) -> Result<Arc<Block>> {
        let payload = self.cached(self.pinned()?.index.block(idx))?;
        Ok(Arc::new(Block::new(payload)?))
    }

    pub fn may_contain_ukey(&self, ukey: &[u8]) -> Result<bool> {
        let stats = self.stats()?;
        let outside_key_range = ukey < stats.min_ukey() || ukey > stats.max_ukey();
        if outside_key_range {
            return Ok(false);
        }
        Ok(bloom::may_contain(
            &self.pinned()?.filter,
            bloom::hash64(ukey),
        ))
    }

    /// Newest version of `ukey` with `seqno <= seq` in this table.
    pub fn get(&self, ukey: &[u8], seq: SeqNo) -> Result<Option<Found>> {
        match self.place(ukey, seq)? {
            Some(place) => place.found(&*self.load_block(place.block)?, ukey),
            None => Ok(None),
        }
    }

    pub fn get_many(&self, ukeys: &[&[u8]], seq: SeqNo) -> Result<Vec<Option<Found>>> {
        let places = ukeys
            .iter()
            .map(|ukey| self.place(ukey, seq))
            .collect::<Result<Vec<_>>>()?;
        let blocks =
            self.load_blocks(places.iter().flatten().map(|place| place.block).collect())?;
        places
            .iter()
            .zip(ukeys)
            .map(|(place, ukey)| match place {
                Some(place) => place.found(&blocks[&place.block], ukey),
                None => Ok(None),
            })
            .collect()
    }

    fn place(&self, ukey: &[u8], seq: SeqNo) -> Result<Option<Place>> {
        if !self.may_contain_ukey(ukey)? {
            return Ok(None);
        }
        let target = make_seek_ikey(ukey, seq);
        let index = &self.pinned()?.index;
        let block = index.lower_bound(&target);
        Ok((block < index.len()).then_some(Place { target, block }))
    }

    fn load_blocks(&self, wanted: BTreeSet<usize>) -> Result<BTreeMap<usize, Block>> {
        if wanted.is_empty() {
            return Ok(BTreeMap::new());
        }
        let index = &self.pinned()?.index;
        let mut payloads = BTreeMap::new();
        let mut missed = Vec::new();
        for at in wanted {
            let r = index.block(at);
            match self.cache.get(self.id, r.off) {
                Some(payload) => {
                    payloads.insert(at, payload);
                }
                None => missed.push((at, r)),
            }
        }
        let mut reads: Vec<ReadReq> = missed
            .iter()
            .map(|(_, r)| ReadReq {
                off: r.off,
                buf: vec![0u8; r.len as usize],
            })
            .collect();
        self.file.read_many(&mut reads)?;
        for ((at, r), read) in missed.into_iter().zip(reads) {
            let payload = Arc::new(verified(read.buf)?);
            self.cache.insert(self.id, r.off, payload.clone());
            payloads.insert(at, payload);
        }
        payloads
            .into_iter()
            .map(|(at, payload)| Ok((at, Block::new(payload)?)))
            .collect()
    }

    pub fn iter(self: &Arc<Self>, blocks: Blocks) -> TableIter {
        TableIter {
            t: self.clone(),
            blocks,
            idx: 0,
            bi: None,
        }
    }

    fn stretch_from(&self, idx: usize) -> Result<Stretch> {
        let index = &self.pinned()?.index;
        let first = index.block(idx);
        let end = (idx + 1..index.len())
            .map(|at| index.block(at).end())
            .take_while(|end| *end <= first.off + STRETCH_BYTES)
            .last()
            .unwrap_or(first.end());
        let mut stored = vec![0u8; (end - first.off) as usize];
        self.file.read_exact_at(first.off, &mut stored)?;
        Ok(Stretch {
            off: first.off,
            stored,
        })
    }
}

/// Where an iterator takes a table's blocks from.
pub(crate) enum Blocks {
    /// The shared cache, which keeps each block it had to read.
    Cached,
    /// The file, past the cache: a rewrite reads each block once.
    Rewritten(Stretch),
}

/// Blocks that lie next to each other in a table's file, read together.
#[derive(Default)]
pub(crate) struct Stretch {
    off: u64,
    stored: Vec<u8>,
}

const STRETCH_BYTES: u64 = 256 << 10;

impl Stretch {
    fn stored_block(&self, r: BlockRef) -> Option<&[u8]> {
        let from = r.off.checked_sub(self.off)? as usize;
        self.stored.get(from..from + r.len as usize)
    }
}

pub(crate) struct TableIter {
    t: Arc<Table>,
    blocks: Blocks,
    idx: usize,
    bi: Option<BlockIter>,
}

impl TableIter {
    fn load(&mut self, idx: usize) -> Result<()> {
        self.idx = idx;
        self.bi = Some(BlockIter::new(self.block(idx)?));
        Ok(())
    }

    fn block(&mut self, idx: usize) -> Result<Arc<Block>> {
        let stretch = match &mut self.blocks {
            Blocks::Cached => return self.t.load_block(idx),
            Blocks::Rewritten(stretch) => stretch,
        };
        let wanted = self.t.pinned()?.index.block(idx);
        if stretch.stored_block(wanted).is_none() {
            *stretch = self.t.stretch_from(idx)?;
        }
        let stored = stretch
            .stored_block(wanted)
            .ok_or_else(|| corrupt("block beyond the stretch read for it"))?;
        let payload = verified_payload(stored)?.into_owned();
        Ok(Arc::new(Block::new(Arc::new(payload))?))
    }

    fn invalidate(&mut self) {
        self.bi = None;
    }
}

impl InternalIterator for TableIter {
    fn seek_to_first(&mut self) -> Result<()> {
        self.load(0)?;
        self.bi.as_mut().unwrap().seek_to_first()
    }

    fn seek_to_last(&mut self) -> Result<()> {
        let last = self.t.pinned()?.index.len() - 1;
        self.load(last)?;
        self.bi.as_mut().unwrap().seek_to_last()
    }

    fn seek(&mut self, ikey: &[u8]) -> Result<()> {
        let blocks = self.t.pinned()?.index.len();
        let bi = self.t.pinned()?.index.lower_bound(ikey);
        if bi >= blocks {
            self.invalidate();
            return Ok(());
        }
        self.load(bi)?;
        self.bi.as_mut().unwrap().seek(ikey)?;
        // last_ikey(bi) >= ikey guarantees a hit, but stay robust:
        if !self.bi.as_ref().unwrap().valid() {
            if bi + 1 < blocks {
                self.load(bi + 1)?;
                self.bi.as_mut().unwrap().seek_to_first()?;
            } else {
                self.invalidate();
            }
        }
        Ok(())
    }

    fn seek_for_prev(&mut self, ikey: &[u8]) -> Result<()> {
        let blocks = self.t.pinned()?.index.len();
        let bi = self.t.pinned()?.index.lower_bound(ikey);
        if bi >= blocks {
            // every entry < ikey: last entry of the table
            return self.seek_to_last();
        }
        self.load(bi)?;
        self.bi.as_mut().unwrap().seek_for_prev(ikey)?;
        if !self.bi.as_ref().unwrap().valid() {
            // every entry in this block > ikey; previous block (if any) is
            // entirely <= ikey.
            if bi == 0 {
                self.invalidate();
            } else {
                self.load(bi - 1)?;
                self.bi.as_mut().unwrap().seek_to_last()?;
            }
        }
        Ok(())
    }

    fn valid(&self) -> bool {
        self.bi.as_ref().is_some_and(|b| b.valid())
    }

    fn next(&mut self) -> Result<()> {
        let bi = self.bi.as_mut().expect("valid");
        bi.next()?;
        if !bi.valid() {
            if self.idx + 1 < self.t.pinned()?.index.len() {
                let idx = self.idx + 1;
                self.load(idx)?;
                self.bi.as_mut().unwrap().seek_to_first()?;
            } else {
                self.invalidate();
            }
        }
        Ok(())
    }

    fn prev(&mut self) -> Result<()> {
        let bi = self.bi.as_mut().expect("valid");
        bi.prev()?;
        if !bi.valid() {
            if self.idx > 0 {
                let idx = self.idx - 1;
                self.load(idx)?;
                self.bi.as_mut().unwrap().seek_to_last()?;
            } else {
                self.invalidate();
            }
        }
        Ok(())
    }

    fn ikey(&self) -> &[u8] {
        self.bi.as_ref().expect("valid").ikey()
    }

    fn value(&self) -> &[u8] {
        self.bi.as_ref().expect("valid").value()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Compression, IoBackend};
    use crate::io::backend;
    use crate::table::{TableBuilder, FORMAT, FORMAT_COMPRESSED};
    use crate::types::{encode_inline, make_ikey, MAX_SEQNO};

    fn build_table_sized(
        entries: &[(&[u8], u64, ValueKind, &[u8])],
        block_size: usize,
        compression: Compression,
    ) -> (tempfile::TempDir, Arc<Table>, u64) {
        let dir = tempfile::tempdir().unwrap();
        let (io, _) = backend(IoBackend::Std).unwrap();
        let path = dir.path().join("t");
        let f = io.create_new(&path).unwrap();
        let mut b = TableBuilder::new(f, block_size, 10, compression);
        for (k, s, kind, v) in entries {
            let repr = if *kind == ValueKind::Put {
                encode_inline(v)
            } else {
                Vec::new()
            };
            b.add(&make_ikey(k, *s, *kind), &repr).unwrap();
        }
        let (stats, size) = b.finish().unwrap();
        assert_eq!(stats.entries as usize, entries.len());
        let f = io.open_read(&path).unwrap();
        let cache = Arc::new(BlockCache::new(1 << 20));
        let t = Arc::new(Table::new(f, 1, cache));
        (dir, t, size)
    }

    fn build_table(
        entries: &[(&[u8], u64, ValueKind, &[u8])],
        block_size: usize,
    ) -> (tempfile::TempDir, Arc<Table>) {
        let (dir, t, _) = build_table_sized(entries, block_size, Compression::None);
        (dir, t)
    }

    fn footer_format(t: &Table) -> u32 {
        let flen = t.file.len().unwrap();
        let mut fbuf = vec![0u8; FOOTER_LEN];
        t.file
            .read_exact_at(flen - FOOTER_LEN as u64, &mut fbuf)
            .unwrap();
        Footer::decode(&fbuf).unwrap().format
    }

    fn many() -> Vec<(Vec<u8>, u64, ValueKind, Vec<u8>)> {
        (0..500u32)
            .map(|i| {
                (
                    format!("key{i:05}").into_bytes(),
                    (i as u64) + 1,
                    if i % 7 == 0 {
                        ValueKind::Delete
                    } else {
                        ValueKind::Put
                    },
                    format!("value-{i}").into_bytes(),
                )
            })
            .collect()
    }

    #[test]
    fn an_open_reads_nothing_and_each_part_is_read_when_first_needed() {
        let data = many();
        let refs: Vec<(&[u8], u64, ValueKind, &[u8])> = data
            .iter()
            .map(|(k, s, kind, v)| (k.as_slice(), *s, *kind, v.as_slice()))
            .collect();
        let (_dir, t) = build_table(&refs, 256);
        assert!(t.described.get().is_none(), "an open reads no key range");
        assert!(!t.may_contain_ukey(b"zzz").unwrap());
        assert!(t.described.get().is_some(), "a lookup reads the key range");
        assert!(t.pinned.get().is_none(), "a range miss pins nothing");
        assert_eq!(t.stats().unwrap().min_ukey(), b"key00000".as_slice());
        assert!(t.get(b"key00001", MAX_SEQNO).unwrap().is_some());
        assert!(t.pinned.get().is_some(), "the first read pins them");
    }

    #[test]
    fn build_open_get_small_blocks() {
        let data = many();
        let refs: Vec<(&[u8], u64, ValueKind, &[u8])> = data
            .iter()
            .map(|(k, s, kind, v)| (k.as_slice(), *s, *kind, v.as_slice()))
            .collect();
        // tiny blocks to force many of them
        let (_dir, t) = build_table(&refs, 256);
        assert!(t.block_count().unwrap() > 10);

        for (k, s, kind, v) in &data {
            let got = t.get(k, MAX_SEQNO).unwrap().unwrap();
            assert_eq!(got.0, *kind);
            assert_eq!(got.1, *s);
            if *kind == ValueKind::Put {
                assert_eq!(got.2, encode_inline(v));
            }
        }
        assert!(t.get(b"key99999x", MAX_SEQNO).unwrap().is_none());
        // seq-bounded lookup: nothing visible below the entry's seqno
        assert!(t.get(b"key00010", 5).unwrap().is_none());
    }

    fn entries(mut it: TableIter) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut out = Vec::new();
        it.seek_to_first().unwrap();
        while it.valid() {
            out.push((it.ikey().to_vec(), it.value().to_vec()));
            it.next().unwrap();
        }
        out
    }

    #[test]
    fn a_rewrite_reads_every_entry_of_several_stretches_and_asks_the_cache_for_none() {
        let keys: Vec<Vec<u8>> = (0..9_000u64)
            .map(|n| format!("key{n:06}").into_bytes())
            .collect();
        let values: Vec<Vec<u8>> = (0..9_000u64)
            .map(|n| {
                n.wrapping_mul(0x9e37_79b9_7f4a_7c15)
                    .to_le_bytes()
                    .repeat(12)
            })
            .collect();
        let refs: Vec<(&[u8], u64, ValueKind, &[u8])> = keys
            .iter()
            .zip(&values)
            .map(|(k, v)| (k.as_slice(), 1, ValueKind::Put, v.as_slice()))
            .collect();
        for compression in [Compression::None, Compression::Lz4] {
            let (_dir, t, size) = build_table_sized(&refs, 1 << 10, compression);
            assert!(size > 2 * STRETCH_BYTES || compression == Compression::Lz4);
            let read = entries(t.iter(Blocks::Rewritten(Stretch::default())));
            assert_eq!(t.cache.hit_rate(), (0, 0));
            assert_eq!(read.len(), refs.len());
            assert_eq!(read, entries(t.iter(Blocks::Cached)));
        }
    }

    #[test]
    fn a_block_larger_than_a_stretch_is_read_whole() {
        let value = vec![7u8; 2 * STRETCH_BYTES as usize];
        let refs: Vec<(&[u8], u64, ValueKind, &[u8])> = vec![
            (b"a", 1, ValueKind::Put, &value),
            (b"b", 1, ValueKind::Put, b"small"),
            (b"c", 1, ValueKind::Put, &value),
        ];
        let (_dir, t) = build_table(&refs, 256);
        let read = entries(t.iter(Blocks::Rewritten(Stretch::default())));
        assert_eq!(read, entries(t.iter(Blocks::Cached)));
        assert_eq!(read.len(), 3);
    }

    #[test]
    fn table_iter_forward_reverse_and_seeks() {
        let data = many();
        let refs: Vec<(&[u8], u64, ValueKind, &[u8])> = data
            .iter()
            .map(|(k, s, kind, v)| (k.as_slice(), *s, *kind, v.as_slice()))
            .collect();
        let (_dir, t) = build_table(&refs, 256);

        let mut it = t.iter(Blocks::Cached);
        it.seek_to_first().unwrap();
        let mut n = 0;
        let mut prev: Option<Vec<u8>> = None;
        while it.valid() {
            let k = it.ikey().to_vec();
            if let Some(p) = &prev {
                assert_eq!(cmp_ikey(p, &k), std::cmp::Ordering::Less);
            }
            prev = Some(k);
            n += 1;
            it.next().unwrap();
        }
        assert_eq!(n, 500);

        it.seek_to_last().unwrap();
        let mut m = 0;
        while it.valid() {
            m += 1;
            it.prev().unwrap();
        }
        assert_eq!(m, 500);

        // seek to a mid key
        it.seek(&make_seek_ikey(b"key00250", MAX_SEQNO)).unwrap();
        assert!(it.valid());
        assert_eq!(ikey_ukey(it.ikey()), b"key00250");

        // seek_for_prev between keys
        it.seek_for_prev(&make_seek_ikey(b"key00250a", MAX_SEQNO))
            .unwrap();
        assert!(it.valid());
        assert_eq!(ikey_ukey(it.ikey()), b"key00250");

        // seek beyond the end / before the start
        it.seek(&make_seek_ikey(b"zzz", MAX_SEQNO)).unwrap();
        assert!(!it.valid());
        it.seek_for_prev(&make_seek_ikey(b"aaa", MAX_SEQNO))
            .unwrap();
        assert!(!it.valid());
    }

    #[test]
    fn bloom_filters_absent_keys() {
        let refs: Vec<(&[u8], u64, ValueKind, &[u8])> = vec![(b"only", 1, ValueKind::Put, b"v")];
        let (_dir, t) = build_table(&refs, 4096);
        assert!(t.may_contain_ukey(b"only").unwrap());
        assert!(!t.may_contain_ukey(b"absent").unwrap());
    }

    #[test]
    fn a_filter_probe_answers_from_the_table_without_touching_a_flooded_block_cache() {
        let data = many();
        let refs: Vec<(&[u8], u64, ValueKind, &[u8])> = data
            .iter()
            .map(|(k, s, kind, v)| (k.as_slice(), *s, *kind, v.as_slice()))
            .collect();
        let (_dir, t) = build_table(&refs, 256);
        for i in 0..2048u64 {
            t.cache.insert(u64::MAX, i, Arc::new(vec![0u8; 8 << 10]));
        }
        let cache_lookups_before_the_probes = t.cache.hit_rate();
        for (key, _, _, _) in &data {
            assert!(t.may_contain_ukey(key).unwrap());
        }
        assert!(!t.may_contain_ukey(b"nope-not-here").unwrap());
        assert_eq!(t.cache.hit_rate(), cache_lookups_before_the_probes);
    }

    /// Lz4 tables round-trip every read path, shrink the file, and carry the
    /// bumped format version.
    #[test]
    fn lz4_round_trip_and_shrinks() {
        let data = many();
        let refs: Vec<(&[u8], u64, ValueKind, &[u8])> = data
            .iter()
            .map(|(k, s, kind, v)| (k.as_slice(), *s, *kind, v.as_slice()))
            .collect();
        let (_d1, plain, plain_size) = build_table_sized(&refs, 256, Compression::None);
        let (_d2, lz4, lz4_size) = build_table_sized(&refs, 256, Compression::Lz4);
        assert!(
            lz4_size < plain_size,
            "lz4 table ({lz4_size}) not smaller than raw ({plain_size})"
        );
        assert_eq!(footer_format(&plain), FORMAT);
        assert_eq!(footer_format(&lz4), FORMAT_COMPRESSED);

        for (k, s, kind, v) in &data {
            let got = lz4.get(k, MAX_SEQNO).unwrap().unwrap();
            assert_eq!(got.0, *kind);
            assert_eq!(got.1, *s);
            if *kind == ValueKind::Put {
                assert_eq!(got.2, encode_inline(v));
            }
        }
        assert!(lz4.get(b"key99999x", MAX_SEQNO).unwrap().is_none());

        let mut it = lz4.iter(Blocks::Cached);
        it.seek_to_first().unwrap();
        let mut n = 0;
        while it.valid() {
            n += 1;
            it.next().unwrap();
        }
        assert_eq!(n, 500);
    }

    /// A table written with compression enabled but where no block shrinks
    /// stays format 1 — readable by binaries that predate compression.
    #[test]
    fn incompressible_lz4_table_stays_format_1() {
        let refs: Vec<(&[u8], u64, ValueKind, &[u8])> = vec![(b"only", 1, ValueKind::Put, b"v")];
        let (_dir, t, _) = build_table_sized(&refs, 4096, Compression::Lz4);
        assert_eq!(footer_format(&t), FORMAT);
        let got = t.get(b"only", MAX_SEQNO).unwrap().unwrap();
        assert_eq!(got.2, encode_inline(b"v"));
    }
}
