//! What the confirmed state says of the bodies no block reads, for the blob service that keeps them,
//! and the queries that read one this node has not: such a query runs again over what was given.
#[cfg(test)]
mod tests;

use std::sync::{Arc, Weak};

use abi::open::{self, Open};
use abi::stowed::Stowed;
use abi::{BlobId, Refusal, Scan, role};
use blob::contract::storage::{COPIES, PAGE, STORAGES, STOWING, Storage, Storages, standing_key};
use blob::service::{Kinded, Places, Walked};
use futures::StreamExt as _;
use host::{Layer, Source};

use crate::view::View;
use crate::{Context, Daemon, Result};

/// The rosters one look for blobs still to stow goes through, few of which need be of any.
const ROSTERS: u32 = 1 << 10;

/// What gives a body no block reads that this node has not: none where nothing is known to have it,
/// or why it was not given.
pub(crate) trait Gives {
    fn stored(
        &self,
        id: BlobId,
    ) -> impl Future<Output = std::result::Result<Option<Vec<u8>>, Refusal>> + Send;
}

impl Gives for blob::service::Service {
    async fn stored(&self, id: BlobId) -> std::result::Result<Option<Vec<u8>>, Refusal> {
        blob::service::Service::stored(self, id).await
    }
}

struct Placing<E: Context>(Weak<Daemon<E>>);

pub(crate) fn place<E: Context>(daemon: &Arc<Daemon<E>>) {
    daemon
        .blobs
        .place(Arc::new(Placing(Arc::downgrade(daemon))));
}

impl<E: Context> Placing<E> {
    fn read<T>(
        &self,
        read: impl FnOnce(&Source<'_, E>, &View<E>) -> host::Result<T>,
    ) -> std::result::Result<T, String> {
        let daemon = self.0.upgrade().ok_or("the node stopped")?;
        let view = daemon.view().map_err(|error| error.to_string())?;
        read(&view.source(), &view).map_err(|error| error.to_string())
    }
}

impl<E: Context> Places for Placing<E> {
    fn storages(&self) -> std::result::Result<Storages, String> {
        self.read(|source, _| storages(source))
    }

    fn stowed(&self, id: &BlobId) -> std::result::Result<(u64, Option<Stowed>), String> {
        self.read(|source, view| Ok((view.tip().height, source.stowed(id)?)))
    }

    fn walked(&self, after: Option<BlobId>) -> std::result::Result<Walked, String> {
        self.read(|source, view| {
            let (stowed, last) = source.stowed_past(after.as_ref(), PAGE as u32)?;
            Ok(Walked {
                height: view.tip().height,
                stowed,
                last,
            })
        })
    }

    fn unstowed(&self, after: Option<BlobId>) -> std::result::Result<Kinded, String> {
        self.read(|source, _| source.unstowed_past(after.as_ref(), ROSTERS))
    }

    fn kinds_unread(&self) -> std::result::Result<u64, String> {
        self.read(|source, _| source.kinds_unread())
    }
}

fn storages<E: Context>(source: &Source<'_, E>) -> host::Result<Storages> {
    let program = source.role(role::BLOBS)?;
    let row = |key: &[u8]| source.get(Layer::Confirmed, program, key);
    let listed = source.scan(Layer::Confirmed, program, &Scan::prefix(STORAGES))?;
    let mut storages = Vec::new();
    for storage in listed {
        let storage: Open<Storage> = Open::carried(storage.value);
        let standing = match storage.read() {
            Some(storage) => row(&standing_key(&storage.label))?,
            None => None,
        };
        storages.push((storage, standing.map(Open::carried)));
    }
    let copies = row(COPIES)?;
    Ok(Storages {
        copies: copies.as_deref().and_then(open::read).unwrap_or_default(),
        stowing: row(STOWING)?.map(Open::carried),
        storages,
    })
}

/// How many of one query's bodies are on their way at once: as many as keep a storage's disks busy,
/// and no more, since the asks of whoever else reads wait behind them there.
const FETCHED_AT_ONCE: usize = 16;

/// Has `run` do a query until it reads no body this node has not, lending the next run every one the
/// last lacked. They are waited for between two runs, so no asker's turn lasts while they are on
/// their way. The first a run lacked is one the query reads: it refuses the query with why where
/// nothing gives it, and ends it where it was lent already. The others it may have read only for want
/// of the first, so one of those not given is left for the next run to ask for again.
pub(crate) async fn with_bodies<T, A, R>(
    blobs: &impl Gives,
    run: impl Fn(A) -> R,
    ask: impl Fn(blob::Stage) -> A,
) -> Result<std::result::Result<T, Refusal>>
where
    R: Future<Output = Result<host::Result<T>>>,
{
    let mut lent = blob::Stage::default();
    loop {
        let (first, also) = match run(ask(lent.clone())).await? {
            Ok(answer) => return Ok(Ok(answer)),
            Err(host::Error::Unlent { first, also }) => (first, also),
            Err(error) => return Err(error.into()),
        };
        let was_lent = lent.get(&first).is_some();
        if was_lent {
            return Err(host::Error::BlobUnavailable(first).into());
        }
        let fetching = std::iter::once(first).chain(also);
        let fetching = fetching.map(|id| async move { (id, blobs.stored(id).await) });
        let mut fetched = futures::stream::iter(fetching).buffered(FETCHED_AT_ONCE);
        while let Some((id, given)) = fetched.next().await {
            match given {
                Ok(Some(framed)) => lent.lend(id, framed),
                _ if id != first => {}
                Ok(None) => return Err(host::Error::BlobUnavailable(first).into()),
                Err(refusal) => return Ok(Err(refusal)),
            }
        }
    }
}
