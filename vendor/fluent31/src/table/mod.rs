//! Sorted-run table files.
//!
//! Layout: `[data block]* [filter block] [index block] [stats block] [footer]`
//! Every block carries a trailer `[compression u8][crc32c u32]` where the
//! CRC covers payload + compression byte (0 = raw, 1 = lz4 with the
//! uncompressed size prepended). The footer is fixed-width:
//!
//! `[filter_off u64][filter_len u32][index_off u64][index_len u32]
//!  [stats_off u64][stats_len u32][format u32][magic u64]` (48 bytes)

pub(crate) mod builder;
pub(crate) mod reader;

pub(crate) use builder::TableBuilder;
pub(crate) use reader::{Blocks, Found, Stretch, Table, TableIter};

use std::borrow::Cow;

use crate::coding::{crc32, Reader};
use crate::error::{corrupt, Result};
use crate::io::DbFile;
use crate::vlog::VlogReach;

pub(crate) const MAGIC: u64 = 0xf115_e731_ab1e_0001;
/// Base format: every block stored raw (codec byte 0).
pub(crate) const FORMAT: u32 = 1;
/// At least one block is lz4-compressed (codec byte 1). Written only when a
/// table actually contains a compressed block, so stores that never enable
/// compression stay readable by format-1 binaries.
pub(crate) const FORMAT_COMPRESSED: u32 = 2;
pub(crate) const FOOTER_LEN: usize = 48;
pub(crate) const BLOCK_TRAILER_LEN: usize = 5;

/// Block codec bytes (the trailer's `compression u8`).
pub(crate) const CODEC_NONE: u8 = 0;
pub(crate) const CODEC_LZ4: u8 = 1;

#[derive(Debug, Clone, Copy)]
pub(crate) struct BlockRef {
    pub off: u64,
    /// Stored length including the 5-byte trailer.
    pub len: u32,
}

impl BlockRef {
    pub fn end(self) -> u64 {
        self.off + u64::from(self.len)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Footer {
    pub filter: BlockRef,
    pub index: BlockRef,
    pub stats: BlockRef,
    pub format: u32,
}

impl Footer {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(FOOTER_LEN);
        out.extend_from_slice(&self.filter.off.to_le_bytes());
        out.extend_from_slice(&self.filter.len.to_le_bytes());
        out.extend_from_slice(&self.index.off.to_le_bytes());
        out.extend_from_slice(&self.index.len.to_le_bytes());
        out.extend_from_slice(&self.stats.off.to_le_bytes());
        out.extend_from_slice(&self.stats.len.to_le_bytes());
        out.extend_from_slice(&self.format.to_le_bytes());
        out.extend_from_slice(&MAGIC.to_le_bytes());
        debug_assert_eq!(out.len(), FOOTER_LEN);
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Footer> {
        let mut r = Reader::new(buf);
        let filter = BlockRef {
            off: r.u64()?,
            len: r.u32()?,
        };
        let index = BlockRef {
            off: r.u64()?,
            len: r.u32()?,
        };
        let stats = BlockRef {
            off: r.u64()?,
            len: r.u32()?,
        };
        let format = r.u32()?;
        let magic = r.u64()?;
        if magic != MAGIC {
            return Err(corrupt("bad table magic"));
        }
        if !(FORMAT..=FORMAT_COMPRESSED).contains(&format) {
            return Err(corrupt(format!("unsupported table format {format}")));
        }
        Ok(Footer {
            filter,
            index,
            stats,
            format,
        })
    }
}

/// Read a block (payload without trailer, decompressed) directly from the
/// file, verifying its CRC.
pub(crate) fn read_block_verified(file: &dyn DbFile, r: BlockRef) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; r.len as usize];
    file.read_exact_at(r.off, &mut buf)?;
    verified(buf)
}

pub(crate) fn verified(mut buf: Vec<u8>) -> Result<Vec<u8>> {
    let raw_len = match verified_payload(&buf)? {
        Cow::Owned(unpacked) => return Ok(unpacked),
        Cow::Borrowed(raw) => raw.len(),
    };
    buf.truncate(raw_len);
    Ok(buf)
}

pub(crate) fn verified_payload(buf: &[u8]) -> Result<Cow<'_, [u8]>> {
    if buf.len() < BLOCK_TRAILER_LEN {
        return Err(corrupt("block shorter than trailer"));
    }
    let payload_end = buf.len() - 4;
    let stored_crc = u32::from_le_bytes(buf[payload_end..].try_into().unwrap());
    if crc32(&buf[..payload_end]) != stored_crc {
        return Err(corrupt("block crc mismatch"));
    }
    match buf[payload_end - 1] {
        CODEC_NONE => Ok(Cow::Borrowed(&buf[..payload_end - 1])),
        CODEC_LZ4 => lz4_flex::block::decompress_size_prepended(&buf[..payload_end - 1])
            .map(Cow::Owned)
            .map_err(|e| corrupt(format!("lz4 block decode: {e}"))),
        codec => Err(corrupt(format!("unsupported compression {codec}"))),
    }
}

/// Per-table statistics persisted in the stats block.
#[derive(Debug, Clone, Default)]
pub(crate) struct TableStats {
    pub entries: u64,
    pub tombstones: u64,
    pub min_seq: u64,
    pub max_seq: u64,
    pub first_ikey: Vec<u8>,
    pub last_ikey: Vec<u8>,
    pub vlog_reach: Option<VlogReach>,
}

impl TableStats {
    pub fn encode(&self) -> Vec<u8> {
        use crate::coding::{put_len_prefixed, put_u64};
        let mut out = Vec::new();
        put_u64(&mut out, self.entries);
        put_u64(&mut out, self.tombstones);
        put_u64(&mut out, self.min_seq);
        put_u64(&mut out, self.max_seq);
        put_len_prefixed(&mut out, &self.first_ikey);
        put_len_prefixed(&mut out, &self.last_ikey);
        if let Some(reach) = &self.vlog_reach {
            reach.encode_into(&mut out);
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<TableStats> {
        let mut r = Reader::new(buf);
        let mut stats = TableStats {
            entries: r.u64()?,
            tombstones: r.u64()?,
            min_seq: r.u64()?,
            max_seq: r.u64()?,
            first_ikey: r.len_prefixed()?.to_vec(),
            last_ikey: r.len_prefixed()?.to_vec(),
            vlog_reach: None,
        };
        if !r.is_empty() {
            stats.vlog_reach = Some(VlogReach::decode(&mut r)?);
        }
        if stats.first_ikey.len() < crate::types::TRAILER_LEN
            || stats.last_ikey.len() < crate::types::TRAILER_LEN
        {
            return Err(corrupt("stats keys shorter than trailer"));
        }
        Ok(stats)
    }

    pub fn may_point_at_or_behind(&self, file: u64, offset: u64) -> bool {
        self.vlog_reach
            .as_ref()
            .is_none_or(|reach| reach.is_at_or_behind(file, offset))
    }

    pub fn min_ukey(&self) -> &[u8] {
        crate::types::ikey_ukey(&self.first_ikey)
    }

    pub fn max_ukey(&self) -> &[u8] {
        crate::types::ikey_ukey(&self.last_ikey)
    }
}

#[cfg(test)]
mod stats_tests {
    use super::*;
    use crate::types::{make_ikey, ValueKind, ValuePtr};

    fn stats(vlog_reach: Option<VlogReach>) -> TableStats {
        TableStats {
            entries: 2,
            tombstones: 1,
            min_seq: 3,
            max_seq: 9,
            first_ikey: make_ikey(b"a", 3, ValueKind::Put),
            last_ikey: make_ikey(b"b", 9, ValueKind::Delete),
            vlog_reach,
        }
    }

    fn reach(values: &[(u64, u64)]) -> VlogReach {
        let mut reach = VlogReach::default();
        for &(file, offset) in values {
            reach.include(&ValuePtr {
                file,
                offset,
                len: 10,
            });
        }
        reach
    }

    #[test]
    fn a_table_says_how_far_its_pointers_go_into_each_file() {
        let written = stats(Some(reach(&[(7, 300), (7, 900), (7, 500), (8, 0)])));
        let read = TableStats::decode(&written.encode()).unwrap();
        assert_eq!(read.vlog_reach, written.vlog_reach);
        assert!(read.may_point_at_or_behind(7, 900));
        assert!(!read.may_point_at_or_behind(7, 901));
        assert!(read.may_point_at_or_behind(8, 0));
        assert!(!read.may_point_at_or_behind(9, 0));
    }

    #[test]
    fn a_table_with_no_pointers_says_so() {
        let read = TableStats::decode(&stats(Some(reach(&[]))).encode()).unwrap();
        assert!(!read.may_point_at_or_behind(7, 0));
    }

    #[test]
    fn a_table_that_does_not_say_may_point_anywhere() {
        let read = TableStats::decode(&stats(None).encode()).unwrap();
        assert_eq!(read.vlog_reach, None);
        assert!(read.may_point_at_or_behind(7, u64::MAX));
    }

    #[test]
    fn what_a_table_says_of_its_pointers_follows_the_fields_older_builds_read() {
        let older = stats(None).encode();
        let newer = stats(Some(reach(&[(7, 300)]))).encode();
        assert!(newer.len() > older.len());
        assert_eq!(newer[..older.len()], older);
    }
}
