//! The named blobs the store does not hold, as rows of its index, and the header the network told of
//! such a blob, for whoever asks while its body is to come. No segment says what these rows do, so
//! they are stored as they are said, past the rows that wait for a segment's sync, and a blob is
//! left off them only once its own segment is synced: a stop before that would lose it unlisted.

use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::{BlobHeader, BlobId};

use super::rows::Shared;
use super::segments::{ROW_LACKED, ROW_LACKS_LISTED, ROW_TOLD};
use super::{Error, Result, Told};

/// Which state the list is of. A state's readers are given one as the state is opened, and list what it
/// lacks with it. It ends as the list is begun again for another state: a reader that still holds the
/// one before would add that one's blobs to the list, and say that it is whole.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Listing(u64);

pub(super) struct Lacks {
    rows: Shared,
    listing: Mutex<Listing>,
}

/// One writer's turn at the list. What the store holds is looked up within it: a row that says a blob
/// is lacked would be taken off by whoever saw it held before.
pub(super) struct Turn<'a> {
    rows: &'a Shared,
    listing: MutexGuard<'a, Listing>,
}

impl Lacks {
    pub(super) fn new(rows: Shared) -> Lacks {
        Lacks {
            rows,
            listing: Mutex::default(),
        }
    }

    pub(super) fn turn(&self) -> Turn<'_> {
        Turn {
            rows: &self.rows,
            listing: self.listing.lock().unwrap_or_else(PoisonError::into_inner),
        }
    }

    pub(super) fn turn_of(&self, listing: Listing) -> Result<Turn<'_>> {
        let turn = self.turn();
        match turn.listing() == listing {
            true => Ok(turn),
            false => Err(Error::Replaced),
        }
    }

    pub(super) fn listed(&self) -> Result<bool> {
        self.rows.has(ROW_LACKS_LISTED)
    }

    pub(super) fn told(&self, id: &BlobId) -> Result<Option<BlobHeader>> {
        let Some(row) = self.rows.get(&told_row(id))? else {
            return Ok(None);
        };
        let (kind, len) = borsh::from_slice(&row)?;
        Ok(Some(BlobHeader { kind, len }))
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
    pub(super) fn listing(&self) -> Listing {
        *self.listing
    }

    pub(super) fn holds(&self, id: &BlobId) -> Result<bool> {
        self.rows.has(&row(id))
    }

    pub(super) fn list(&self, lacked: &[BlobId]) -> Result<()> {
        let rows = lacked.iter().map(|id| (row(id), Some(Vec::new())));
        let listed = (ROW_LACKS_LISTED.to_vec(), Some(Vec::new()));
        self.rows.store(rows.chain([listed]))
    }

    pub(super) fn unlist(&mut self) -> Result<Listing> {
        self.listing.0 += 1;
        self.rows.store([(ROW_LACKS_LISTED.to_vec(), None)])?;
        for rows in [ROW_LACKED, ROW_TOLD] {
            self.rows.clear_stored(&[rows], &[rows + 1])?;
        }
        Ok(self.listing())
    }

    pub(super) fn move_rows(&self, on: &[BlobId], off: &[BlobId]) -> Result<()> {
        let still = on.is_empty() && off.is_empty();
        if still {
            return Ok(());
        }
        let on = on.iter().map(|id| (row(id), Some(Vec::new())));
        let off = off
            .iter()
            .flat_map(|id| [(row(id), None), (told_row(id), None)]);
        self.rows.store(on.chain(off))
    }

    /// Keeps what the network told of those of these blobs it told anything of.
    pub(super) fn tell(&self, lacked: &[BlobId], told: &Told) -> Result<()> {
        let told = lacked.iter().filter_map(|id| told.get_key_value(id));
        let rows: Vec<_> = told
            .map(|(id, header)| (told_row(id), Some(told_value(header))))
            .collect();
        match rows.is_empty() {
            true => Ok(()),
            false => self.rows.store(rows),
        }
    }
}

fn row(id: &BlobId) -> Vec<u8> {
    under(ROW_LACKED, id)
}

fn told_row(id: &BlobId) -> Vec<u8> {
    under(ROW_TOLD, id)
}

fn under(rows: u8, id: &BlobId) -> Vec<u8> {
    let id = borsh::to_vec(id).expect("a blob id encodes");
    [vec![rows], id].concat()
}

fn told_value(header: &BlobHeader) -> Vec<u8> {
    borsh::to_vec(&(&header.kind, header.len)).expect("a kind and a length encode")
}

fn id_of(row: &[u8]) -> Result<BlobId> {
    Ok(borsh::from_slice(&row[1..])?)
}
