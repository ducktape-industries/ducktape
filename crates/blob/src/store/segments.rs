// The log small blobs live in: numbered append-only segment files in two streams, the records blocks
// put and tombstones naming the put a removal killed, and the copies a tidy round writes beside them,
// with the index the records rebuild at open and the bookkeeping that says when to compact a segment.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{self, BufReader, Read, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use abi::{BlobHeader, BlobId};
use borsh::{BorshDeserialize, BorshSerialize};

use super::index::{Index, Slot};
use super::{
    Error, Result, Usage, framed_len, gone, not_kept, read_at, synced_dir, verified, window,
    write_at,
};
use crate::parse;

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

pub(super) fn framed(
    file: &fs::File,
    id: &BlobId,
    logged: &Logged,
    kind: &str,
    once: bool,
) -> Result<Vec<u8>> {
    let mut body = vec![0u8; logged.encoded as usize];
    read_at(file, &mut body, logged.body())?;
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
) -> Result<Vec<u8>> {
    let whole = framed_len(kind, logged.len);
    let head = whole - logged.len;
    let (start, end) = window(logged.len, offset, want);
    let (from, to) = (head + start, head + end);
    let unframed = logged.frame == 0;
    if unframed {
        let framed = framed(file, id, logged, kind, false)?;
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
            let mut encoded = vec![0u8; frame.encoded as usize];
            read_at(file, &mut encoded, at)?;
            let decoded = inflated_frame(id, n, &encoded, hi - lo, frame.crc)?;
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
    read_at(file, &mut body, logged.body())?;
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
    read_at(file, &mut bytes, logged.at)?;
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
    /// The bytes its body takes on disk.
    pub(super) fn encoded(&self) -> u64 {
        self.encoded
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

#[derive(Clone, Copy)]
enum Held {
    Logged(Logged),
    Framed { kind: u32, len: u64 },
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
    Framed {
        kind: String,
        len: u64,
    },
}

impl Hit {
    pub(super) fn header(&self) -> BlobHeader {
        match self {
            Hit::Logged { logged, kind, .. } => BlobHeader {
                kind: kind.clone(),
                len: logged.len,
            },
            Hit::Framed { kind, len } => BlobHeader {
                kind: kind.clone(),
                len: *len,
            },
        }
    }
}

struct Segment {
    file: Arc<fs::File>,
    stream: Stream,
    len: u64,
    live: u64,
    dead: u64,
    records: u64,
    tombs: u64,
    whole: u64,
    damaged: Option<u64>,
    held: BTreeMap<u64, Slot>,
    kept_tombs: BTreeMap<u64, Slot>,
    targeted_by: HashSet<Slot>,
    left_by: HashSet<Slot>,
}

impl Segment {
    fn opened(file: Arc<fs::File>, len: u64, stream: Stream) -> Segment {
        Segment {
            file,
            stream,
            len,
            live: 0,
            dead: 0,
            records: 0,
            tombs: 0,
            whole: 0,
            damaged: None,
            held: BTreeMap::new(),
            kept_tombs: BTreeMap::new(),
            targeted_by: HashSet::new(),
            left_by: HashSet::new(),
        }
    }
}

#[derive(Clone)]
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
    records: Vec<(BlobId, Logged, Logged)>,
    tombs: Vec<(Put, u64, u64, u64, u64)>,
    spoiled: Vec<Logged>,
    moved: Vec<(BlobId, String, Logged, PathBuf)>,
    sources: Vec<u64>,
}

impl Plan {
    pub(super) fn copy(self, copier: &mut Copier, round: &mut Round) -> Result<()> {
        round.sources.push(self.segment);
        for (id, logged, kind) in self.records {
            let mut body = vec![0u8; logged.encoded as usize];
            read_at(&self.file, &mut body, logged.body())?;
            let intact = crc32fast::hash(&body) == logged.crc;
            if !intact {
                round.spoiled.push(logged);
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
                round.records.push((id, logged, copy));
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
                    round.spoiled.push(logged);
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
            round.records.push((id, logged, copy));
        }
        for (put, from, size) in self.tombs {
            let mut bytes = vec![0u8; size as usize];
            read_at(&self.file, &mut bytes, from)?;
            let (segment, at) = copier.append(&bytes)?;
            round.tombs.push((put, self.segment, from, segment, at));
        }
        Ok(())
    }
}

impl Round {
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
        self.records.push((id, from, copy));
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
        self.records.push((id, from, copy));
        Ok(record.bytes.len() as u64)
    }

    pub(super) fn moved(
        &mut self,
        copier: &mut Copier,
        record: Record,
        path: PathBuf,
    ) -> Result<()> {
        let (segment, at) = copier.append(&record.bytes)?;
        let logged = Logged {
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
        self.moved.push((record.id, record.kind, logged, path));
        Ok(())
    }
}

pub(super) struct Copier {
    dir: PathBuf,
    segment_bytes: u64,
    frame: u64,
    next: Arc<AtomicU64>,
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
            file.sync_data()?;
        }
        let n = self.next.fetch_add(1, Ordering::Relaxed);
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
                file.sync_data()?;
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
    pub(super) drained: Vec<PathBuf>,
    pub(super) unlink: Vec<PathBuf>,
}

pub(super) struct Log {
    dir: PathBuf,
    segment_bytes: u64,
    next: Arc<AtomicU64>,
    index: Index<BlobId, Held>,
    tombs: Index<Put, Kept>,
    left: HashMap<Slot, Vec<u64>>,
    kinds: Vec<String>,
    kind_of: HashMap<String, u32>,
    segments: BTreeMap<u64, Segment>,
    active: u64,
    copying: Option<u64>,
    dirty: BTreeSet<u64>,
    made: bool,
    rolling: Duration,
    dependents: HashMap<Slot, u32>,
    pins: HashMap<Slot, u32>,
    /// Each stream's segment numbers, so packing walks one stream without stepping over the other.
    applied: BTreeSet<u64>,
    copied: BTreeSet<u64>,
    doomed: BTreeSet<Slot>,
    freed: Vec<BlobId>,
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

const HEADS_TAG: &[u8] = b"segment heads 1\n";

#[derive(BorshSerialize, BorshDeserialize)]
struct Heads {
    len: u64,
    damaged: Option<u64>,
    records: Vec<(BlobId, String, Logged)>,
    tombs: Vec<(Put, u64, u64, u64)>,
}

fn read_heads(heads: &Path, n: u64) -> Result<Option<Heads>> {
    let bytes = match fs::read(heads.join(n.to_string())) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let Some((body, sum)) = bytes.split_last_chunk::<4>() else {
        return Ok(None);
    };
    let whole = crc32fast::hash(body) == u32::from_le_bytes(*sum);
    let ours = whole.then(|| body.strip_prefix(HEADS_TAG)).flatten();
    Ok(ours.and_then(|body| borsh::from_slice(body).ok()))
}

fn write_heads(heads: &Path, n: u64, kept: &Heads) -> Result<()> {
    let mut bytes = HEADS_TAG.to_vec();
    bytes.extend_from_slice(&borsh::to_vec(kept)?);
    let sum = crc32fast::hash(&bytes);
    bytes.extend_from_slice(&sum.to_le_bytes());
    let part = heads.join(format!("{n}.part"));
    fs::write(&part, &bytes)?;
    fs::rename(&part, heads.join(n.to_string()))?;
    Ok(())
}

#[cfg(test)]
pub(super) fn forget_heads(heads: &Path, n: u64) {
    let kept = read_heads(heads, n).unwrap().unwrap();
    let forgotten = Heads {
        len: kept.len,
        damaged: None,
        records: Vec::new(),
        tombs: Vec::new(),
    };
    write_heads(heads, n, &forgotten).unwrap();
}

fn sweep_heads(heads: &Path, sealed: &BTreeSet<u64>) -> Result<()> {
    for entry in fs::read_dir(heads)? {
        let entry = entry?;
        let name = entry.file_name();
        let number = name.to_str().and_then(|name| name.parse::<u64>().ok());
        let kept = number.is_some_and(|n| sealed.contains(&n));
        if !kept {
            gone(fs::remove_file(entry.path()))?;
        }
    }
    Ok(())
}

impl Log {
    pub(super) fn open(
        dir: &Path,
        heads: &Path,
        segment_bytes: u64,
        frame: u64,
    ) -> Result<(Log, Copier)> {
        fs::create_dir_all(dir)?;
        fs::create_dir_all(heads)?;
        let mut numbers = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let number = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u64>().ok());
            numbers.extend(number);
        }
        numbers.sort_unstable();
        let next = numbers.last().map_or(1, |n| n + 1);
        let mut log = Log {
            dir: dir.to_path_buf(),
            segment_bytes,
            next: Arc::new(AtomicU64::new(next)),
            index: Index::default(),
            tombs: Index::default(),
            left: HashMap::new(),
            kinds: Vec::new(),
            kind_of: HashMap::new(),
            segments: BTreeMap::new(),
            active: 0,
            copying: None,
            dirty: BTreeSet::new(),
            made: false,
            rolling: Duration::ZERO,
            dependents: HashMap::new(),
            pins: HashMap::new(),
            applied: BTreeSet::new(),
            copied: BTreeSet::new(),
            doomed: BTreeSet::new(),
            freed: Vec::new(),
        };
        let mut streams = Vec::new();
        for n in numbers {
            if let Some(stream) = log.mark(n)? {
                streams.push((n, stream));
            }
        }
        let newest = |want: Stream| {
            streams
                .iter()
                .filter(|(_, stream)| *stream == want)
                .map(|(n, _)| *n)
                .next_back()
        };
        let (applied, copied) = (newest(Stream::Applied), newest(Stream::Copied));
        let mut found = Found::default();
        let mut sealed = BTreeSet::new();
        for (n, _) in &streams {
            let newest = Some(*n) == applied || Some(*n) == copied;
            match newest {
                true => log.scan(*n, true, &mut found)?,
                false => {
                    log.sealed(heads, *n, &mut found)?;
                    sealed.insert(*n);
                }
            }
        }
        sweep_heads(heads, &sealed)?;
        log.resolve(found);
        let open = |n: &u64| {
            let segment = log.segment(*n);
            segment.len < segment_bytes && segment.damaged.is_none()
        };
        let (applied, copied) = (applied.filter(open), copied.filter(open));
        match applied {
            Some(n) => log.active = n,
            None => log.roll()?,
        }
        log.copying = copied;
        log.load_doomed()?;
        let active = log.copying.map(|n| {
            let segment = log.segment(n);
            (n, segment.file.clone(), segment.len)
        });
        let copier = Copier {
            dir: dir.to_path_buf(),
            segment_bytes,
            frame,
            next: log.next.clone(),
            active,
            touched: BTreeMap::new(),
            dirty: BTreeSet::new(),
            made: false,
            appended: 0,
        };
        Ok((log, copier))
    }

    fn path(&self, n: u64) -> PathBuf {
        self.dir.join(format!("{n:020}"))
    }

    pub(super) fn appended(&self) -> Vec<PathBuf> {
        let streams = std::iter::once(self.active).chain(self.copying);
        streams.map(|n| self.path(n)).collect()
    }

    #[cfg(test)]
    pub(super) fn empty_segments(&self) -> usize {
        let newest = [self.applied.last(), self.copied.last()];
        self.segments
            .iter()
            .filter(|(n, segment)| segment.held.is_empty() && !newest.contains(&Some(*n)))
            .count()
    }

    #[cfg(test)]
    pub(super) fn applied_segments(&self) -> usize {
        self.applied.len()
    }

    #[cfg(test)]
    pub(super) fn copied_segments(&self) -> usize {
        self.copied.len()
    }

    fn stream_mut(&mut self, stream: Stream) -> &mut BTreeSet<u64> {
        match stream {
            Stream::Applied => &mut self.applied,
            Stream::Copied => &mut self.copied,
        }
    }

    fn segment(&self, n: u64) -> &Segment {
        self.segments.get(&n).expect("an indexed segment is open")
    }

    fn segment_mut(&mut self, n: u64) -> &mut Segment {
        self.segments
            .get_mut(&n)
            .expect("an indexed segment is open")
    }

    fn mark(&mut self, n: u64) -> Result<Option<Stream>> {
        let file = Arc::new(
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(self.path(n))?,
        );
        let len = file.metadata()?.len();
        let mut magic = [0u8; 8];
        let marked = filled(&mut &*file, &mut magic)?;
        let stream = match magic {
            APPLIED if marked => Some(Stream::Applied),
            COPIED if marked => Some(Stream::Copied),
            _ => None,
        };
        let made_and_cut = stream.is_none() && len <= MARKED;
        if made_and_cut {
            drop(file);
            gone(fs::remove_file(self.path(n)))?;
            tracing::warn!(
                target: "ducktape::blobs",
                event = "blob_segment_unmarked_removed",
                path = %self.path(n).display(),
                len,
                "a blob segment a stop cut before its first mark holds no record; it is removed"
            );
            return Ok(None);
        }
        let segment = Segment::opened(file, len, stream.unwrap_or(Stream::Applied));
        self.stream_mut(segment.stream).insert(n);
        self.segments.insert(n, segment);
        if stream.is_none() {
            self.damage(n, 0);
        }
        Ok(stream)
    }

    fn sealed(&mut self, heads: &Path, n: u64, found: &mut Found) -> Result<()> {
        let len = self.segment(n).len;
        if let Some(kept) = read_heads(heads, n)?.filter(|kept| kept.len == len) {
            if let Some(at) = kept.damaged {
                self.damage(n, at);
            }
            for (id, kind, mut logged) in kept.records {
                logged.kind = self.kind(&kind);
                found.records.push((id, logged));
            }
            found.tombs.extend(kept.tombs);
            return Ok(());
        }
        let (records, tombs) = (found.records.len(), found.tombs.len());
        self.scan(n, false, found)?;
        let kept = Heads {
            len,
            damaged: self.segment(n).damaged,
            records: found.records[records..]
                .iter()
                .map(|(id, logged)| (*id, self.kinds[logged.kind as usize].clone(), *logged))
                .collect(),
            tombs: found.tombs[tombs..].to_vec(),
        };
        write_heads(heads, n, &kept)
    }

    fn scan(&mut self, n: u64, newest: bool, found: &mut Found) -> Result<()> {
        let segment = self.segment(n);
        let (file, len) = (segment.file.clone(), segment.len);
        let mut reader = BufReader::new(&*file);
        reader.seek(SeekFrom::Start(MARKED))?;
        let mut at = MARKED;
        while at < len {
            let (head, head_len) = match next(&mut reader, at, len, newest)? {
                Scanned::Whole(head, head_len) => (head, head_len),
                Scanned::Spoiled(size) => {
                    self.damage(n, at);
                    at += size;
                    reader.seek(SeekFrom::Start(at))?;
                    continue;
                }
                Scanned::Short => {
                    let mut rest = vec![0u8; (len - at) as usize];
                    read_at(&file, &mut rest, at)?;
                    let Some(skip) = next_whole(&rest) else {
                        break;
                    };
                    self.damage(n, at);
                    at += skip as u64;
                    reader.seek(SeekFrom::Start(at))?;
                    continue;
                }
            };
            let here = Origin { segment: n, at };
            let blob = match head {
                Head::Blob {
                    id,
                    kind,
                    len,
                    encoded,
                    crc,
                } => Some((id, kind, len, encoded, crc, 0, here, None)),
                Head::Copy {
                    id,
                    kind,
                    len,
                    encoded,
                    crc,
                    origin_segment,
                    origin_at,
                } => {
                    let origin = Origin {
                        segment: origin_segment,
                        at: origin_at,
                    };
                    Some((id, kind, len, encoded, crc, 0, origin, None))
                }
                Head::Framed {
                    id,
                    kind,
                    len,
                    encoded,
                    crc,
                    frame,
                    ..
                } => Some((id, kind, len, encoded, crc, frame, here, None)),
                Head::FramedCopy {
                    id,
                    kind,
                    len,
                    encoded,
                    crc,
                    frame,
                    origin_segment,
                    origin_at,
                    ..
                } => {
                    let origin = Origin {
                        segment: origin_segment,
                        at: origin_at,
                    };
                    Some((id, kind, len, encoded, crc, frame, origin, None))
                }
                Head::DeltaCopy {
                    id,
                    kind,
                    len,
                    encoded,
                    crc,
                    base,
                    origin_segment,
                    origin_at,
                } => {
                    let origin = Origin {
                        segment: origin_segment,
                        at: origin_at,
                    };
                    Some((id, kind, len, encoded, crc, 0, origin, Some(base)))
                }
                Head::Tomb {
                    id,
                    segment,
                    at: killed,
                } => {
                    let size = 8 + u64::from(head_len);
                    let origin = Origin {
                        segment,
                        at: killed,
                    };
                    found.tombs.push(((id, origin), n, at, size));
                    at += size;
                    None
                }
            };
            if let Some((id, kind, body, encoded, crc, frame, origin, base)) = blob {
                let kind = self.kind(&kind);
                let logged = Logged {
                    segment: n,
                    at,
                    head: head_len,
                    encoded,
                    crc,
                    kind,
                    len: body,
                    frame,
                    origin,
                    base,
                };
                found.records.push((id, logged));
                at += logged.size();
            }
        }
        let unread = at < len;
        if !unread {
            return Ok(());
        }
        match newest {
            true => {
                file.set_len(at)?;
                file.sync_data()?;
                self.segment_mut(n).len = at;
                tracing::warn!(
                    target: "ducktape::blobs",
                    event = "blob_segment_torn",
                    path = %self.path(n).display(),
                    at,
                    cut = len - at,
                    "the newest blob segment of its stream ended in a write a stop cut short; its \
                     tail is cut off"
                );
            }
            false => self.damage(n, at),
        }
        Ok(())
    }

    fn resolve(&mut self, found: Found) {
        for (put, segment, at, size) in found.tombs {
            self.segment_mut(segment).dead += size;
            let fresh = !self.tombs.contains_key(&put);
            if fresh {
                let kept = Kept {
                    segment,
                    at,
                    size,
                    targets: Vec::new(),
                };
                let (slot, _) = self.tombs.insert(put, kept);
                self.index_tomb(slot);
            }
        }
        let mut live: HashMap<BlobId, Vec<Logged>> = HashMap::new();
        for (id, logged) in found.records {
            let put = (id, logged.origin);
            match self.tombs.contains_key(&put) {
                true => {
                    self.segment_mut(logged.segment).dead += logged.size();
                    self.need(put, logged.segment);
                }
                false => live.entry(id).or_default().push(logged),
            }
        }
        for logged in live.values_mut() {
            logged.sort_by_key(|logged| {
                let copied = self.segment(logged.segment).stream == Stream::Copied;
                (logged.origin, copied, logged.segment, logged.at)
            });
        }
        let unbased = unbased(&mut live);
        let mut bases = Vec::new();
        for (id, mut logged) in live {
            let Some(winner) = logged.pop() else {
                continue;
            };
            self.hold(id, winner);
            bases.extend(winner.base);
            for other in logged {
                self.segment_mut(other.segment).dead += other.size();
                self.stray(id, other.origin, other.segment);
            }
        }
        for base in bases {
            self.depend(&base);
        }
        for (id, delta) in unbased {
            let kept = self.holds(&id);
            tracing::warn!(
                target: "ducktape::blobs",
                event = "blob_delta_unbased",
                blob = %crate::name_of(&id),
                kept,
                "a delta record whose base is no longer held (a pack round that failed after its \
                 copy was written) gives way to the blob's other records"
            );
            self.segment_mut(delta.segment).dead += delta.size();
            self.stray(id, delta.origin, delta.segment);
        }
    }

    /// The cursor's place in `stream`.
    fn place(cursor: &mut Cursor, stream: Stream) -> &mut Option<(u64, u64)> {
        match stream {
            Stream::Applied => &mut cursor.applied,
            Stream::Copied => &mut cursor.copied,
        }
    }

    fn damage(&mut self, n: u64, at: u64) {
        let path = self.path(n);
        let segment = self.segment_mut(n);
        let first = segment.damaged.is_none_or(|was| at < was);
        if !first {
            return;
        }
        segment.damaged = Some(at);
        tracing::warn!(
            target: "ducktape::blobs",
            event = "blob_segment_damaged",
            path = %path.display(),
            at,
            "a blob segment holds bytes from this offset on that do not read; it is kept as it is \
             and never compacted, and what it held before the offset still reads"
        );
    }

    fn kind(&mut self, kind: &str) -> u32 {
        if let Some(n) = self.kind_of.get(kind) {
            return *n;
        }
        let n = self.kinds.len() as u32;
        self.kinds.push(kind.to_owned());
        self.kind_of.insert(kind.to_owned(), n);
        n
    }

    fn held(&mut self, id: BlobId, logged: Logged) {
        if let Some(base) = logged.base {
            self.depend(&base);
        }
        self.hold(id, logged);
    }

    fn depend(&mut self, base: &BlobId) {
        if let Some(slot) = self.index.slot(base) {
            *self.dependents.entry(slot).or_default() += 1;
        }
    }

    fn hold(&mut self, id: BlobId, logged: Logged) {
        let segment = self.segment_mut(logged.segment);
        segment.live += logged.size();
        segment.records += 1;
        segment.whole += u64::from(logged.unframed());
        let (slot, old) = self.index.insert(id, Held::Logged(logged));
        if let Some(Held::Logged(old)) = old {
            self.dropped(&old);
            if old.origin == logged.origin {
                self.stray(id, old.origin, old.segment);
            }
        }
        self.segment_mut(logged.segment)
            .held
            .insert(logged.at, slot);
    }

    fn dropped(&mut self, old: &Logged) {
        let segment = self.segment_mut(old.segment);
        segment.live = segment.live.saturating_sub(old.size());
        segment.dead += old.size();
        segment.records -= 1;
        segment.whole -= u64::from(old.unframed());
        segment.held.remove(&old.at);
        let Some(base) = old.base else {
            return;
        };
        let Some(slot) = self.index.slot(&base) else {
            return;
        };
        let left = self.dependents.get_mut(&slot).map(|n| {
            *n = n.saturating_sub(1);
            *n
        });
        if left == Some(0) {
            self.dependents.remove(&slot);
            if self.doomed.contains(&slot) {
                self.freed.push(base);
            }
        }
    }

    fn kill(&mut self, id: &BlobId) -> Vec<u64> {
        let Some(slot) = self.index.slot(id) else {
            return Vec::new();
        };
        let left = self.left.remove(&slot).unwrap_or_default();
        for n in &left {
            if let Some(segment) = self.segments.get_mut(n) {
                segment.left_by.remove(&slot);
            }
        }
        self.dependents.remove(&slot);
        self.pins.remove(&slot);
        if let (_, Held::Logged(logged)) = self.index.take(slot) {
            self.dropped(&logged);
        }
        left
    }

    fn stray(&mut self, id: BlobId, origin: Origin, segment: u64) {
        let held = self.index.slot(&id).filter(
            |slot| matches!(self.index.entry(*slot).1, Held::Logged(now) if now.origin == origin),
        );
        match held {
            Some(slot) => {
                let left = self.left.entry(slot).or_default();
                if !left.contains(&segment) {
                    left.push(segment);
                }
                if let Some(stray) = self.segments.get_mut(&segment) {
                    stray.left_by.insert(slot);
                }
            }
            None => self.need((id, origin), segment),
        }
    }

    fn need(&mut self, put: Put, target: u64) {
        let Some(slot) = self.tombs.slot(&put) else {
            return;
        };
        let kept = self.tombs.entry_mut(slot).1;
        let known = kept.segment == target || kept.targets.contains(&target);
        if known {
            return;
        }
        let first = kept.targets.is_empty();
        kept.targets.push(target);
        let (segment, size) = (kept.segment, kept.size);
        if let Some(target) = self.segments.get_mut(&target) {
            target.targeted_by.insert(slot);
        }
        if first {
            let segment = self.segment_mut(segment);
            segment.dead = segment.dead.saturating_sub(size);
            segment.live += size;
            segment.tombs += 1;
        }
    }

    fn roll(&mut self) -> Result<()> {
        let was_dirty = self.dirty.remove(&self.active);
        let sealing = self.segments.get(&self.active).filter(|_| was_dirty);
        if let Some(segment) = sealing {
            segment.file.sync_data()?;
        }
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(self.path(n))?;
        write_at(&file, &APPLIED, 0)?;
        self.segments
            .insert(n, Segment::opened(Arc::new(file), MARKED, Stream::Applied));
        self.applied.insert(n);
        self.active = n;
        self.dirty.insert(n);
        self.made = true;
        Ok(())
    }

    fn append(&mut self, bytes: &[u8]) -> Result<(u64, u64)> {
        let len = self.segment(self.active).len;
        let empty = len == MARKED;
        let over = len + bytes.len() as u64 > self.segment_bytes;
        let rolls = over && !empty;
        if rolls {
            let began = Instant::now();
            self.roll()?;
            self.rolling += began.elapsed();
        }
        let active = self.active;
        let segment = self.segment_mut(active);
        let at = segment.len;
        write_at(&segment.file, bytes, at)?;
        segment.len += bytes.len() as u64;
        self.dirty.insert(active);
        Ok((active, at))
    }

    pub(super) fn rolled(&mut self) -> Duration {
        std::mem::take(&mut self.rolling)
    }

    pub(super) fn holds(&self, id: &BlobId) -> bool {
        self.index.contains_key(id)
    }

    pub(super) fn ids(&self) -> Vec<BlobId> {
        self.index.iter().map(|(id, _)| *id).collect()
    }

    fn chain(&self, logged: &Logged) -> Vec<Link> {
        let mut chain = Vec::new();
        let mut next = logged.base;
        while let Some(base) = next {
            if chain.len() >= super::pack::READ_DEPTH as usize {
                break;
            }
            let Some(Held::Logged(held)) = self.index.get(&base) else {
                break;
            };
            chain.push(Link {
                id: base,
                file: self.segment(held.segment).file.clone(),
                logged: *held,
                kind: self.kinds[held.kind as usize].clone(),
            });
            next = held.base;
        }
        chain
    }

    /// How many deltas name `id` as their base.
    pub(super) fn dependents(&self, id: &BlobId) -> u32 {
        self.index
            .slot(id)
            .and_then(|slot| self.dependents.get(&slot).copied())
            .unwrap_or(0)
    }

    pub(super) fn doomed(&self, id: &BlobId) -> bool {
        self.index
            .slot(id)
            .is_some_and(|slot| self.doomed.contains(&slot))
    }

    /// How many deltas lie between `id` and a whole record, or none where `id` is not held or
    /// its chain does not end within `limit`.
    pub(super) fn depth(&self, id: &BlobId, limit: u32) -> Option<u32> {
        let mut at = *id;
        let mut depth = 0;
        loop {
            match self.index.get(&at)? {
                Held::Framed { .. } => return Some(depth),
                Held::Logged(logged) => match logged.base {
                    None => return Some(depth),
                    Some(base) => {
                        depth += 1;
                        if depth > limit {
                            return None;
                        }
                        at = base;
                    }
                },
            }
        }
    }

    /// At most `limit` records held past `cursor`, applied stream first, each stream over its own
    /// segments in the order they hold them, visiting at most `limit` segments of each; the cursor moves
    /// past what it took. A stream only appends to its newest segment, so the cursor moves past an
    /// older one it has read to its end, and a cursor at a stream's end finds only what that
    /// stream wrote since.
    pub(super) fn packable(&self, cursor: &mut Cursor, limit: usize) -> Page {
        use std::ops::Bound::{Excluded, Unbounded};
        let mut page = Page::default();
        for stream in [Stream::Applied, Stream::Copied] {
            let numbers = match stream {
                Stream::Applied => &self.applied,
                Stream::Copied => &self.copied,
            };
            let newest = numbers.last().copied();
            let place = Log::place(cursor, stream);
            let from = match *place {
                None => 0,
                Some((segment, u64::MAX)) => segment + 1,
                Some((segment, _)) => segment,
            };
            for (visited, n) in numbers.range(from..).enumerate() {
                if visited >= limit {
                    return page;
                }
                page.examined += 1;
                let segment = self.segment(*n);
                let held = match *place {
                    Some((at_segment, at)) if at_segment == *n => {
                        segment.held.range((Excluded(at), Unbounded))
                    }
                    _ => segment.held.range(..),
                };
                for (at, slot) in held {
                    if page.ids.len() >= limit {
                        return page;
                    }
                    page.ids.push(*self.index.entry(*slot).0);
                    *place = Some((*n, *at));
                }
                let reached = place.is_none_or(|(at_segment, _)| at_segment < *n);
                match Some(*n) == newest {
                    false => *place = Some((*n, u64::MAX)),
                    true if reached => *place = Some((*n, 0)),
                    true => {}
                }
            }
        }
        page.ended = true;
        page
    }

    pub(super) fn hit(&self, id: &BlobId) -> Option<Hit> {
        match self.index.get(id)? {
            Held::Logged(logged) => Some(Hit::Logged {
                file: self.segment(logged.segment).file.clone(),
                logged: *logged,
                kind: self.kinds[logged.kind as usize].clone(),
                chain: self.chain(logged),
            }),
            Held::Framed { kind, len } => Some(Hit::Framed {
                kind: self.kinds[*kind as usize].clone(),
                len: *len,
            }),
        }
    }

    pub(super) fn log(&mut self, record: &Record) -> Result<()> {
        if self.holds(&record.id) {
            return Ok(());
        }
        let (segment, at) = self.append(&record.bytes)?;
        let kind = self.kind(&record.kind);
        let logged = Logged {
            segment,
            at,
            head: record.head,
            encoded: record.encoded,
            crc: record.crc,
            kind,
            len: record.len,
            frame: record.frame,
            origin: Origin { segment, at },
            base: None,
        };
        self.held(record.id, logged);
        Ok(())
    }

    pub(super) fn hold_framed(&mut self, id: BlobId, kind: &str, len: u64) {
        if self.holds(&id) {
            return;
        }
        let kind = self.kind(kind);
        self.index.insert(id, Held::Framed { kind, len });
    }

    pub(super) fn unframe(&mut self, id: &BlobId) -> bool {
        let framed = matches!(self.index.get(id), Some(Held::Framed { .. }));
        if framed {
            self.index.remove(id);
        }
        framed
    }

    /// Removes `id`. A blob some delta still names as its base keeps its record until no delta
    /// does: it is doomed instead, and buried once its last dependent goes.
    pub(super) fn bury(&mut self, id: &BlobId) -> Result<()> {
        if self.based(id) {
            return self.doom(id);
        }
        self.bury_one(id)?;
        self.bury_freed()
    }

    fn bury_freed(&mut self) -> Result<()> {
        while let Some(base) = self.freed.pop() {
            let waits = self.based(&base) || !self.doomed(&base);
            if waits {
                continue;
            }
            if let Err(error) = self.bury_one(&base) {
                self.freed.push(base);
                return Err(error);
            }
        }
        Ok(())
    }

    fn based(&self, id: &BlobId) -> bool {
        self.index.slot(id).is_some_and(|slot| {
            self.dependents.contains_key(&slot) || self.pins.contains_key(&slot)
        })
    }

    /// Holds `base` as a pack's base until `unpin`: it must stay held from before a delta on it is
    /// written until that delta has landed, or a stop between the two leaves a delta whose base a
    /// removal took. A base not held, or doomed already, is refused.
    pub(super) fn pin(&mut self, base: &BlobId) -> bool {
        let Some(slot) = self.index.slot(base) else {
            return false;
        };
        let held = matches!(self.index.entry(slot).1, Held::Logged(_));
        let refused = !held || self.doomed.contains(&slot);
        if refused {
            return false;
        }
        *self.pins.entry(slot).or_default() += 1;
        true
    }

    pub(super) fn unpin(&mut self, bases: &[BlobId]) -> Result<()> {
        for base in bases {
            let Some(slot) = self.index.slot(base) else {
                continue;
            };
            let left = self.pins.get_mut(&slot).map(|n| {
                *n -= 1;
                *n
            });
            if left == Some(0) {
                self.pins.remove(&slot);
                self.freed.push(*base);
            }
        }
        self.bury_freed()
    }

    /// Each change to the doomed set reaches its file before memory, so a write that fails leaves
    /// memory as it was and a retry writes it again.
    fn doom(&mut self, id: &BlobId) -> Result<()> {
        let Some(slot) = self.index.slot(id) else {
            return Ok(());
        };
        if self.doomed.contains(&slot) {
            return Ok(());
        }
        self.note_doomed('+', id)?;
        self.doomed.insert(slot);
        Ok(())
    }

    /// `id` is put again: a removal that waited on its dependents no longer applies.
    pub(super) fn undoom(&mut self, id: &BlobId) -> Result<()> {
        let Some(slot) = self.index.slot(id) else {
            return Ok(());
        };
        if !self.doomed.contains(&slot) {
            return Ok(());
        }
        self.note_doomed('-', id)?;
        self.doomed.remove(&slot);
        Ok(())
    }

    /// Removes `id` without burying the bases its removal frees: the state a stop leaves between
    /// a last dependent's tomb and its base's.
    #[cfg(test)]
    pub(super) fn bury_undrained(&mut self, id: &BlobId) -> Result<()> {
        self.bury_one(id)
    }

    /// Tombs `id` whatever names it as a base: the state a failed round's durable copy leaves
    /// once its base, unpinned, is removed.
    #[cfg(test)]
    pub(super) fn bury_regardless(&mut self, id: &BlobId) -> Result<()> {
        if let Some(slot) = self.index.slot(id) {
            self.dependents.remove(&slot);
        }
        self.bury_one(id)
    }

    fn note_doomed(&self, op: char, id: &BlobId) -> Result<()> {
        let path = self.dir.join(DOOMED);
        let made = !path.exists();
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        io::Write::write_all(
            &mut file,
            format!("{op}{}\n", crate::name_of(id)).as_bytes(),
        )?;
        file.sync_data()?;
        if made {
            synced_dir(&self.dir)?;
        }
        Ok(())
    }

    fn load_doomed(&mut self) -> Result<()> {
        let path = self.dir.join(DOOMED);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.into()),
        };
        let mut doomed = BTreeSet::new();
        for line in text.lines() {
            let (op, name) = line.split_at(line.len().min(1));
            let Some(id) = super::named(name) else {
                continue;
            };
            match op {
                "+" => doomed.insert(id),
                "-" => doomed.remove(&id),
                _ => false,
            };
        }
        self.freed.clear();
        self.doomed = doomed.iter().filter_map(|id| self.index.slot(id)).collect();
        let part = self.dir.join(format!("{DOOMED}.part"));
        let lines: String = self
            .doomed
            .iter()
            .map(|slot| format!("+{}\n", crate::name_of(self.index.entry(*slot).0)))
            .collect();
        fs::write(&part, lines)?;
        fs::File::open(&part)?.sync_data()?;
        fs::rename(&part, &path)?;
        synced_dir(&self.dir)?;
        let free: Vec<BlobId> = self
            .doomed
            .iter()
            .filter(|slot| !self.dependents.contains_key(slot))
            .map(|slot| *self.index.entry(*slot).0)
            .collect();
        self.freed.extend(free);
        self.bury_freed()
    }

    fn bury_one(&mut self, id: &BlobId) -> Result<()> {
        let Some(slot) = self.index.slot(id) else {
            return Ok(());
        };
        let Held::Logged(logged) = *self.index.entry(slot).1 else {
            return Ok(());
        };
        if self.doomed.contains(&slot) {
            self.note_doomed('-', id)?;
            self.doomed.remove(&slot);
        }
        let mut targets = self.kill(id);
        targets.push(logged.segment);
        self.entomb(*id, logged.origin, targets)
    }

    pub(super) fn bury_legacy(&mut self, id: &BlobId) -> Result<()> {
        self.entomb(*id, LEGACY, Vec::new())
    }

    fn entomb(&mut self, id: BlobId, origin: Origin, mut targets: Vec<u64>) -> Result<()> {
        let head = borsh::to_vec(&Head::Tomb {
            id,
            segment: origin.segment,
            at: origin.at,
        })?;
        let bytes = laid(&head, &[]);
        let (segment, at) = self.append(&bytes)?;
        let size = bytes.len() as u64;
        targets.retain(|target| *target != segment && self.segments.contains_key(target));
        targets.sort_unstable();
        targets.dedup();
        let needed = !targets.is_empty();
        let kept = Kept {
            segment,
            at,
            size,
            targets,
        };
        let (slot, was) = self.tombs.insert((id, origin), kept);
        if let Some(was) = was {
            self.unkeep(&was);
            self.unindex_tomb(slot, &was);
        }
        self.index_tomb(slot);
        let segment = self.segment_mut(segment);
        match needed {
            true => {
                segment.live += size;
                segment.tombs += 1;
            }
            false => segment.dead += size,
        }
        Ok(())
    }

    fn index_tomb(&mut self, slot: Slot) {
        let kept = self.tombs.entry(slot).1;
        if let Some(segment) = self.segments.get_mut(&kept.segment) {
            segment.kept_tombs.insert(kept.at, slot);
        }
        for target in &kept.targets {
            if let Some(target) = self.segments.get_mut(target) {
                target.targeted_by.insert(slot);
            }
        }
    }

    fn unindex_tomb(&mut self, slot: Slot, kept: &Kept) {
        if let Some(segment) = self.segments.get_mut(&kept.segment) {
            let this_tomb = segment.kept_tombs.get(&kept.at) == Some(&slot);
            if this_tomb {
                segment.kept_tombs.remove(&kept.at);
            }
        }
        for target in &kept.targets {
            if let Some(target) = self.segments.get_mut(target) {
                target.targeted_by.remove(&slot);
            }
        }
    }

    fn unkeep(&mut self, kept: &Kept) {
        let needed = !kept.targets.is_empty();
        let Some(segment) = self.segments.get_mut(&kept.segment) else {
            return;
        };
        if needed {
            segment.live = segment.live.saturating_sub(kept.size);
            segment.dead += kept.size;
            segment.tombs -= 1;
        }
    }

    pub(super) fn usage(&self) -> Usage {
        let mut usage = Usage::default();
        for segment in self.segments.values() {
            usage.segments += 1;
            usage.segment_bytes += segment.len;
            usage.live_bytes += segment.live;
            usage.dead_bytes += segment.dead;
            usage.records += segment.records;
        }
        usage
    }

    /// Every held delta of a blob longer than `over` bytes.
    pub(super) fn large_deltas(&self, over: u64) -> Vec<BlobId> {
        self.index
            .iter()
            .filter_map(|(id, held)| match held {
                Held::Logged(logged) if logged.base.is_some() && logged.len > over => Some(*id),
                _ => None,
            })
            .collect()
    }

    /// The segment blocks append to and its file, which a tidy round syncs outside the lock before
    /// a plan of it rolls it under the lock, so that roll finds next to nothing left to sync.
    pub(super) fn appending(&self) -> (u64, Arc<fs::File>) {
        (self.active, self.segment(self.active).file.clone())
    }

    pub(super) fn worn(&self) -> Vec<u64> {
        let mut worn: Vec<(bool, u64)> = self
            .segments
            .iter()
            .filter(|(_, segment)| segment.damaged.is_none())
            .filter_map(|(n, segment)| {
                let wasted = segment.dead > 0 && segment.dead >= segment.live;
                let unframed = segment.whole > 0;
                (wasted || unframed).then_some((!wasted, *n))
            })
            .collect();
        worn.sort_unstable();
        worn.into_iter().map(|(_, n)| n).collect()
    }

    pub(super) fn plan(&mut self, n: u64, budget: u64, whole: u64) -> Result<Plan> {
        if n == self.active {
            self.roll()?;
        }
        let records: Vec<(BlobId, Logged)> = self
            .segment(n)
            .held
            .values()
            .filter_map(|slot| match self.index.entry(*slot) {
                (id, Held::Logged(logged)) if logged.segment == n => Some((*id, *logged)),
                _ => None,
            })
            .collect();
        let mut bytes = 0u64;
        let mut taken = Vec::new();
        let fits =
            |bytes: u64, size: u64| bytes + size <= budget || (bytes == 0 && budget == whole);
        for (id, logged) in records {
            let copied = logged.size() + logged.grows();
            if !fits(bytes, copied) {
                break;
            }
            bytes += copied;
            let kind = self.kinds[logged.kind as usize].clone();
            taken.push((id, logged, kind));
        }
        let mut tombs = Vec::new();
        let mut tombs_all_taken = false;
        let records_all_taken = taken.len() as u64 == self.segment(n).records;
        if records_all_taken {
            let kept: Vec<(Put, u64, u64)> = self
                .segment(n)
                .kept_tombs
                .values()
                .filter_map(|slot| {
                    let (put, kept) = self.tombs.entry(*slot);
                    let needed_here = kept.segment == n && !kept.targets.is_empty();
                    needed_here.then_some((*put, kept.at, kept.size))
                })
                .collect();
            let needed = kept.len();
            for (put, at, size) in kept {
                if !fits(bytes, size) {
                    break;
                }
                bytes += size;
                tombs.push((put, at, size));
            }
            tombs_all_taken = tombs.len() == needed;
        }
        Ok(Plan {
            segment: n,
            file: self.segment(n).file.clone(),
            records: taken,
            tombs,
            bytes,
            drains: tombs_all_taken,
        })
    }

    fn written(&mut self, copier: &mut Copier) {
        for (n, (file, len)) in copier.written() {
            self.segments
                .entry(n)
                .and_modify(|segment| segment.len = len)
                .or_insert_with(|| Segment::opened(file, len, Stream::Copied));
            self.copied.insert(n);
        }
        self.copying = copier.active();
    }

    pub(super) fn land(&mut self, round: Round, copier: &mut Copier) -> Landed {
        self.written(copier);
        for logged in round.spoiled {
            self.damage(logged.segment, logged.at);
        }
        for (id, from, copy) in round.records {
            let new_delta = from.base.is_none() && copy.base.is_some();
            let base_held = copy.base.is_none_or(|base| {
                let held = matches!(self.index.get(&base), Some(Held::Logged(_)));
                base != id && held
            });
            let still = matches!(self.index.get(&id), Some(Held::Logged(now)) if *now == from)
                && (!new_delta || base_held);
            match still {
                true => self.held(id, copy),
                false => {
                    self.segment_mut(copy.segment).dead += copy.size();
                    self.stray(id, copy.origin, copy.segment);
                }
            }
        }
        for (put, from_segment, from_at, segment, at) in round.tombs {
            self.landed_tomb(put, (from_segment, from_at), (segment, at));
        }
        let mut unlink = Vec::new();
        for (id, kind, copy, path) in round.moved {
            let copy = Logged {
                kind: self.kind(&kind),
                ..copy
            };
            let fresh = path.is_file() && !self.holds(&id);
            match fresh {
                true => self.held(id, copy),
                false => {
                    self.segment_mut(copy.segment).dead += copy.size();
                    self.stray(id, copy.origin, copy.segment);
                }
            }
            if self.holds(&id) {
                unlink.push(path);
            }
        }
        let mut drained = Vec::new();
        for n in round.sources {
            if self.drained(n) {
                drained.push(self.retire(n));
            }
        }
        Landed { drained, unlink }
    }

    pub(super) fn strays(&mut self, round: Round, copier: &mut Copier) {
        self.written(copier);
        let copies = round.records.into_iter().map(|(id, _, copy)| (id, copy));
        let moved = round.moved.into_iter().map(|(id, _, copy, _)| (id, copy));
        for (id, copy) in copies.chain(moved) {
            self.segment_mut(copy.segment).dead += copy.size();
            self.stray(id, copy.origin, copy.segment);
        }
    }

    fn landed_tomb(&mut self, put: Put, from: (u64, u64), to: (u64, u64)) {
        let Some(slot) = self.tombs.slot(&put) else {
            return;
        };
        let kept = self.tombs.entry(slot).1;
        let size = kept.size;
        let moves = (kept.segment, kept.at) == from && !kept.targets.is_empty();
        if !moves {
            self.segment_mut(to.0).dead += size;
            return;
        }
        let was = kept.clone();
        self.unindex_tomb(slot, &was);
        let kept = self.tombs.entry_mut(slot).1;
        kept.segment = to.0;
        kept.at = to.1;
        kept.targets.retain(|target| *target != to.0);
        let needed = !kept.targets.is_empty();
        self.index_tomb(slot);
        let old = self.segment_mut(from.0);
        old.live = old.live.saturating_sub(size);
        old.dead += size;
        old.tombs -= 1;
        let new = self.segment_mut(to.0);
        match needed {
            true => {
                new.live += size;
                new.tombs += 1;
            }
            false => new.dead += size,
        }
    }

    fn drained(&self, n: u64) -> bool {
        let Some(segment) = self.segments.get(&n) else {
            return false;
        };
        let empty = segment.records == 0 && segment.tombs == 0;
        let open = n == self.active || Some(n) == self.copying;
        empty && segment.damaged.is_none() && !open
    }

    fn retire(&mut self, n: u64) -> PathBuf {
        let retired = self.segments.remove(&n);
        self.applied.remove(&n);
        self.copied.remove(&n);
        self.dirty.remove(&n);
        let Some(retired) = retired else {
            return self.path(n);
        };
        for slot in &retired.left_by {
            let emptied = self.left.get_mut(slot).is_some_and(|left| {
                left.retain(|segment| *segment != n);
                left.is_empty()
            });
            if emptied {
                self.left.remove(slot);
            }
        }
        for slot in retired.kept_tombs.values() {
            let (_, kept) = self.tombs.take(*slot);
            for target in &kept.targets {
                if let Some(target) = self.segments.get_mut(target) {
                    target.targeted_by.remove(slot);
                }
            }
        }
        let mut freed = Vec::new();
        for slot in &retired.targeted_by {
            let kept = self.tombs.entry_mut(*slot).1;
            let had = !kept.targets.is_empty();
            kept.targets.retain(|target| *target != n);
            let freed_now = had && kept.targets.is_empty();
            if freed_now {
                freed.push((kept.segment, kept.size));
            }
        }
        for (segment, size) in freed {
            let segment = self.segment_mut(segment);
            segment.live = segment.live.saturating_sub(size);
            segment.dead += size;
            segment.tombs -= 1;
        }
        self.path(n)
    }

    #[cfg(test)]
    pub(super) fn segment_of(&self, id: &BlobId) -> Option<u64> {
        match self.index.get(id)? {
            Held::Logged(logged) => Some(logged.segment),
            Held::Framed { .. } => None,
        }
    }

    #[cfg(test)]
    pub(super) fn tomb_of(&self, id: &BlobId) -> Option<(u64, Vec<u64>)> {
        self.tombs
            .iter()
            .find(|((tombed, _), _)| tombed == id)
            .map(|(_, kept)| (kept.segment, kept.targets.clone()))
    }

    #[cfg(test)]
    pub(super) fn indexed(&self) -> Indexed {
        let mut from_maps = BTreeSet::new();
        let mut from_segments = BTreeSet::new();
        for (id, held) in self.index.iter() {
            if let Held::Logged(logged) = held {
                from_maps.insert(format!("record {} {} {id:?}", logged.segment, logged.at));
            }
        }
        for (put, kept) in self.tombs.iter() {
            from_maps.insert(format!("tomb {} {} {put:?}", kept.segment, kept.at));
            for target in &kept.targets {
                from_maps.insert(format!("target {target} {put:?}"));
            }
        }
        for (slot, left) in &self.left {
            let (id, _) = self.index.entry(*slot);
            for segment in left {
                from_maps.insert(format!("left {segment} {id:?}"));
            }
        }
        for (n, segment) in &self.segments {
            for (at, slot) in &segment.held {
                let (id, _) = self.index.entry(*slot);
                from_segments.insert(format!("record {n} {at} {id:?}"));
            }
            for (at, slot) in &segment.kept_tombs {
                let (put, _) = self.tombs.entry(*slot);
                from_segments.insert(format!("tomb {n} {at} {put:?}"));
            }
            for slot in &segment.targeted_by {
                let (put, _) = self.tombs.entry(*slot);
                from_segments.insert(format!("target {n} {put:?}"));
            }
            for slot in &segment.left_by {
                let (id, _) = self.index.entry(*slot);
                from_segments.insert(format!("left {n} {id:?}"));
            }
        }
        let count = |kind: &str| {
            from_maps
                .iter()
                .filter(|line| line.starts_with(kind))
                .count()
        };
        Indexed {
            tombs: count("tomb "),
            targets: count("target "),
            disagreements: from_maps
                .symmetric_difference(&from_segments)
                .cloned()
                .collect(),
        }
    }

    pub(super) fn dirty(&mut self) -> (Vec<Arc<fs::File>>, bool) {
        let dirty = std::mem::take(&mut self.dirty);
        let files = dirty
            .into_iter()
            .filter_map(|n| self.segments.get(&n))
            .map(|segment| segment.file.clone())
            .collect();
        (files, std::mem::take(&mut self.made))
    }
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

/// What one refill took: the records, how many segments it visited, and whether it reached
/// both streams' ends.
#[derive(Debug, Default)]
pub(super) struct Page {
    pub(super) ids: Vec<BlobId>,
    pub(super) examined: usize,
    pub(super) ended: bool,
}

/// Where packing has read each stream to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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

#[cfg(test)]
mod heads_tests {
    use super::*;

    #[test]
    fn kept_heads_are_read_only_under_this_builds_layout() {
        let dir = tempfile::tempdir().unwrap();
        let kept = Heads {
            len: 5,
            damaged: Some(3),
            records: Vec::new(),
            tombs: Vec::new(),
        };
        write_heads(dir.path(), 1, &kept).unwrap();
        let read = read_heads(dir.path(), 1).unwrap().unwrap();
        assert_eq!((read.len, read.damaged), (5, Some(3)));
        let mut older = b"segment heads 0\n".to_vec();
        older.extend_from_slice(&borsh::to_vec(&kept).unwrap());
        let sum = crc32fast::hash(&older);
        older.extend_from_slice(&sum.to_le_bytes());
        fs::write(dir.path().join("1"), &older).unwrap();
        assert!(read_heads(dir.path(), 1).unwrap().is_none());
    }
}
