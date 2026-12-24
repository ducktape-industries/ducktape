// The log small blobs live in: numbered append-only segment files in two streams, the records blocks
// put and tombstones naming the put a removal killed, and the copies a tidy round writes beside them,
// with the index the records rebuild at open and the bookkeeping that says when to compact a segment.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, BufReader, Read, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use abi::BlobId;
use borsh::{BorshDeserialize, BorshSerialize};

use super::rows::Shared;
use super::{
    Decoded, Error, Piece, Result, Usage, framed_len, gone, landing, not_kept, read_at, stored,
    synced, synced_dir, unreadable, verified, window, write_at,
};
use crate::parse;

mod log;

pub(super) use log::{Flush, Left, Log, ROW_LACKED, ROW_LACKS_LISTED};

const APPLIED: [u8; 8] = *b"dtblobs1";
const COPIED: [u8; 8] = *b"dtblobc1";
const MARKED: u64 = APPLIED.len() as u64;
const LEGACY: Origin = Origin { segment: 0, at: 0 };
/// The file naming the blobs a removal found still serving as a delta's base: each line `+name`
/// or `-name`, replayed at open. Losing it only keeps a base's bytes longer than needed.
const DOOMED: &str = "doomed";

#[derive(BorshSerialize, BorshDeserialize)]
enum Head {
    Blob {
        id: BlobId,
        kind: String,
        len: u64,
        encoded: u64,
        crc: u32,
    },
    Tomb {
        id: BlobId,
        segment: u64,
        at: u64,
    },
    Copy {
        id: BlobId,
        kind: String,
        len: u64,
        encoded: u64,
        crc: u32,
        origin_segment: u64,
        origin_at: u64,
    },
    Framed {
        id: BlobId,
        kind: String,
        len: u64,
        encoded: u64,
        crc: u32,
        frame: u64,
        frames: Vec<Frame>,
    },
    FramedCopy {
        id: BlobId,
        kind: String,
        len: u64,
        encoded: u64,
        crc: u32,
        frame: u64,
        frames: Vec<Frame>,
        origin_segment: u64,
        origin_at: u64,
    },
    /// A copy whose body is the blob's frame compressed against `base`'s frame as a zstd
    /// raw-content dictionary: the tidy pass that packs writes it, never a block's put.
    DeltaCopy {
        id: BlobId,
        kind: String,
        len: u64,
        encoded: u64,
        crc: u32,
        base: BlobId,
        origin_segment: u64,
        origin_at: u64,
    },
}

#[derive(Clone, Copy, BorshSerialize, BorshDeserialize)]
struct Frame {
    encoded: u64,
    crc: u32,
}

struct Encoded {
    frame: u64,
    frames: Vec<Frame>,
    body: Vec<u8>,
    crc: u32,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, BorshSerialize, BorshDeserialize,
)]
pub(super) struct Origin {
    segment: u64,
    at: u64,
}

type Put = (BlobId, Origin);

#[cfg(test)]
pub(super) struct Indexed {
    pub(super) tombs: usize,
    pub(super) targets: usize,
    pub(super) disagreements: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stream {
    Applied,
    Copied,
}

pub(super) struct Record {
    id: BlobId,
    kind: String,
    len: u64,
    head: u32,
    encoded: u64,
    crc: u32,
    frame: u64,
    bytes: Vec<u8>,
}

pub(super) fn record(id: BlobId, framed: &[u8], frame: u64) -> Result<Record> {
    encoded(id, framed, None, frame)
}

pub(super) fn legacy_record(id: BlobId, framed: &[u8], frame: u64) -> Result<Record> {
    encoded(id, framed, Some(LEGACY), frame)
}

fn encoded(id: BlobId, framed: &[u8], origin: Option<Origin>, frame: u64) -> Result<Record> {
    let (header, _) =
        parse(framed).ok_or_else(|| Error::Corrupt(id, "the frame does not parse".into()))?;
    let Encoded {
        frame,
        frames,
        body,
        crc,
    } = encode(framed, frame)?;
    let kind = header.kind.clone();
    let encoded = body.len() as u64;
    let head = match origin {
        None => Head::Framed {
            id,
            kind,
            len: header.len,
            encoded,
            crc,
            frame,
            frames,
        },
        Some(origin) => Head::FramedCopy {
            id,
            kind,
            len: header.len,
            encoded,
            crc,
            frame,
            frames,
            origin_segment: origin.segment,
            origin_at: origin.at,
        },
    };
    let head = borsh::to_vec(&head)?;
    Ok(Record {
        id,
        kind: header.kind,
        len: header.len,
        head: head.len() as u32,
        encoded,
        crc,
        frame,
        bytes: laid(&head, &body),
    })
}

fn encode(framed: &[u8], frame: u64) -> Result<Encoded> {
    let mut body = Vec::new();
    let mut frames = Vec::new();
    for piece in framed.chunks(frame as usize) {
        let encoded = zstd::bulk::compress(piece, zstd::DEFAULT_COMPRESSION_LEVEL)?;
        frames.push(Frame {
            encoded: encoded.len() as u64,
            crc: crc32fast::hash(piece),
        });
        body.extend_from_slice(&encoded);
    }
    let crc = crc32fast::hash(&body);
    Ok(Encoded {
        frame,
        frames,
        body,
        crc,
    })
}

fn reframed(id: &BlobId, kind: &str, logged: &Logged, body: &[u8], frame: u64) -> Result<Encoded> {
    let framed = verified(id, inflated_whole(id, kind, logged, body)?)?;
    encode(&framed, frame)
}

fn laid(head: &[u8], body: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(8 + head.len() + body.len());
    bytes.extend_from_slice(&(head.len() as u32).to_le_bytes());
    bytes.extend_from_slice(head);
    let crc = crc32fast::hash(&bytes);
    bytes.extend_from_slice(&crc.to_le_bytes());
    bytes.extend_from_slice(body);
    bytes
}

fn tomb((id, origin): &Put) -> Result<Vec<u8>> {
    let head = borsh::to_vec(&Head::Tomb {
        id: *id,
        segment: origin.segment,
        at: origin.at,
    })?;
    Ok(laid(&head, &[]))
}

pub(super) fn framed(
    file: &fs::File,
    id: &BlobId,
    logged: &Logged,
    kind: &str,
    once: bool,
) -> Result<Vec<u8>> {
    let mut body = vec![0u8; logged.encoded as usize];
    stored(id, read_at(file, &mut body, logged.body()))?;
    if once {
        not_kept(file, logged.body(), logged.encoded)?;
    }
    let intact = crc32fast::hash(&body) == logged.crc;
    if !intact {
        return Err(Error::Corrupt(
            *id,
            "its record's checksum disagrees with the bytes on disk".into(),
        ));
    }
    match logged.frame {
        0 => inflated_whole(id, kind, logged, &body),
        _ => inflated_frames(file, id, logged, kind, &body),
    }
}

pub(super) fn range(
    file: &fs::File,
    id: &BlobId,
    logged: &Logged,
    kind: &str,
    offset: u64,
    want: u64,
    kept: &Decoded,
) -> Result<Vec<u8>> {
    let whole = framed_len(kind, logged.len);
    let head = whole - logged.len;
    let (start, end) = window(logged.len, offset, want);
    let (from, to) = (head + start, head + end);
    let unframed = logged.frame == 0;
    if unframed {
        let framed = kept.piece(id, Piece::Whole, || framed(file, id, logged, kind, false))?;
        return Ok(framed[from as usize..to as usize].to_vec());
    }
    let frames = frames_of(file, id, logged, kind)?;
    let mut bytes = Vec::with_capacity((to - from) as usize);
    let mut at = logged.body();
    for (n, frame) in frames.iter().enumerate() {
        let lo = n as u64 * logged.frame;
        let hi = (lo + logged.frame).min(whole);
        let touched = lo < to && from < hi;
        if touched {
            let piece = Piece::Frame {
                size: logged.frame,
                n: n as u64,
            };
            let decoded = kept.piece(id, piece, || {
                let mut encoded = vec![0u8; frame.encoded as usize];
                stored(id, read_at(file, &mut encoded, at))?;
                inflated_frame(id, n, &encoded, hi - lo, frame.crc)
            })?;
            let (first, last) = (from.max(lo) - lo, to.min(hi) - lo);
            bytes.extend_from_slice(&decoded[first as usize..last as usize]);
        }
        at += frame.encoded;
    }
    Ok(bytes)
}

fn inflated_whole(id: &BlobId, kind: &str, logged: &Logged, body: &[u8]) -> Result<Vec<u8>> {
    let framed = zstd::bulk::decompress(body, framed_len(kind, logged.len) as usize)
        .map_err(|error| Error::Corrupt(*id, format!("its record does not decode: {error}")))?;
    super::inflated(framed.len());
    Ok(framed)
}

/// The encoded body of a delta record, checked against its checksum.
pub(super) fn delta_body(file: &fs::File, id: &BlobId, logged: &Logged) -> Result<Vec<u8>> {
    let mut body = vec![0u8; logged.encoded as usize];
    stored(id, read_at(file, &mut body, logged.body()))?;
    let intact = crc32fast::hash(&body) == logged.crc;
    if !intact {
        return Err(Error::Corrupt(
            *id,
            "its record's checksum disagrees with the bytes on disk".into(),
        ));
    }
    Ok(body)
}

fn window_log(len: usize) -> u32 {
    let bits = usize::BITS - len.max(1 << 10).saturating_sub(1).leading_zeros();
    bits.clamp(10, WINDOW_LOG_MAX)
}

const WINDOW_LOG_MAX: u32 = 27;

/// `framed` compressed with `base` as a zstd raw-content dictionary, its window wide enough to
/// reach all of `base`.
pub(super) fn delta(framed: &[u8], base: &[u8], level: i32) -> Result<Vec<u8>> {
    let mut compressor = zstd::bulk::Compressor::with_dictionary(level, base)?;
    let window = window_log(base.len() + framed.len());
    compressor.set_parameter(zstd::stream::raw::CParameter::WindowLog(window))?;
    Ok(compressor.compress(framed)?)
}

/// The frame a delta record holds, given its base's frame.
pub(super) fn undelta(
    id: &BlobId,
    kind: &str,
    logged: &Logged,
    body: &[u8],
    base: &[u8],
) -> Result<Vec<u8>> {
    let corrupt =
        |error: io::Error| Error::Corrupt(*id, format!("its delta does not decode: {error}"));
    let mut decompressor = zstd::bulk::Decompressor::with_dictionary(base).map_err(corrupt)?;
    decompressor
        .set_parameter(zstd::stream::raw::DParameter::WindowLogMax(WINDOW_LOG_MAX))
        .map_err(corrupt)?;
    let framed = decompressor
        .decompress(body, framed_len(kind, logged.len) as usize)
        .map_err(corrupt)?;
    super::inflated(framed.len());
    Ok(framed)
}

fn inflated_frames(
    file: &fs::File,
    id: &BlobId,
    logged: &Logged,
    kind: &str,
    body: &[u8],
) -> Result<Vec<u8>> {
    let frames = frames_of(file, id, logged, kind)?;
    let whole = framed_len(kind, logged.len);
    let mut framed = Vec::with_capacity(whole as usize);
    let mut at = 0usize;
    for (n, frame) in frames.iter().enumerate() {
        let lo = n as u64 * logged.frame;
        let want = (whole - lo).min(logged.frame);
        let encoded = &body[at..at + frame.encoded as usize];
        framed.extend(inflated_frame(id, n, encoded, want, frame.crc)?);
        at += frame.encoded as usize;
    }
    Ok(framed)
}

fn inflated_frame(id: &BlobId, n: usize, encoded: &[u8], want: u64, crc: u32) -> Result<Vec<u8>> {
    let decoded = zstd::bulk::decompress(encoded, want as usize).map_err(|error| {
        Error::Corrupt(
            *id,
            format!("frame {n} of its record does not decode: {error}"),
        )
    })?;
    super::inflated(decoded.len());
    let intact = decoded.len() as u64 == want && crc32fast::hash(&decoded) == crc;
    if !intact {
        return Err(Error::Corrupt(
            *id,
            format!("frame {n} of its record disagrees with its checksum"),
        ));
    }
    Ok(decoded)
}

fn frames_of(file: &fs::File, id: &BlobId, logged: &Logged, kind: &str) -> Result<Vec<Frame>> {
    let corrupt = |why: &str| Error::Corrupt(*id, format!("its record's frame index {why}"));
    let laid = 4 + logged.head as usize;
    let mut bytes = vec![0u8; laid + 4];
    stored(id, read_at(file, &mut bytes, logged.at))?;
    let crc = u32::from_le_bytes([
        bytes[laid],
        bytes[laid + 1],
        bytes[laid + 2],
        bytes[laid + 3],
    ]);
    let intact = crc32fast::hash(&bytes[..laid]) == crc;
    if !intact {
        return Err(corrupt("disagrees with its checksum"));
    }
    let frames = match borsh::from_slice::<Head>(&bytes[4..laid]) {
        Ok(Head::Framed { frames, .. } | Head::FramedCopy { frames, .. }) => frames,
        _ => return Err(corrupt("does not decode")),
    };
    let whole = framed_len(kind, logged.len);
    let counted = frames.len() as u64 == whole.div_ceil(logged.frame);
    let sized = frames.iter().map(|frame| frame.encoded).sum::<u64>() == logged.encoded;
    let covers = counted && sized;
    if !covers {
        return Err(corrupt("does not cover the blob"));
    }
    Ok(frames)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub(super) struct Logged {
    segment: u64,
    at: u64,
    head: u32,
    encoded: u64,
    crc: u32,
    kind: u32,
    len: u64,
    frame: u64,
    origin: Origin,
    base: Option<BlobId>,
}

impl Logged {
    pub(super) fn segment(&self) -> u64 {
        self.segment
    }

    /// The bytes its body takes on disk.
    pub(super) fn encoded(&self) -> u64 {
        self.encoded
    }

    pub(super) fn len(&self) -> u64 {
        self.len
    }

    /// The blob this record's body is a delta against, or none for a whole record.
    pub(super) fn base(&self) -> Option<BlobId> {
        self.base
    }

    fn size(&self) -> u64 {
        8 + u64::from(self.head) + self.encoded
    }

    fn body(&self) -> u64 {
        self.at + 8 + u64::from(self.head)
    }

    /// A whole record of one zstd frame, which a tidy round reframes; a delta is never reframed.
    fn unframed(&self) -> bool {
        self.frame == 0 && self.base.is_none()
    }

    fn grows(&self) -> u64 {
        let blob = self.origin
            == Origin {
                segment: self.segment,
                at: self.at,
            };
        match blob {
            true => 2 * size_of::<u64>() as u64,
            false => 0,
        }
    }
}

/// What a read decodes of a chain: how many deltas, and the bytes of every blob in it.
#[derive(Default)]
pub(super) struct Rebuild {
    pub(super) depth: u32,
    pub(super) bytes: u64,
}

/// One record of a delta's base chain, as the lock that found the delta saw it.
#[derive(Clone)]
pub(super) struct Link {
    pub(super) id: BlobId,
    pub(super) file: Arc<fs::File>,
    pub(super) logged: Logged,
    pub(super) kind: String,
}

pub(super) enum Hit {
    Logged {
        file: Arc<fs::File>,
        logged: Logged,
        kind: String,
        /// For a delta, its bases from the nearest to the whole record, so a read rebuilds it from
        /// the files they lay in then even if a release takes them meanwhile.
        chain: Vec<Link>,
    },
    Framed,
}

#[derive(Clone, BorshSerialize, BorshDeserialize)]
struct Kept {
    segment: u64,
    at: u64,
    size: u64,
    targets: Vec<u64>,
}

pub(super) struct Plan {
    segment: u64,
    file: Arc<fs::File>,
    records: Vec<(BlobId, Logged, String)>,
    tombs: Vec<(Put, u64, u64)>,
    pub(super) bytes: u64,
    pub(super) drains: bool,
}

#[derive(Default)]
pub(super) struct Round {
    copies: Vec<Copied>,
    spoiled: Vec<(BlobId, Logged)>,
    sources: Vec<u64>,
}

/// What a round wrote beside what the index names, kept in the order it lies in the copy stream.
enum Copied {
    Record {
        id: BlobId,
        from: Logged,
        copy: Logged,
    },
    Tomb {
        put: Put,
        from: (u64, u64),
        to: (u64, u64),
        size: u64,
    },
    Moved {
        id: BlobId,
        kind: String,
        copy: Logged,
        path: PathBuf,
    },
}

impl Plan {
    /// Reads what a segment still holds and the index still needs, up to the budget, the log locked
    /// for one row at a time.
    pub(super) fn read<'a>(
        log: &impl Fn() -> RwLockReadGuard<'a, Log>,
        segment: u64,
        budget: u64,
        whole: u64,
    ) -> Result<Plan> {
        let mut plan = Plan {
            segment,
            file: log().file(segment)?,
            records: Vec::new(),
            tombs: Vec::new(),
            bytes: 0,
            drains: false,
        };
        let fits =
            |bytes: u64, size: u64| bytes + size <= budget || (bytes == 0 && budget == whole);
        let held = log().held_in(segment)?;
        for id in held {
            let record = log().record_in(segment, &id)?;
            let Some((logged, kind)) = record else {
                continue;
            };
            let copied = logged.size() + logged.grows();
            if !fits(plan.bytes, copied) {
                return Ok(plan);
            }
            plan.bytes += copied;
            plan.records.push((id, logged, kind));
        }
        let all_taken = plan.records.len() as u64 == log().records_in(segment)?;
        if !all_taken {
            return Ok(plan);
        }
        let tombs = log().tombs_in(segment)?;
        for put in tombs {
            let needed = log().needed_in(segment, &put)?;
            let Some((at, size)) = needed else {
                continue;
            };
            if !fits(plan.bytes, size) {
                return Ok(plan);
            }
            plan.bytes += size;
            plan.tombs.push((put, at, size));
        }
        plan.drains = true;
        Ok(plan)
    }

    pub(super) fn copy(self, copier: &mut Copier, round: &mut Round) -> Result<()> {
        round.sources.push(self.segment);
        for (id, logged, kind) in self.records {
            let mut body = vec![0u8; logged.encoded as usize];
            let read = stored(&id, read_at(&self.file, &mut body, logged.body()));
            let intact = match read {
                Ok(()) => crc32fast::hash(&body) == logged.crc,
                Err(Error::Corrupt(..)) => false,
                Err(error) => return Err(error),
            };
            if !intact {
                round.spoiled.push((id, logged));
                continue;
            }
            if let Some(base) = logged.base {
                let head = borsh::to_vec(&Head::DeltaCopy {
                    id,
                    kind,
                    len: logged.len,
                    encoded: logged.encoded,
                    crc: logged.crc,
                    base,
                    origin_segment: logged.origin.segment,
                    origin_at: logged.origin.at,
                })?;
                let (segment, at) = copier.append(&laid(&head, &body))?;
                let copy = Logged {
                    segment,
                    at,
                    head: head.len() as u32,
                    ..logged
                };
                let from = logged;
                round.copies.push(Copied::Record { id, from, copy });
                continue;
            }
            let carried = match logged.frame {
                0 => reframed(&id, &kind, &logged, &body, copier.frame),
                _ => frames_of(&self.file, &id, &logged, &kind).map(|frames| Encoded {
                    frame: logged.frame,
                    frames,
                    body,
                    crc: logged.crc,
                }),
            };
            let Encoded {
                frame,
                frames,
                body,
                crc,
            } = match carried {
                Ok(carried) => carried,
                Err(Error::Corrupt(..) | Error::Collision(_)) => {
                    round.spoiled.push((id, logged));
                    continue;
                }
                Err(error) => return Err(error),
            };
            let encoded = body.len() as u64;
            let head = borsh::to_vec(&Head::FramedCopy {
                id,
                kind,
                len: logged.len,
                encoded,
                crc,
                frame,
                frames,
                origin_segment: logged.origin.segment,
                origin_at: logged.origin.at,
            })?;
            let (segment, at) = copier.append(&laid(&head, &body))?;
            let copy = Logged {
                segment,
                at,
                head: head.len() as u32,
                encoded,
                crc,
                frame,
                ..logged
            };
            let from = logged;
            round.copies.push(Copied::Record { id, from, copy });
        }
        for (put, from, size) in self.tombs {
            let to = copier.append(&tomb(&put)?)?;
            let from = (self.segment, from);
            round.copies.push(Copied::Tomb {
                put,
                from,
                to,
                size,
            });
        }
        Ok(())
    }
}

pub(super) fn retire<'a>(log: &impl Fn() -> RwLockWriteGuard<'a, Log>, n: u64) -> Result<()> {
    let naming = log().naming(n)?;
    for row in naming {
        log().unname(n, row)?;
        landing();
    }
    log().retire(n)
}

impl Round {
    pub(super) fn spoiled(&mut self) -> Vec<(BlobId, Logged)> {
        std::mem::take(&mut self.spoiled)
    }

    /// Points the index at what the round copied and retires the segments that drained, the log
    /// locked for one row at a time.
    pub(super) fn land<'a>(
        self,
        log: &impl Fn() -> RwLockWriteGuard<'a, Log>,
        copier: &mut Copier,
    ) -> Result<Landed> {
        let mut landed = Landed {
            retired: 0,
            moved: 0,
        };
        for copied in self.copies {
            landed.moved += u64::from(log().land(copied)?);
            landing();
        }
        log().written(copier)?;
        for n in self.sources {
            let drained = log().drained(n)?;
            if !drained {
                continue;
            }
            retire(log, n)?;
            landed.retired += 1;
        }
        Ok(landed)
    }

    /// Writes `id`'s frame as `body`, a delta against `base`'s frame, beside `from`, the whole
    /// record it replaces once the round lands.
    pub(super) fn delta(
        &mut self,
        copier: &mut Copier,
        id: BlobId,
        kind: &str,
        from: Logged,
        body: &[u8],
        base: BlobId,
    ) -> Result<u64> {
        let crc = crc32fast::hash(body);
        let encoded = body.len() as u64;
        let head = borsh::to_vec(&Head::DeltaCopy {
            id,
            kind: kind.to_owned(),
            len: from.len,
            encoded,
            crc,
            base,
            origin_segment: from.origin.segment,
            origin_at: from.origin.at,
        })?;
        let bytes = laid(&head, body);
        let (segment, at) = copier.append(&bytes)?;
        let copy = Logged {
            segment,
            at,
            head: head.len() as u32,
            encoded,
            crc,
            frame: 0,
            base: Some(base),
            ..from
        };
        self.copies.push(Copied::Record { id, from, copy });
        Ok(bytes.len() as u64)
    }

    /// Writes `id`'s frame whole beside `from`, the delta it replaces once the round lands.
    pub(super) fn whole(
        &mut self,
        copier: &mut Copier,
        id: BlobId,
        from: Logged,
        framed: &[u8],
    ) -> Result<u64> {
        let record = encoded(id, framed, Some(from.origin), copier.frame)?;
        let (segment, at) = copier.append(&record.bytes)?;
        let copy = Logged {
            segment,
            at,
            head: record.head,
            encoded: record.encoded,
            crc: record.crc,
            frame: record.frame,
            base: None,
            ..from
        };
        self.copies.push(Copied::Record { id, from, copy });
        Ok(record.bytes.len() as u64)
    }

    pub(super) fn moved(
        &mut self,
        copier: &mut Copier,
        record: Record,
        path: PathBuf,
    ) -> Result<()> {
        let (segment, at) = copier.append(&record.bytes)?;
        let copy = Logged {
            segment,
            at,
            head: record.head,
            encoded: record.encoded,
            crc: record.crc,
            kind: 0,
            len: record.len,
            frame: record.frame,
            origin: LEGACY,
            base: None,
        };
        self.copies.push(Copied::Moved {
            id: record.id,
            kind: record.kind,
            copy,
            path,
        });
        Ok(())
    }
}

pub(super) struct Copier {
    dir: PathBuf,
    segment_bytes: u64,
    frame: u64,
    next: Arc<AtomicU64>,
    rows: Shared,
    active: Option<(u64, Arc<fs::File>, u64)>,
    touched: BTreeMap<u64, (Arc<fs::File>, u64)>,
    dirty: BTreeSet<u64>,
    made: bool,
    appended: u64,
}

impl Copier {
    pub(super) fn active(&self) -> Option<u64> {
        self.active.as_ref().map(|(n, _, _)| *n)
    }

    pub(super) fn appended(&mut self) -> u64 {
        std::mem::take(&mut self.appended)
    }

    pub(super) fn roll(&mut self) -> Result<()> {
        let sealing = self
            .active
            .as_ref()
            .filter(|(n, _, _)| self.dirty.remove(n));
        if let Some((_, file, _)) = sealing {
            synced(file)?;
        }
        let n = log::register(&self.rows, &self.next, Stream::Copied)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(self.dir.join(format!("{n:020}")))?;
        write_at(&file, &COPIED, 0)?;
        let file = Arc::new(file);
        self.touched.insert(n, (file.clone(), MARKED));
        self.active = Some((n, file, MARKED));
        self.dirty.insert(n);
        self.made = true;
        Ok(())
    }

    fn append(&mut self, bytes: &[u8]) -> Result<(u64, u64)> {
        let rolls = match &self.active {
            None => true,
            Some((_, _, len)) => *len > MARKED && len + bytes.len() as u64 > self.segment_bytes,
        };
        if rolls {
            self.roll()?;
        }
        let (n, file, len) = self
            .active
            .as_mut()
            .expect("a copy segment is open once rolled");
        let at = *len;
        write_at(file, bytes, at)?;
        *len += bytes.len() as u64;
        let (n, file, len) = (*n, file.clone(), *len);
        self.appended += bytes.len() as u64;
        self.touched.insert(n, (file, len));
        self.dirty.insert(n);
        Ok((n, at))
    }

    pub(super) fn sync(&mut self) -> Result<()> {
        for n in std::mem::take(&mut self.dirty) {
            if let Some((file, _)) = self.touched.get(&n) {
                synced(file)?;
            }
        }
        if std::mem::take(&mut self.made) {
            synced_dir(&self.dir)?;
        }
        Ok(())
    }

    fn written(&mut self) -> BTreeMap<u64, (Arc<fs::File>, u64)> {
        std::mem::take(&mut self.touched)
    }
}

pub(super) struct Landed {
    pub(super) retired: u64,
    pub(super) moved: u64,
}

enum Scanned {
    Whole(Head, u32),
    Spoiled(u64),
    Short,
}

#[derive(Default)]
struct Found {
    records: Vec<(BlobId, Logged)>,
    tombs: Vec<(Put, u64, u64, u64)>,
}

fn next_whole(rest: &[u8]) -> Option<usize> {
    (1..rest.len()).find(|skip| whole_at(&rest[*skip..]).is_some())
}

fn whole_at(bytes: &[u8]) -> Option<()> {
    let prefix: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
    let head_end = 4usize.checked_add(u32::from_le_bytes(prefix) as usize)?;
    let head: Head = borsh::from_slice(bytes.get(4..head_end)?).ok()?;
    let crc: [u8; 4] = bytes
        .get(head_end..head_end.checked_add(4)?)?
        .try_into()
        .ok()?;
    let intact = crc32fast::hash(&bytes[..head_end]) == u32::from_le_bytes(crc);
    if !intact {
        return None;
    }
    let (encoded, crc) = match head {
        Head::Blob { encoded, crc, .. }
        | Head::Copy { encoded, crc, .. }
        | Head::Framed { encoded, crc, .. }
        | Head::FramedCopy { encoded, crc, .. }
        | Head::DeltaCopy { encoded, crc, .. } => (encoded, crc),
        Head::Tomb { .. } => return Some(()),
    };
    let start = head_end + 4;
    let end = start.checked_add(usize::try_from(encoded).ok()?)?;
    let body = bytes.get(start..end)?;
    (crc32fast::hash(body) == crc).then_some(())
}

fn filled(reader: &mut impl Read, bytes: &mut [u8]) -> io::Result<bool> {
    match reader.read_exact(bytes) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error),
    }
}

/// What one walk took: each record with the cursor past it, how many segments it visited, and
/// whether it reached its streams' ends.
#[derive(Debug, Default)]
pub(super) struct Page {
    pub(super) held: Vec<(BlobId, Cursor)>,
    pub(super) examined: usize,
    pub(super) ended: bool,
}

/// Where a walk has read each stream to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub(super) struct Cursor {
    applied: Option<(u64, u64)>,
    copied: Option<(u64, u64)>,
}

/// Takes from each blob's records, best last, every delta whose base the others leave unheld: a
/// delta wins at open only over a base that is held, so a copy a failed pack round wrote never
/// replaces a whole record with bytes that cannot be rebuilt. Until nothing changes, since a blob
/// left with no record frees no base.
fn unbased(live: &mut HashMap<BlobId, Vec<Logged>>) -> Vec<(BlobId, Logged)> {
    let mut unbased = Vec::new();
    loop {
        let orphans: Vec<BlobId> = live
            .iter()
            .filter(|(id, logged)| {
                let based = |base: &BlobId| {
                    *base != **id && live.get(base).is_some_and(|logged| !logged.is_empty())
                };
                logged
                    .last()
                    .and_then(|top| top.base)
                    .is_some_and(|base| !based(&base))
            })
            .map(|(id, _)| *id)
            .collect();
        if orphans.is_empty() {
            return unbased;
        }
        for id in orphans {
            let delta = live
                .get_mut(&id)
                .and_then(Vec::pop)
                .expect("an orphan has its delta on top");
            unbased.push((id, delta));
        }
    }
}

fn next(reader: &mut BufReader<&fs::File>, at: u64, len: u64, newest: bool) -> Result<Scanned> {
    let mut prefix = [0u8; 4];
    if !filled(reader, &mut prefix)? {
        return Ok(Scanned::Short);
    }
    let head_len = u32::from_le_bytes(prefix);
    let fits = at + 8 + u64::from(head_len) <= len;
    if !fits {
        return Ok(Scanned::Short);
    }
    let mut head = vec![0u8; head_len as usize];
    let mut crc = [0u8; 4];
    let whole = filled(reader, &mut head)? && filled(reader, &mut crc)?;
    if !whole {
        return Ok(Scanned::Short);
    }
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&prefix);
    hasher.update(&head);
    let intact = hasher.finalize() == u32::from_le_bytes(crc);
    if !intact {
        return Ok(Scanned::Short);
    }
    let Ok(head) = borsh::from_slice::<Head>(&head) else {
        return Ok(Scanned::Short);
    };
    let (encoded, body_crc) = match &head {
        Head::Blob { encoded, crc, .. }
        | Head::Copy { encoded, crc, .. }
        | Head::Framed { encoded, crc, .. }
        | Head::FramedCopy { encoded, crc, .. }
        | Head::DeltaCopy { encoded, crc, .. } => (*encoded, *crc),
        Head::Tomb { .. } => (0, crc32fast::hash(&[])),
    };
    let body_fits = at + 8 + u64::from(head_len) + encoded <= len;
    if !body_fits {
        return Ok(Scanned::Short);
    }
    match newest {
        true => {
            let mut body = vec![0u8; encoded as usize];
            if !filled(reader, &mut body)? {
                return Ok(Scanned::Short);
            }
            let intact = crc32fast::hash(&body) == body_crc;
            if !intact {
                return Ok(Scanned::Spoiled(8 + u64::from(head_len) + encoded));
            }
        }
        false => {
            let past = i64::try_from(encoded)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a record past i64"))?;
            reader.seek_relative(past)?;
        }
    }
    Ok(Scanned::Whole(head, head_len))
}

#[cfg(test)]
pub(super) fn heads(path: &Path) -> Vec<(u64, u64)> {
    let bytes = fs::read(path).unwrap();
    let mut at = MARKED as usize;
    let mut heads = Vec::new();
    while at + 4 <= bytes.len() {
        let head_len = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let head: Head = borsh::from_slice(&bytes[at + 4..at + 4 + head_len]).unwrap();
        let encoded = match head {
            Head::Blob { encoded, .. }
            | Head::Copy { encoded, .. }
            | Head::Framed { encoded, .. }
            | Head::FramedCopy { encoded, .. }
            | Head::DeltaCopy { encoded, .. } => encoded as usize,
            Head::Tomb { .. } => 0,
        };
        let size = 8 + head_len + encoded;
        heads.push((at as u64, size as u64));
        at += size;
    }
    heads
}
