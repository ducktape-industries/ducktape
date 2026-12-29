// The block history this node keeps of its newest blocks, a window back from its tip, crosspond's
// epoch-close and epoch-opening records, which the window keeps, what became of the ops that wait past
// their run, and the signed evidence that outlives the window: each validator-set change and the first
// protocol decision. A read drops the store's lock before any I/O.

mod changes;
mod ends;
mod protocol;
mod summary;

pub(crate) use changes::Signing;
pub(crate) use changes::gathering::gathering;
pub(crate) use ends::Outlasting;
pub(crate) use summary::Summary;

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwapOption;
use disk::Table;
use fluent31::{Compression, Options, SyncMode, WriteBatch};

use crate::wire::Covers;
use crate::{Error, Result};

pub(crate) const DIR: &str = node_home::names::HISTORY;

const SUMMARY: &[u8] = b"s/";
const ID: &[u8] = b"i/";
const PLACE: &[u8] = b"t/";
const PAYLOAD: &[u8] = b"p/";
const CLOSE: &[u8] = b"c/";
const OPENING: &[u8] = b"o/";

pub(crate) const WINDOW: u64 = crate::wire::HISTORY_WINDOW;

/// A block to keep. `outlasting` is none for one this node did not run, which it takes on another's word.
pub(crate) struct Row {
    pub(crate) summary: Summary,
    pub(crate) payloads: Vec<Vec<u8>>,
    pub(crate) outlasting: Option<Outlasting>,
}

/// Where a transaction first landed, and the unbroken run of kept blocks that answer was read from.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) place: Option<(u64, u32)>,
    pub(crate) covers: Option<Covers>,
}

#[derive(Clone)]
pub(crate) struct History {
    db: Arc<Table>,
    span: Arc<ArcSwapOption<(u64, u64)>>,
    /// No block below this height is kept. The span may start above it, past blocks this node skipped.
    oldest: Arc<AtomicU64>,
    changed: Arc<ArcSwapOption<changes::Newest>>,
    parted: Arc<tokio::sync::Notify>,
}

impl History {
    pub(crate) fn open(dir: &Path) -> Result<History> {
        disk::reopened(|| History::read(dir), Error::of_a_table)
    }

    fn read(dir: &Path) -> Result<History> {
        let options = || Options {
            sync: SyncMode::Never,
            wasm_enabled: false,
            compression: Compression::Lz4,
            max_key_size: usize::MAX,
            max_value_size: usize::MAX,
            max_txn_write_bytes: usize::MAX,
            ..Options::default()
        };
        let db = Arc::new(Table::open(dir, options)?);
        let span = spanned(&db)?.map(Arc::new);
        let oldest = oldest(&db)?;
        let changed = changes::newest(&db)?.map(Arc::new);
        Ok(History {
            db,
            span: Arc::new(ArcSwapOption::new(span)),
            oldest: Arc::new(AtomicU64::new(oldest)),
            changed: Arc::new(ArcSwapOption::new(changed)),
            parted: Arc::default(),
        })
    }

    pub(crate) fn close(&self) -> Result<()> {
        Ok(self.db.flush()?)
    }

    pub(crate) fn settle(&self) -> Result<()> {
        Ok(self.db.sync()?)
    }

    pub(crate) fn has(&self, height: u64) -> Result<bool> {
        Ok(self.db.get(&summary_key(height))?.is_some())
    }

    pub(crate) fn keep(&self, row: Row) -> Result<()> {
        self.keep_with(row, || ())
    }

    pub(crate) fn keep_with(&self, row: Row, once_written: impl FnOnce()) -> Result<()> {
        let Row {
            summary,
            payloads,
            outlasting,
        } = row;
        let height = summary.height();
        let mut batch = WriteBatch::new();
        if let Some(outlasting) = outlasting {
            self.follow(&mut batch, height, outlasting)?;
        }
        let mut placed = HashSet::new();
        for (hash, position) in summary.landed() {
            let key = [PLACE, hash.as_slice()].concat();
            let landed_before = !placed.insert(hash) || self.db.get(&key)?.is_some();
            if landed_before {
                continue;
            }
            batch.put(key, abi::encode(&(height, position)));
        }
        for (position, payload) in payloads.into_iter().enumerate() {
            batch.put(payload_key(height, position as u32), payload);
        }
        batch.put([ID, summary.id().as_slice()].concat(), height.to_be_bytes());
        batch.put(summary_key(height), stored::encode(&summary));
        let oldest = self.oldest.load(Ordering::Relaxed).min(height);
        let window = height.saturating_sub(WINDOW);
        self.forgetting(&mut batch, oldest, window)?;
        if let Some((lowest, newest)) = self.span() {
            self.span
                .store(Some(Arc::new((lowest.max(window), newest))));
        }
        self.db.write(batch)?;
        self.oldest.store(oldest.max(window), Ordering::Relaxed);
        once_written();
        let (lowest, newest) = match self.span() {
            Some((lowest, newest)) if adjoins(height, lowest, newest) => {
                (lowest.min(height), newest.max(height))
            }
            Some(_) | None => (height, height),
        };
        self.span.store(Some(Arc::new((lowest, newest))));
        Ok(())
    }

    /// Every block kept below the window and not only the one this block moves out of it: a node that
    /// took a later state goes on past the heights it skipped.
    fn forgetting(&self, batch: &mut WriteBatch, oldest: u64, window: u64) -> Result<()> {
        if oldest >= window {
            return Ok(());
        }
        let (from, to) = (summary_key(oldest), summary_key(window));
        for row in self.db.iter(Some(&from), Some(&to), false)? {
            let (_, summary) = row?;
            self.forget(batch, &stored::decode(&summary)?)?;
        }
        Ok(())
    }

    fn forget(&self, batch: &mut WriteBatch, summary: &Summary) -> Result<()> {
        let height = summary.height();
        for (hash, position) in summary.landed() {
            let placed_here = self.place(hash)? == Some((height, position));
            if placed_here {
                batch.delete([PLACE, hash.as_slice()].concat());
            }
            batch.delete(payload_key(height, position));
        }
        batch.delete([ID, summary.id().as_slice()].concat());
        batch.delete(summary_key(height));
        Ok(())
    }

    pub(crate) fn summary(&self, height: u64) -> Result<Option<Summary>> {
        summarized(self.db.get(&summary_key(height))?)
    }

    pub(crate) fn summary_by_id(&self, id: [u8; 32]) -> Result<Option<Summary>> {
        let snapshot = self.db.snapshot();
        let Some(height) = self.db.get_at(&[ID, id.as_slice()].concat(), &snapshot)? else {
            return Ok(None);
        };
        let height = height_of(&height)?;
        summarized(self.db.get_at(&summary_key(height), &snapshot)?)
    }

    pub(crate) fn place(&self, hash: [u8; 32]) -> Result<Option<(u64, u32)>> {
        let Some(bytes) = self.db.get(&[PLACE, hash.as_slice()].concat())? else {
            return Ok(None);
        };
        abi::decode(&bytes).map(Some).map_err(|refusal| {
            Error::Corrupt(format!(
                "a kept transaction place does not decode: {}",
                refusal.sentence
            ))
        })
    }

    pub(crate) fn find(&self, hash: [u8; 32]) -> Result<Found> {
        let through = self.span().map(|(_, newest)| newest);
        let place = self.place(hash)?;
        let from = self.span().map(|(lowest, _)| lowest);
        let covers = from
            .zip(through)
            .filter(|(from, through)| from <= through)
            .map(|(from, through)| Covers { from, through });
        Ok(Found { place, covers })
    }

    pub(crate) fn payload(&self, height: u64, position: u32) -> Result<Option<Vec<u8>>> {
        Ok(self.db.get(&payload_key(height, position))?)
    }

    pub(crate) fn span(&self) -> Option<(u64, u64)> {
        self.span.load().as_deref().copied()
    }

    pub(crate) fn keep_close(&self, height: u64, record: Vec<u8>) -> Result<()> {
        Ok(self.db.put(close_key(height), record)?)
    }

    pub(crate) fn forget_closes(&self, heights: &[u64]) -> Result<()> {
        if heights.is_empty() {
            return Ok(());
        }
        let mut batch = WriteBatch::new();
        for height in heights {
            batch.delete(close_key(*height));
            batch.delete(opening_key(*height));
        }
        Ok(self.db.write(batch)?)
    }

    pub(crate) fn closes(&self) -> Result<Vec<Vec<u8>>> {
        let end = abi::prefix_end(CLOSE);
        let mut closes = Vec::new();
        for entry in self.db.iter(Some(CLOSE), end.as_deref(), false)? {
            let (_, record) = entry?;
            closes.push(record);
        }
        Ok(closes)
    }

    pub(crate) fn keep_opening(&self, height: u64, record: Vec<u8>) -> Result<()> {
        Ok(self.db.put(opening_key(height), record)?)
    }

    pub(crate) fn openings(&self) -> Result<Vec<Vec<u8>>> {
        let end = abi::prefix_end(OPENING);
        let mut openings = Vec::new();
        for entry in self.db.iter(Some(OPENING), end.as_deref(), false)? {
            let (_, record) = entry?;
            openings.push(record);
        }
        Ok(openings)
    }
}

fn summarized(row: Option<Vec<u8>>) -> Result<Option<Summary>> {
    Ok(row.map(|row| stored::decode(&row)).transpose()?)
}

fn close_key(height: u64) -> Vec<u8> {
    [CLOSE, &height.to_be_bytes()].concat()
}

fn opening_key(height: u64) -> Vec<u8> {
    [OPENING, &height.to_be_bytes()].concat()
}

fn summary_key(height: u64) -> Vec<u8> {
    [SUMMARY, &height.to_be_bytes()].concat()
}

fn payload_key(height: u64, position: u32) -> Vec<u8> {
    [PAYLOAD, &height.to_be_bytes(), &position.to_be_bytes()].concat()
}

fn height_of(bytes: &[u8]) -> Result<u64> {
    let bytes: [u8; 8] = bytes
        .try_into()
        .map_err(|_| Error::Corrupt(format!("a kept height is {} bytes", bytes.len())))?;
    Ok(u64::from_be_bytes(bytes))
}

fn adjoins(height: u64, lowest: u64, newest: u64) -> bool {
    (lowest.saturating_sub(1)..=newest.saturating_add(1)).contains(&height)
}

fn oldest(db: &Table) -> Result<u64> {
    let end = abi::prefix_end(SUMMARY);
    match db.iter(Some(SUMMARY), end.as_deref(), false)?.next() {
        Some(entry) => height_of(&entry?.0[SUMMARY.len()..]),
        None => Ok(u64::MAX),
    }
}

fn spanned(db: &Table) -> Result<Option<(u64, u64)>> {
    let end = abi::prefix_end(SUMMARY);
    let mut run = None;
    for entry in db.iter(Some(SUMMARY), end.as_deref(), true)? {
        let (key, _) = entry?;
        let height = height_of(&key[SUMMARY.len()..])?;
        run = match run {
            None => Some((height, height)),
            Some((lowest, newest)) if height + 1 == lowest => Some((height, newest)),
            Some(_) => break,
        };
    }
    Ok(run)
}

#[cfg(test)]
mod layout_1;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{Finalized, Tx};

    fn row(height: u64, txs: Vec<[u8; 32]>) -> Row {
        let payloads = txs.iter().map(|hash| hash.to_vec()).collect();
        let block = Finalized {
            height,
            id: [height as u8; 32],
            parent: [0; 32],
            time: 0,
            epoch: 0,
            proposer: None,
            txs: txs.into_iter().map(tx).collect(),
        };
        Row {
            summary: Summary::of(&block, &[]),
            payloads,
            outlasting: None,
        }
    }

    fn tx(hash: [u8; 32]) -> Tx {
        Tx {
            hash,
            signer: Vec::new(),
            anchor: host::Tip {
                height: 0,
                id: [0; 32],
            },
            target: "probe".into(),
            size: 0,
            payload: None,
            receipt: None,
        }
    }

    fn id_of(summary: Option<Summary>) -> Option<[u8; 32]> {
        summary.map(|summary| summary.id())
    }

    #[test]
    fn a_kept_block_reads_back_by_height_id_tx_and_payload_and_a_tx_keeps_its_first_landing() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(dir.path()).unwrap();
        assert_eq!(history.span(), None);
        history.keep(row(4, vec![[1; 32], [2; 32]])).unwrap();
        history.keep(row(5, vec![[2; 32], [3; 32]])).unwrap();
        assert_eq!(history.span(), Some((4, 5)));
        assert_eq!(id_of(history.summary(5).unwrap()), Some([5; 32]));
        assert_eq!(
            id_of(history.summary_by_id([4; 32]).unwrap()),
            Some([4; 32])
        );
        assert!(history.summary_by_id([9; 32]).unwrap().is_none());
        assert_eq!(history.place([2; 32]).unwrap(), Some((4, 1)));
        assert_eq!(history.place([3; 32]).unwrap(), Some((5, 1)));
        assert_eq!(history.payload(5, 0).unwrap(), Some(vec![2; 32]));
        assert_eq!(history.payload(5, 2).unwrap(), None);
        assert!(history.has(4).unwrap());
        assert!(!history.has(6).unwrap());
        history.close().unwrap();
        drop(history);
        let reopened = History::open(dir.path()).unwrap();
        assert_eq!(reopened.span(), Some((4, 5)));
    }

    #[test]
    fn the_span_never_reaches_over_blocks_the_node_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(dir.path()).unwrap();
        for height in [4, 5, 90, 91] {
            history.keep(row(height, vec![[height as u8; 32]])).unwrap();
        }
        assert_eq!(history.span(), Some((90, 91)));
        history.close().unwrap();
        drop(history);
        let reopened = History::open(dir.path()).unwrap();
        assert_eq!(reopened.span(), Some((90, 91)));
    }

    #[test]
    fn a_node_that_skipped_blocks_keeps_none_from_before_its_window() {
        let dir = tempfile::tempdir().unwrap();
        let rows = |history: &History| history.db.iter(None, None, false).unwrap().count();
        let history = History::open(dir.path()).unwrap();
        history.keep(row(4, vec![[4; 32]])).unwrap();
        let of_one_block = rows(&history);
        for height in [5, 90, 91] {
            history.keep(row(height, vec![[height as u8; 32]])).unwrap();
        }
        history.close().unwrap();
        drop(history);
        let reopened = History::open(dir.path()).unwrap();
        let within = 89 + WINDOW;
        reopened.keep(row(within, vec![[1; 32]])).unwrap();
        assert!(reopened.summary(5).unwrap().is_none());
        assert!(reopened.summary(90).unwrap().is_some());
        assert_eq!(rows(&reopened), 3 * of_one_block);
        let past = within + WINDOW + 3;
        reopened.keep(row(past, vec![[2; 32]])).unwrap();
        assert_eq!(rows(&reopened), of_one_block);
        assert_eq!(reopened.span(), Some((past, past)));
    }

    #[test]
    fn the_writer_keeps_a_block_while_a_reader_holds_a_version_mid_read() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(dir.path()).unwrap();
        history.keep(row(0, vec![[1; 32]])).unwrap();
        history.keep(row(1, vec![[2; 32]])).unwrap();
        let reader = history.clone();
        let snapshot = reader.db.snapshot();
        let mut reading = reader.db.iter_at(None, None, false, &snapshot).unwrap();
        assert!(reading.next().is_some());
        history.keep(row(2, vec![[3; 32]])).unwrap();
        assert_eq!(id_of(history.summary(2).unwrap()), Some([2; 32]));
        let unseen = reader.db.get_at(&summary_key(2), &snapshot).unwrap();
        assert_eq!(unseen, None, "a reader's version stays what it read");
        drop(reading);
    }
}
