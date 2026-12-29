//! What became of each op that waits past its own run, for whoever signed it: that it waits still, or
//! how it ended, kept until its end is a window of blocks old. The rows follow the blocks one after
//! another. A block that does not come right after the last one they followed drops them all, since an
//! end may have passed between the two that this node never heard.
use std::collections::BTreeMap;

use abi::kernel::awaits::FrameId;
use abi::{Outcome, Refusal};
use borsh::{BorshDeserialize, BorshSerialize};
use fluent31::WriteBatch;
use host::SubmissionId;
use stored::Stored;

use super::{History, WINDOW, height_of};
use crate::wire::TxEnd;
use crate::{Error, Result};

/// The frame an op waits in, and the op's hash.
const WAITS: &[u8] = b"w/";
/// An op's hash, and what became of it.
const END: &[u8] = b"e/";
/// A height, and the hashes of the ops that ended there.
const ENDED_AT: &[u8] = b"u/";
const FOLLOWED: &[u8] = b"f/followed";

/// The ops of one block that wait past their run, by the frame each waits in, and how the frames nobody
/// waits on ended in it.
pub(crate) struct Outlasting {
    pub(crate) waits: BTreeMap<FrameId, SubmissionId>,
    pub(crate) ended: BTreeMap<FrameId, Outcome>,
}

#[derive(BorshSerialize, BorshDeserialize)]
enum Kept {
    Waits,
    Applied {
        height: u64,
        output: Vec<u8>,
    },
    Rejected {
        height: u64,
        reason: String,
        sentence: String,
    },
}

impl Stored for Kept {
    const RECORD: &'static str = "what became of an op that waits";
}

impl Kept {
    fn ended(height: u64, outcome: Outcome) -> Kept {
        match outcome {
            Outcome::Applied { output } => Kept::Applied { height, output },
            Outcome::Rejected(Refusal { reason, sentence }) => Kept::Rejected {
                height,
                reason,
                sentence,
            },
        }
    }
}

impl From<Kept> for TxEnd {
    fn from(kept: Kept) -> TxEnd {
        match kept {
            Kept::Waits => TxEnd::Waits,
            Kept::Applied { height, output } => TxEnd::Ended {
                height,
                outcome: Outcome::Applied { output },
            },
            Kept::Rejected {
                height,
                reason,
                sentence,
            } => TxEnd::Ended {
                height,
                outcome: Outcome::Rejected(Refusal { reason, sentence }),
            },
        }
    }
}

impl History {
    pub(crate) fn end(&self, hash: SubmissionId) -> Result<Option<TxEnd>> {
        let kept = self.db.get(&end_key(&hash))?;
        let kept: Option<Kept> = kept.map(|row| stored::decode(&row)).transpose()?;
        Ok(kept.map(TxEnd::from))
    }

    pub(super) fn follow(
        &self,
        batch: &mut WriteBatch,
        height: u64,
        outlasting: Outlasting,
    ) -> Result<()> {
        let Outlasting { mut waits, ended } = outlasting;
        let followed = self.db.get(FOLLOWED)?;
        let followed = followed.map(|height| height_of(&height)).transpose()?;
        let comes_next = followed.is_some_and(|followed| followed + 1 == height);
        if !comes_next {
            self.drop_ends(batch)?;
        }
        let mut hashes: Vec<SubmissionId> = Vec::new();
        for (frame, outcome) in ended {
            let hash = match waits.remove(&frame) {
                Some(hash) => Some(hash),
                None if comes_next => self.op_in(frame)?,
                None => None,
            };
            let Some(hash) = hash else {
                continue;
            };
            batch.delete(waits_key(frame));
            batch.put(
                end_key(&hash),
                stored::encode(&Kept::ended(height, outcome)),
            );
            hashes.push(hash);
        }
        if !hashes.is_empty() {
            batch.put(ended_key(height), abi::encode(&hashes));
        }
        for (frame, hash) in waits {
            batch.put(waits_key(frame), abi::encode(&hash));
            batch.put(end_key(&hash), stored::encode(&Kept::Waits));
        }
        if let Some(past) = height.checked_sub(WINDOW + 1) {
            self.forget_ends(batch, past)?;
        }
        batch.put(FOLLOWED.to_vec(), height.to_be_bytes());
        Ok(())
    }

    fn op_in(&self, frame: FrameId) -> Result<Option<SubmissionId>> {
        let row = self.db.get(&waits_key(frame))?;
        row.map(|hash| read(&hash)).transpose()
    }

    fn forget_ends(&self, batch: &mut WriteBatch, height: u64) -> Result<()> {
        let key = ended_key(height);
        let Some(row) = self.db.get(&key)? else {
            return Ok(());
        };
        let hashes: Vec<SubmissionId> = read(&row)?;
        for hash in hashes {
            batch.delete(end_key(&hash));
        }
        batch.delete(key);
        Ok(())
    }

    fn drop_ends(&self, batch: &mut WriteBatch) -> Result<()> {
        for rows in [WAITS, END, ENDED_AT] {
            let past = abi::prefix_end(rows);
            for row in self.db.iter(Some(rows), past.as_deref(), false)? {
                let (key, _) = row?;
                batch.delete(key);
            }
        }
        Ok(())
    }
}

fn read<T: BorshDeserialize>(row: &[u8]) -> Result<T> {
    abi::decode(row).map_err(|refusal| {
        let sentence = refusal.sentence;
        Error::Corrupt(format!(
            "a row of the ops that wait does not decode: {sentence}"
        ))
    })
}

fn waits_key(frame: FrameId) -> Vec<u8> {
    [WAITS, &frame.to_be_bytes()].concat()
}

fn end_key(hash: &SubmissionId) -> Vec<u8> {
    [END, hash.as_slice()].concat()
}

fn ended_key(height: u64) -> Vec<u8> {
    [ENDED_AT, &height.to_be_bytes()].concat()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{Row, Summary};
    use crate::wire::Finalized;

    const HASH: SubmissionId = [7; 32];
    const FRAME: FrameId = 3;

    fn keep(history: &History, height: u64, outlasting: Option<Outlasting>) {
        let block = Finalized {
            height,
            id: [0; 32],
            parent: [0; 32],
            time: 0,
            epoch: 0,
            proposer: None,
            txs: Vec::new(),
        };
        let row = Row {
            summary: Summary::of(&block, &[]),
            payloads: Vec::new(),
            outlasting,
        };
        history.keep(row).unwrap();
    }

    fn ran(waits: &[(FrameId, SubmissionId)], ended: &[(FrameId, Outcome)]) -> Option<Outlasting> {
        Some(Outlasting {
            waits: waits.iter().copied().collect(),
            ended: ended.iter().cloned().collect(),
        })
    }

    fn refused() -> Outcome {
        Outcome::Rejected(Refusal::new("trap", "the run spent its fuel"))
    }

    #[test]
    fn an_op_that_waits_is_told_so_and_then_how_it_ended_until_its_end_leaves_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(dir.path()).unwrap();
        keep(&history, 1, ran(&[(FRAME, HASH)], &[]));
        assert_eq!(history.end(HASH).unwrap(), Some(TxEnd::Waits));
        let another = ran(&[], &[(FRAME + 1, refused())]);
        keep(&history, 2, another);
        assert_eq!(history.end(HASH).unwrap(), Some(TxEnd::Waits));
        keep(&history, 3, ran(&[], &[(FRAME, refused())]));
        let ended = TxEnd::Ended {
            height: 3,
            outcome: refused(),
        };
        let past = 3 + WINDOW + 1;
        for height in 4..past {
            keep(&history, height, ran(&[], &[]));
        }
        assert_eq!(history.end(HASH).unwrap(), Some(ended));
        keep(&history, past, ran(&[], &[]));
        assert_eq!(history.end(HASH).unwrap(), None);
    }

    #[test]
    fn rows_an_earlier_release_wrote_read_and_go_on() {
        let dir = tempfile::tempdir().unwrap();
        let rows = include_str!("layout_1/ends.rows");
        let history = crate::history::layout_1::written_by_an_earlier_release(dir.path(), rows);
        assert_eq!(history.end(HASH).unwrap(), Some(TxEnd::Waits));
        let ended = |height| TxEnd::Ended {
            height,
            outcome: refused(),
        };
        assert_eq!(history.end([8; 32]).unwrap(), Some(ended(3)));
        keep(&history, 4, ran(&[], &[(FRAME, refused())]));
        assert_eq!(history.end(HASH).unwrap(), Some(ended(4)));
    }

    #[test]
    fn an_op_that_waits_and_ends_in_one_block_is_told_by_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(dir.path()).unwrap();
        let output = vec![1, 2];
        let applied = Outcome::Applied { output };
        keep(
            &history,
            1,
            ran(&[(FRAME, HASH)], &[(FRAME, applied.clone())]),
        );
        let ended = TxEnd::Ended {
            height: 1,
            outcome: applied,
        };
        assert_eq!(history.end(HASH).unwrap(), Some(ended));
    }

    #[test]
    fn a_node_that_missed_a_block_no_longer_says_that_an_op_waits() {
        for missed in [None, Some(None)] {
            let dir = tempfile::tempdir().unwrap();
            let history = History::open(dir.path()).unwrap();
            keep(&history, 1, ran(&[(FRAME, HASH)], &[]));
            if let Some(not_run) = missed {
                keep(&history, 2, not_run);
            }
            keep(&history, 3, ran(&[(FRAME + 9, [9; 32])], &[]));
            assert_eq!(history.end(HASH).unwrap(), None);
            assert_eq!(history.end([9; 32]).unwrap(), Some(TxEnd::Waits));
            keep(&history, 4, ran(&[], &[(FRAME, refused())]));
            assert_eq!(history.end(HASH).unwrap(), None);
        }
    }
}
