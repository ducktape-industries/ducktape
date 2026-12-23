//! The named blobs the store does not hold, as rows of its index. No segment says what these rows do,
//! so they are stored as they are said, past the rows that wait for a segment's sync, and a blob is
//! left off them only once its own segment is synced: a stop before that would lose it unlisted.

use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::BlobId;

use super::Result;
use super::rows::Shared;
use super::segments::{ROW_LACKED, ROW_LACKS_LISTED};

pub(super) struct Lacks {
    rows: Shared,
    turn: Mutex<()>,
}

/// One writer's turn at the list. What the store holds is looked up within it: a row that says a blob
/// is lacked would be taken off by whoever saw it held before.
pub(super) struct Turn<'a> {
    rows: &'a Shared,
    _alone: MutexGuard<'a, ()>,
}

impl Lacks {
    pub(super) fn new(rows: Shared) -> Lacks {
        Lacks {
            rows,
            turn: Mutex::default(),
        }
    }

    pub(super) fn turn(&self) -> Turn<'_> {
        Turn {
            rows: &self.rows,
            _alone: self.turn.lock().unwrap_or_else(PoisonError::into_inner),
        }
    }

    pub(super) fn listed(&self) -> Result<bool> {
        self.rows.has(ROW_LACKS_LISTED)
    }

    pub(super) fn among(&self, after: Option<&BlobId>, most: usize) -> Result<Vec<BlobId>> {
        let from = match after {
            Some(after) => [row(after), vec![0]].concat(),
            None => vec![ROW_LACKED],
        };
        let rows = self
            .rows
            .range(&from, &[ROW_LACKED + 1], Some(most), false)?;
        rows.iter().map(|(row, _)| id_of(row)).collect()
    }
}

impl Turn<'_> {
    pub(super) fn holds(&self, id: &BlobId) -> Result<bool> {
        self.rows.has(&row(id))
    }

    pub(super) fn list(&self, lacked: &[BlobId]) -> Result<()> {
        let rows = lacked.iter().map(|id| (row(id), Some(Vec::new())));
        let listed = (ROW_LACKS_LISTED.to_vec(), Some(Vec::new()));
        self.rows.store(rows.chain([listed]))
    }

    pub(super) fn unlist(&self) -> Result<()> {
        let unlisted = (ROW_LACKS_LISTED.to_vec(), None);
        let rows = self
            .rows
            .range(&[ROW_LACKED], &[ROW_LACKED + 1], None, false)?;
        let rows = rows.into_iter().map(|(row, _)| (row, None));
        self.rows.store([unlisted].into_iter().chain(rows))
    }

    pub(super) fn move_rows(&self, on: &[BlobId], off: &[BlobId]) -> Result<()> {
        let still = on.is_empty() && off.is_empty();
        if still {
            return Ok(());
        }
        let on = on.iter().map(|id| (row(id), Some(Vec::new())));
        let off = off.iter().map(|id| (row(id), None));
        self.rows.store(on.chain(off))
    }
}

fn row(id: &BlobId) -> Vec<u8> {
    let id = borsh::to_vec(id).expect("a blob id encodes");
    [vec![ROW_LACKED], id].concat()
}

fn id_of(row: &[u8]) -> Result<BlobId> {
    Ok(borsh::from_slice(&row[1..])?)
}
