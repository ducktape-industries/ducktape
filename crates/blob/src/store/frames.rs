// A blob larger than a segment, stored as its own file: independent zstd frames of its framed bytes,
// each with a checksum of what it decodes to, and an index of the frames at the file's end, so a
// range read decodes only the frames that cover it.

use std::fs;
use std::io::{Read, Write as _};
use std::path::Path;
use std::sync::Arc;

use abi::{BlobHeader, BlobId};
use borsh::{BorshDeserialize, BorshSerialize};

use super::{Decoded, Error, Piece, Result, framed_len, read_at, stored, window};
use crate::{Hasher, parse_header};

#[cfg(feature = "testkit")]
#[derive(Debug, PartialEq, Eq)]
pub enum FrameStep {
    Encoding,
    Written,
    Synced,
}

#[cfg(feature = "testkit")]
thread_local! {
    static STEP: std::cell::Cell<Option<fn(FrameStep)>> = const { std::cell::Cell::new(None) };
}

#[cfg(feature = "testkit")]
pub fn on_frame(tell: Option<fn(FrameStep)>) {
    STEP.set(tell);
}

#[cfg(feature = "testkit")]
fn step(at: FrameStep) {
    if let Some(tell) = STEP.get() {
        tell(at);
    }
}

const MAGIC: [u8; 8] = *b"dtframe1";
const TAIL: u64 = 16;

#[derive(BorshSerialize, BorshDeserialize)]
struct Index {
    id: BlobId,
    kind: String,
    len: u64,
    frame: u64,
    frames: Vec<Frame>,
}

#[derive(Clone, Copy, BorshSerialize, BorshDeserialize)]
struct Frame {
    at: u64,
    encoded: u64,
    crc: u32,
}

pub(super) struct Frames {
    file: fs::File,
    index: Index,
}

pub(super) fn write(
    path: &Path,
    id: BlobId,
    mut source: impl Read,
    framed: u64,
    frame: u64,
) -> Result<(String, u64)> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    let mut hasher = Hasher::new(id.kind());
    let mut frames = Vec::new();
    let mut chunk = vec![0u8; frame as usize];
    let mut head = None;
    let mut at = 0u64;
    let mut left = framed;
    while left > 0 {
        let piece = &mut chunk[..left.min(frame) as usize];
        source.read_exact(piece)?;
        let piece = &*piece;
        if head.is_none() {
            head = Some(header_in(&id, piece)?);
        }
        #[cfg(feature = "testkit")]
        step(FrameStep::Encoding);
        hasher.update(piece);
        let encoded = zstd::bulk::compress(piece, zstd::DEFAULT_COMPRESSION_LEVEL)?;
        disk::cpus::storing(|| {
            file.write_all(&encoded)?;
            #[cfg(feature = "testkit")]
            step(FrameStep::Written);
            Ok::<_, std::io::Error>(())
        })?;
        frames.push(Frame {
            at,
            encoded: encoded.len() as u64,
            crc: crc32fast::hash(piece),
        });
        at += encoded.len() as u64;
        left -= piece.len() as u64;
    }
    let named = hasher.finish()? == id;
    if !named {
        return Err(Error::Corrupt(id, "its bytes do not hash to its id".into()));
    }
    let header = head.ok_or_else(|| Error::Corrupt(id, "it has no bytes".into()))?;
    let sized = framed_len(&header.kind, header.len) == framed;
    if !sized {
        return Err(Error::Corrupt(
            id,
            "its header disagrees with its length".into(),
        ));
    }
    let index = borsh::to_vec(&Index {
        id,
        kind: header.kind.clone(),
        len: header.len,
        frame,
        frames,
    })?;
    let crc = crc32fast::hash(&index);
    disk::cpus::storing(|| {
        file.write_all(&index)?;
        file.write_all(&(index.len() as u32).to_le_bytes())?;
        file.write_all(&crc.to_le_bytes())?;
        file.write_all(&MAGIC)?;
        file.sync_data()?;
        #[cfg(feature = "testkit")]
        step(FrameStep::Synced);
        Ok::<_, std::io::Error>(())
    })?;
    Ok((header.kind, header.len))
}

fn header_in(id: &BlobId, piece: &[u8]) -> Result<BlobHeader> {
    let nul = piece
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(|| Error::Corrupt(*id, "its first frame holds no header".into()))?;
    parse_header(&piece[..nul])
        .ok_or_else(|| Error::Corrupt(*id, "its header does not parse".into()))
}

impl Frames {
    pub(super) fn open(path: &Path, id: &BlobId) -> Result<Option<Frames>> {
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let corrupt = |why: &str| Error::Corrupt(*id, format!("its frame index {why}"));
        let len = file.metadata()?.len();
        if len < TAIL {
            return Err(corrupt("is missing"));
        }
        let mut tail = [0u8; TAIL as usize];
        stored(id, read_at(&file, &mut tail, len - TAIL))?;
        let marked = tail[8..] == MAGIC;
        if !marked {
            return Err(corrupt("is missing"));
        }
        let index_len = u64::from(u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]));
        let crc = u32::from_le_bytes([tail[4], tail[5], tail[6], tail[7]]);
        let fits = index_len + TAIL <= len;
        if !fits {
            return Err(corrupt("runs past the file"));
        }
        let mut bytes = vec![0u8; index_len as usize];
        stored(id, read_at(&file, &mut bytes, len - TAIL - index_len))?;
        let intact = crc32fast::hash(&bytes) == crc;
        if !intact {
            return Err(corrupt("disagrees with its checksum"));
        }
        let index: Index = borsh::from_slice(&bytes).map_err(|_| corrupt("does not decode"))?;
        let names_it = index.id == *id;
        if !names_it {
            return Err(corrupt("names another blob"));
        }
        let framed = framed_len(&index.kind, index.len);
        let counted = index.frame > 0 && index.frames.len() as u64 == framed.div_ceil(index.frame);
        if !counted {
            return Err(corrupt("does not cover the blob"));
        }
        Ok(Some(Frames { file, index }))
    }

    pub(super) fn framed_len(&self) -> u64 {
        framed_len(&self.index.kind, self.index.len)
    }

    fn decode(&self, n: usize) -> Result<Vec<u8>> {
        let id = self.index.id;
        let frame = self.index.frames[n];
        let mut encoded = vec![0u8; frame.encoded as usize];
        stored(&id, read_at(&self.file, &mut encoded, frame.at))?;
        let start = n as u64 * self.index.frame;
        let want = (self.framed_len() - start).min(self.index.frame);
        let decoded = zstd::bulk::decompress(&encoded, want as usize)
            .map_err(|error| Error::Corrupt(id, format!("frame {n} does not decode: {error}")))?;
        super::inflated(decoded.len());
        let intact = decoded.len() as u64 == want && crc32fast::hash(&decoded) == frame.crc;
        if !intact {
            return Err(Error::Corrupt(
                id,
                format!("frame {n} disagrees with its checksum"),
            ));
        }
        Ok(decoded)
    }

    pub(super) fn tail_at(&self, at: u64) -> Result<Vec<u8>> {
        let n = at / self.index.frame;
        let mut decoded = self.decode(n as usize)?;
        Ok(decoded.split_off((at - n * self.index.frame) as usize))
    }

    fn piece(&self, n: u64, kept: &Decoded) -> Result<Arc<Vec<u8>>> {
        let piece = Piece::Frame {
            size: self.index.frame,
            n,
        };
        kept.piece(&self.index.id, piece, || self.decode(n as usize))
    }

    fn range(&self, from: u64, to: u64, kept: &Decoded) -> Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity((to - from) as usize);
        let mut at = from;
        while at < to {
            let n = at / self.index.frame;
            let decoded = self.piece(n, kept)?;
            let skip = (at - n * self.index.frame) as usize;
            let take = (decoded.len() - skip).min((to - at) as usize);
            bytes.extend_from_slice(&decoded[skip..skip + take]);
            at += take as u64;
        }
        Ok(bytes)
    }
}

pub(super) fn whole(path: &Path, id: &BlobId) -> Result<Option<Vec<u8>>> {
    let Some(frames) = Frames::open(path, id)? else {
        return Ok(None);
    };
    let mut framed = Vec::with_capacity(frames.framed_len() as usize);
    for n in 0..frames.index.frames.len() {
        framed.extend(frames.decode(n)?);
    }
    Ok(Some(framed))
}

pub(super) fn sound(path: &Path, id: &BlobId) -> Result<()> {
    if let Some(frames) = Frames::open(path, id)? {
        for n in 0..frames.index.frames.len() {
            frames.decode(n)?;
        }
    }
    Ok(())
}

pub(super) fn read(
    path: &Path,
    id: &BlobId,
    offset: u64,
    want: u64,
    kept: &Decoded,
) -> Result<Option<Vec<u8>>> {
    let Some(frames) = Frames::open(path, id)? else {
        return Ok(None);
    };
    let head = frames.framed_len() - frames.index.len;
    let (start, end) = window(frames.index.len, offset, want);
    frames.range(head + start, head + end, kept).map(Some)
}

pub(super) fn header(path: &Path, id: &BlobId) -> Result<Option<(String, u64)>> {
    let frames = Frames::open(path, id)?;
    Ok(frames.map(|frames| (frames.index.kind, frames.index.len)))
}
