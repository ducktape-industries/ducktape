// The pack pass: off the apply path, on the tidy thread, a bounded batch of records at a time is
// read whole, fingerprinted, and rewritten as a zstd delta against a similar record already held
// where that saves at least a tenth. A blob's id, kind and bytes never change: a delta is only how
// this node keeps them, and every read reconstructs and checks the original frame.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use abi::BlobId;

/// The longest chain a pack writes; reads refuse past `READ_DEPTH`.
pub(super) const PACK_DEPTH: u32 = 10;
pub(super) const READ_DEPTH: u32 = 16;
pub(super) const LEVEL: i32 = 9;
/// Frame bytes one pack call reads.
pub(super) const BUDGET: u64 = 2 << 20;
/// Wall time one pack call spends past its first record at most, so the call the host's wake
/// starts after a commit ends well inside the gap before the next block.
pub(super) const TIME: Duration = Duration::from_millis(200);
/// Records smaller than this stay whole.
pub(super) const MIN_LEN: usize = 256;
/// Records longer than this stay whole, and a delta longer than this goes back whole: a large blob
/// is read by ranges, which a whole record answers from one frame and a delta only by rebuilding
/// all of it through its chain.
pub(super) const MAX_LEN: usize = 1 << 20;
const PRINTS: usize = 16;
const PER_PRINT: usize = 8;
pub(super) const TRIES: usize = 4;
/// Records a refill takes from the log, under its lock, at most.
pub(super) const REFILL: usize = 1024;
/// Fingerprint keys a packer remembers at most, bounding its memory.
const MAX_KEYS: usize = 4 << 20;

#[derive(Default)]
pub struct Packer {
    pub(super) queue: VecDeque<BlobId>,
    /// Where the last refill ended in each stream.
    pub(super) cursor: super::segments::Cursor,
    /// Whether the last refill reached the log's end.
    pub(super) exhausted: bool,
    pub(super) seen: HashSet<BlobId>,
    /// The wall time a call spends past its first record; `TIME` when none.
    pub(super) time: Option<Duration>,
    /// The longest frame a call packs; `MAX_LEN` when none.
    pub(super) max_len: Option<usize>,
    slots: Vec<BlobId>,
    index: HashMap<u64, Vec<u32>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Packed {
    /// Frame bytes read.
    pub read: u64,
    /// Records rewritten as deltas.
    pub packed: u64,
    /// Bytes those deltas take, against `replaced`, what their whole records took.
    pub written: u64,
    pub replaced: u64,
    /// Whether records remain for the next call.
    pub more: bool,
}

impl Packer {
    pub fn new() -> Packer {
        Packer::default()
    }

    /// The held records sharing the most fingerprints with `prints`, best first.
    pub(super) fn candidates(&self, prints: &[u64]) -> Vec<BlobId> {
        let mut score: HashMap<u32, u32> = HashMap::new();
        for print in prints {
            for slot in self.index.get(print).into_iter().flatten() {
                *score.entry(*slot).or_default() += 1;
            }
        }
        let mut ranked: Vec<(u32, u32)> = score.into_iter().collect();
        ranked.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(b.0.cmp(&a.0)));
        ranked
            .into_iter()
            .take(TRIES)
            .map(|(slot, _)| self.slots[slot as usize])
            .collect()
    }

    pub(super) fn remember(&mut self, id: BlobId, prints: &[u64]) {
        let full = self.index.len() >= MAX_KEYS;
        let slot = self.slots.len() as u32;
        self.slots.push(id);
        for print in prints {
            let known = self.index.contains_key(print);
            if full && !known {
                continue;
            }
            let slots = self.index.entry(*print).or_default();
            if slots.len() == PER_PRINT {
                slots.remove(0);
            }
            slots.push(slot);
        }
    }
}

/// The smallest hashes of `framed`'s lines (NUL-separated entries for a git tree), keyed by
/// kind: two versions of one file share most of them.
pub(super) fn prints(kind: &str, framed: &[u8]) -> Vec<u64> {
    let keyed = u64::from(crc32fast::hash(kind.as_bytes())) << 32;
    let body = match framed.iter().position(|&b| b == 0) {
        Some(nul) => &framed[nul + 1..],
        None => framed,
    };
    let sep = if kind == "tree" { 0 } else { b'\n' };
    let mut hashes: Vec<u32> = body
        .split(|&b| b == sep)
        .filter(|line| line.len() > 2)
        .map(crc32fast::hash)
        .collect();
    hashes.sort_unstable();
    hashes.dedup();
    hashes.truncate(PRINTS);
    hashes
        .into_iter()
        .map(|hash| keyed | u64::from(hash))
        .collect()
}

/// Bytes of rebuilt base frames a store keeps, so reading many deltas on one base rebuilds that
/// base once. An id names its bytes for good, so an entry never goes stale.
const CACHED: usize = 64 << 20;

#[derive(Default)]
pub(super) struct Bases {
    frames: HashMap<BlobId, Arc<Vec<u8>>>,
    order: VecDeque<BlobId>,
    bytes: usize,
}

impl Bases {
    pub(super) fn get(&self, id: &BlobId) -> Option<Arc<Vec<u8>>> {
        self.frames.get(id).cloned()
    }

    pub(super) fn keep(&mut self, id: BlobId, framed: Arc<Vec<u8>>) {
        if framed.len() > CACHED / 4 || self.frames.contains_key(&id) {
            return;
        }
        self.bytes += framed.len();
        self.frames.insert(id, framed);
        self.order.push_back(id);
        while self.bytes > CACHED {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if let Some(gone) = self.frames.remove(&old) {
                self.bytes -= gone.len();
            }
        }
    }
}
