//! The bodies a query reads that no block does and this node let go of: the ones it is lent, and the
//! ones it lacks. One it lacks reads as zeros of its length, so that a single run names every body it
//! goes on to read and not the first alone, and they can all be fetched together. What a run says over
//! zeros is never handed on: whoever ran it is told what it lacked instead.
use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use abi::{Blob, BlobHeader, BlobId};
use blob::Stage;

use crate::Error;

#[derive(Clone, Copy)]
pub struct Lent<'a> {
    pub(crate) bodies: &'a Stage,
    pub(crate) lacked: &'a Lacked,
}

#[derive(Default)]
pub(crate) struct Lacked(Mutex<Noted>);

#[derive(Default)]
struct Noted {
    first: Option<BlobId>,
    also: BTreeSet<BlobId>,
}

impl Lacked {
    pub(crate) fn note(&self, id: BlobId) {
        let mut noted = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let first = *noted.first.get_or_insert(id);
        if id != first {
            noted.also.insert(id);
        }
    }

    pub(crate) fn told(self) -> Option<Error> {
        let noted = self.0.into_inner().unwrap_or_else(PoisonError::into_inner);
        let Noted { first, also } = noted;
        first.map(|first| Error::Unlent { first, also })
    }
}

pub(crate) fn zeros(header: BlobHeader) -> Blob {
    Blob {
        body: vec![0; header.len as usize],
        kind: header.kind,
    }
}
