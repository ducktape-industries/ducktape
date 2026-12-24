// The pack pass: off the apply path, on the tidy thread, records are read a bounded batch at a time,
// fingerprinted, and rewritten as a zstd delta where that saves a tenth, on bases in proportion to it, for a
// run pays by a blob's length; it lands only once it rebuilds the frame exactly, so a read trusts it.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};

use abi::BlobId;

/// The longest chain a pack writes; reads refuse past `READ_DEPTH`.
pub(super) const PACK_DEPTH: u32 = 10;
pub(super) const READ_DEPTH: u32 = 16;
pub(super) const LEVEL: i32 = 9;
/// Frame bytes one pack call reads.
pub(super) const BUDGET: u64 = 2 << 20;
/// Records smaller than this stay whole.
pub(super) const MIN_LEN: usize = 256;
/// Records longer than this stay whole, and a delta longer than this goes back whole: a large blob
/// is read by ranges, which a whole record answers from one frame and a delta only by rebuilding
/// all of it through its chain.
pub(super) const MAX_LEN: usize = 1 << 20;
const PRINTS: usize = 16;
const PER_PRINT: usize = 8;
const SLOTS: usize = 1 << 18;
const REMEMBERED: usize = SLOTS * PER_PRINT / PRINTS;
pub(super) const TRIES: usize = 4;
/// Records a refill takes from the log, under its lock, at most.
pub(super) const REFILL: usize = 1024;

/// What one packer goes by from call to call. The records it remembers are a ring of the newest
/// `REMEMBERED`, and each slot of `table` a ring of the last records with a fingerprint that falls
/// there, so what it holds never grows. Two fingerprints may share a slot, and a slot may name a
/// record's place a newer one took: either only offers a base the delta then does not pay for.
pub struct Packer {
    pub(super) queue: VecDeque<BlobId>,
    /// Where the last refill ended in each stream.
    pub(super) cursor: super::segments::Cursor,
    /// Whether the last refill reached the log's end.
    pub(super) exhausted: bool,
    pub(super) budget: Option<u64>,
    pub(super) fit: Fit,
    pub(super) seen: HashSet<BlobId>,
    records: Vec<BlobId>,
    next: usize,
    table: Vec<[u32; PER_PRINT]>,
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

/// Which blobs are kept as deltas: none longer than `longest`, nor on over `times` their own bytes.
#[derive(Clone, Copy)]
pub(super) struct Fit {
    pub(super) longest: u64,
    pub(super) times: u64,
}

impl Default for Fit {
    fn default() -> Fit {
        Fit {
            longest: MAX_LEN as u64,
            times: u64::from(READ_DEPTH),
        }
    }
}

impl Fit {
    pub(super) fn takes(self, len: u64, bytes_under: u64) -> bool {
        let short = len <= self.longest;
        let in_proportion = bytes_under <= self.times.saturating_mul(len);
        short && in_proportion
    }
}

/// What one call laid whole, and whether it left copies it has not judged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Refitted {
    pub(super) whole: u64,
    pub(super) more: bool,
}

impl Default for Packer {
    fn default() -> Packer {
        Packer::new()
    }
}

impl Packer {
    pub fn new() -> Packer {
        Packer {
            queue: VecDeque::new(),
            cursor: super::segments::Cursor::default(),
            exhausted: false,
            budget: None,
            fit: Fit::default(),
            seen: HashSet::new(),
            records: Vec::new(),
            next: 0,
            table: vec![[0; PER_PRINT]; SLOTS],
        }
    }

    /// The remembered records sharing the most fingerprints with `prints`, best first, the newest
    /// of equals.
    pub(super) fn candidates(&self, prints: &[u64]) -> Vec<BlobId> {
        let mut score: HashMap<u32, u32> = HashMap::new();
        for print in prints {
            for named in self.table[slot_of(*print)] {
                *score.entry(named).or_default() += 1;
            }
        }
        score.remove(&0);
        let age = |named: u32| (self.next + REMEMBERED - named as usize) % REMEMBERED;
        let mut ranked: Vec<(u32, u32)> = score.into_iter().collect();
        ranked.sort_unstable_by_key(|(named, shared)| (Reverse(*shared), age(*named)));
        ranked
            .into_iter()
            .take(TRIES)
            .map(|(named, _)| self.records[named as usize - 1])
            .collect()
    }

    pub(super) fn remember(&mut self, id: BlobId, prints: &[u64]) {
        let place = self.next;
        match self.records.get_mut(place) {
            Some(oldest) => {
                self.seen.remove(&std::mem::replace(oldest, id));
            }
            None => self.records.push(id),
        }
        self.seen.insert(id);
        self.next = (place + 1) % REMEMBERED;
        for print in prints {
            let slot = &mut self.table[slot_of(*print)];
            slot.rotate_left(1);
            slot[PER_PRINT - 1] = place as u32 + 1;
        }
    }
}

fn slot_of(print: u64) -> usize {
    (print ^ (print >> 32)) as usize % SLOTS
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

#[cfg(test)]
mod tests {
    use abi::HashKind;

    use super::*;

    fn id(n: usize) -> BlobId {
        crate::id_of(HashKind::Sha256, &n.to_le_bytes()).unwrap()
    }

    #[test]
    fn a_packer_holds_no_more_however_many_records_it_reads_and_offers_the_newest() {
        let mut packer = Packer::new();
        let shared = [7u64, 1 << 20, 3 << 30];
        for n in 0..REMEMBERED + 3 {
            let prints = [shared[0], shared[1], shared[2], n as u64 * 0x9e37_79b9];
            packer.remember(id(n), &prints);
        }
        assert_eq!(packer.records.len(), REMEMBERED);
        assert_eq!(packer.seen.len(), REMEMBERED);
        assert_eq!(packer.table.len(), SLOTS);
        assert!(!packer.seen.contains(&id(2)) && packer.seen.contains(&id(3)));
        let last = REMEMBERED + 2;
        let newest: Vec<BlobId> = (0..TRIES).map(|back| id(last - back)).collect();
        assert_eq!(packer.candidates(&shared), newest);
        assert!(Packer::new().candidates(&shared).is_empty());
    }
}
