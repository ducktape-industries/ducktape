// How a node fetches the blobs its state names and it lacks while it applies blocks: a page of them at
// a time, in one stream from the node it follows, from its start and again from each state it takes
// over. A block that lacks a blob asks for it in a stream of its own, then asks halo.

use std::collections::{BTreeMap, BTreeSet, btree_map};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use futures::stream::StreamExt as _;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

use abi::BlobId;
use blob::{Named, SEGMENT_BYTES};
use statesync::{Exchange as _, Install as _};

use crate::source::Source;
use crate::{Context, Daemon, Result, offload};

/// As many ids as weigh what a block may.
const PAGE: u64 = (abi::BLOCK_BYTES / size_of::<BlobId>()) as u64;

/// Fills for the state the node starts on and each one it takes over. While it takes one over
/// `may_fill` is false: the takeover has the disk and the source to itself, and the state it brings is
/// looked through from its first blob.
pub(crate) async fn filling<E: Context>(
    daemon: Arc<Daemon<E>>,
    source: Source,
    may_fill: watch::Receiver<bool>,
) {
    passes(may_fill, || fill(&daemon, &source)).await;
}

async fn passes<F: Future<Output = ()>>(mut may_fill: watch::Receiver<bool>, pass: impl Fn() -> F) {
    loop {
        let fills = *may_fill.borrow_and_update();
        let moved = match fills {
            true => tokio::select! {
                moved = may_fill.changed() => moved,
                () = pass() => may_fill.changed().await,
            },
            false => may_fill.changed().await,
        };
        if moved.is_err() {
            return;
        }
    }
}

async fn fill<E: Context>(daemon: &Daemon<E>, source: &Source) {
    let began = Instant::now();
    let (arriving, arrived) = arriving();
    let mut lacked = 0;
    let mut unserved = 0;
    let asking = async {
        let mut arriving = arriving;
        let mut after = None;
        loop {
            let view = daemon.view()?;
            let page = offload(move || view.source().missing_among(after, PAGE));
            let (missing, next) = page.await??;
            lacked += missing.len();
            if !missing.is_empty() {
                let context = daemon.context.child("fill");
                let pause = daemon.block_time();
                let source = source.clone();
                let asked = statesync::fill(context, pause, source, missing, &mut arriving);
                unserved += asked.await?.len();
            }
            after = match next {
                Some(next) => Some(next),
                None => return Ok(()),
            };
        }
    };
    let land = |page| daemon.blobs.land(page, Named::Before);
    let filled = landed_beside(asking, arrived, land).await;
    match filled {
        Ok(_) if lacked == 0 => {}
        Ok(landed) => tracing::info!(
            target: "ducktape::sync",
            event = "blobs_filled",
            blobs = lacked,
            landed,
            unserved,
            elapsed_s = began.elapsed().as_secs(),
            "the node asked its source for every blob its state names that it lacked"
        ),
        Err(error) => tracing::warn!(
            target: "ducktape::sync",
            event = "blobs_unfilled",
            blobs = lacked,
            unserved,
            %error,
            "the node stopped fetching the blobs it lacks; it fetches each when a block or a reader first needs it"
        ),
    }
}

pub(crate) fn put_by<E: Context>(daemon: &Daemon<E>, block: &node::Block) -> Vec<BlobId> {
    let Ok(view) = daemon.view() else {
        return Vec::new();
    };
    let Some(role) = view.source().roles().get(abi::role::BLOBS).cloned() else {
        return Vec::new();
    };
    block
        .frames
        .iter()
        .filter_map(|bytes| node::Frame::decode(bytes).ok())
        .map(|frame| frame.body.submission())
        .filter(|submission| submission.target == role)
        .filter_map(|submission| match abi::decode(&submission.payload) {
            Ok(blob::contract::Op::Put { blobs }) => Some(blobs),
            _ => None,
        })
        .flatten()
        .map(|entry| entry.id)
        .filter(|id| matches!(daemon.blobs.store().has(id), Ok(false)))
        .collect()
}

#[derive(Default)]
pub(crate) struct Streams {
    asked: Mutex<Asked>,
    answered: tokio::sync::Notify,
}

#[derive(Default)]
struct Asked {
    opened: u64,
    carrying: BTreeMap<BlobId, u64>,
}

struct Claimed {
    stream: u64,
    ids: Vec<BlobId>,
}

impl Streams {
    fn asked(&self) -> MutexGuard<'_, Asked> {
        self.asked
            .lock()
            .expect("the streamed blob ids are never poisoned")
    }

    fn claim(&self, ids: impl IntoIterator<Item = BlobId>) -> Claimed {
        let mut asked = self.asked();
        asked.opened += 1;
        let stream = asked.opened;
        let ids = ids
            .into_iter()
            .filter(|id| match asked.carrying.entry(*id) {
                btree_map::Entry::Vacant(free) => {
                    free.insert(stream);
                    true
                }
                btree_map::Entry::Occupied(_) => false,
            })
            .collect();
        Claimed { stream, ids }
    }

    fn answered(&self, stream: u64, ids: &[BlobId]) {
        let mut asked = self.asked();
        for id in ids {
            if asked.carrying.get(id) == Some(&stream) {
                asked.carrying.remove(id);
            }
        }
        drop(asked);
        self.answered.notify_waiters();
    }

    fn carries(&self, ids: &[BlobId]) -> bool {
        let asked = self.asked();
        ids.iter().any(|id| asked.carrying.contains_key(id))
    }

    pub(crate) async fn settled(&self, ids: &[BlobId]) {
        loop {
            let mut answered = std::pin::pin!(self.answered.notified());
            answered.as_mut().enable();
            if !self.carries(ids) {
                return;
            }
            answered.await;
        }
    }
}

pub(crate) fn landing<E: Context>(
    daemon: &Arc<Daemon<E>>,
    source: &Source,
    block: &node::Block,
    streams: &Arc<Streams>,
) {
    let puts = streams.claim(put_by(daemon, block));
    if puts.ids.is_empty() {
        return;
    }
    stream(daemon, source, puts, streams, "put_landed");
}

pub(crate) fn batch<E: Context>(
    daemon: &Arc<Daemon<E>>,
    source: &Source,
    id: BlobId,
    streams: &Arc<Streams>,
) -> std::result::Result<Vec<BlobId>, blob::Error> {
    let mut named = BTreeSet::new();
    let read: Vec<BlobId> = std::iter::once(id)
        .chain(daemon.blobs.bundled(&id)?)
        .filter(|read| named.insert(*read))
        .collect();
    let wanted = daemon
        .blobs
        .wanted()?
        .into_iter()
        .filter(|wanted| named.insert(*wanted));
    let claimed = streams.claim(read.iter().copied().chain(wanted));
    if !claimed.ids.is_empty() {
        stream(daemon, source, claimed, streams, "block_missed");
    }
    Ok(read)
}

fn stream<E: Context>(
    daemon: &Arc<Daemon<E>>,
    source: &Source,
    claimed: Claimed,
    streams: &Arc<Streams>,
    cause: &'static str,
) {
    let asking = daemon.clone();
    let source = source.clone();
    let streams = streams.clone();
    daemon.context.child("batch").spawn(move |_| async move {
        streamed(&asking, &source, claimed, &streams, cause).await;
    });
}

async fn streamed<E: Context>(
    daemon: &Daemon<E>,
    source: &Source,
    claimed: Claimed,
    streams: &Streams,
    cause: &'static str,
) {
    let Claimed { stream, ids } = claimed;
    let asked = ids.len();
    let (arriving, arrived) = arriving();
    let asking = async {
        let mut arriving = arriving;
        let answers = source.stream_blobs(ids.clone());
        futures::pin_mut!(answers);
        for id in ids.iter().copied() {
            let Some(answer) = answers.next().await else {
                break;
            };
            match answer? {
                Some(framed) => arriving.install(id, framed).await?,
                None => streams.answered(stream, &[id]),
            }
        }
        Ok(())
    };
    let land = |page: Page| {
        let ids: Vec<BlobId> = page.iter().map(|(id, _)| *id).collect();
        let landing = daemon.blobs.land(page, Named::Next);
        async move {
            let landed = landing.await?;
            streams.answered(stream, &ids);
            Ok::<_, blob::Error>(landed)
        }
    };
    let batched = landed_beside(asking, arrived, land).await;
    streams.answered(stream, &ids);
    match batched {
        Ok(landed) => tracing::info!(
            target: "ducktape::sync",
            event = "blobs_batched",
            cause,
            asked,
            landed,
            "the node asked its source in one stream for blobs a block put or read that it lacks, with every blob it still wants"
        ),
        Err(error) => tracing::warn!(
            target: "ducktape::sync",
            event = "blobs_unbatched",
            cause,
            asked,
            %error,
            "the source did not stream every blob the node asked for, or one did not install; each block still fetches what it reads on its own"
        ),
    }
}

type Page = Vec<(BlobId, Vec<u8>)>;

struct Arrived {
    blob: (BlobId, Vec<u8>),
    room: OwnedSemaphorePermit,
}

/// What a stream brought and no landing has taken yet, a segment of bytes at most: a stream faster
/// than this node's disk waits for it.
struct Arriving {
    room: Arc<Semaphore>,
    arrived: UnboundedSender<Arrived>,
}

fn arriving() -> (Arriving, UnboundedReceiver<Arrived>) {
    let (sent, arrived) = unbounded_channel();
    let arriving = Arriving {
        room: Arc::new(Semaphore::new(SEGMENT_BYTES as usize)),
        arrived: sent,
    };
    (arriving, arrived)
}

impl statesync::Install for Arriving {
    async fn install(&mut self, id: BlobId, framed: Vec<u8>) -> statesync::Result<()> {
        let bytes = (framed.len() as u64).min(SEGMENT_BYTES) as u32;
        let taken = self.room.clone().acquire_many_owned(bytes).await;
        let room = taken.expect("the room of what arrived is never closed");
        let blob = (id, framed);
        let sent = self.arrived.send(Arrived { blob, room });
        sent.map_err(|_| statesync::Error::Install(id, "nothing lands what arrives".into()))
    }
}

/// Lands what `asking` brings while it asks, all that came during one landing in the next, so a blob
/// waits for one sync of the disk however many come. What came is landed even where the asking
/// failed; where a landing fails, nothing more is asked.
async fn landed_beside<L>(
    asking: impl Future<Output = Result<()>>,
    mut arrived: UnboundedReceiver<Arrived>,
    land: impl Fn(Page) -> L,
) -> Result<usize>
where
    L: Future<Output = std::result::Result<usize, blob::Error>>,
{
    let landing = async {
        let mut landed = 0;
        while let Some(first) = arrived.recv().await {
            let mut came = vec![first];
            while let Ok(next) = arrived.try_recv() {
                came.push(next);
            }
            let came = came.into_iter().map(|came| (came.room, came.blob));
            let (rooms, page): (Vec<_>, Page) = came.unzip();
            landed += land(page).await?;
            drop(rooms);
        }
        Ok(landed)
    };
    futures::pin_mut!(asking, landing);
    tokio::select! {
        asked = &mut asking => {
            let landed = landing.await;
            asked.and(landed)
        }
        landed = &mut landing => {
            let landed = landed?;
            asking.await.map(|()| landed)
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::FutureExt as _;
    use futures::future::BoxFuture;
    use tokio::sync::oneshot;

    use super::*;

    type Landed = std::result::Result<usize, blob::Error>;

    struct Landing {
        ids: Vec<BlobId>,
        ends: oneshot::Sender<Landed>,
    }

    /// A disk whose landings end when the test says so.
    fn disk() -> (
        impl Fn(Page) -> BoxFuture<'static, Landed>,
        UnboundedReceiver<Landing>,
    ) {
        let (began, landings) = unbounded_channel();
        let land = move |page: Page| {
            let (ends, ended) = oneshot::channel();
            let ids = page.into_iter().map(|(id, _)| id).collect();
            began.send(Landing { ids, ends }).ok().unwrap();
            async move { ended.await.unwrap() }.boxed()
        };
        (land, landings)
    }

    fn id(n: u8) -> BlobId {
        BlobId::Sha256([n; 32])
    }

    #[tokio::test]
    async fn a_takeover_drops_the_pass_it_finds_and_the_state_it_brings_is_filled_from_the_start() {
        let (began, mut passed) = unbounded_channel();
        let fills = watch::Sender::new(true);
        let filling = passes(fills.subscribe(), || {
            let (runs, dropped) = oneshot::channel::<()>();
            began.send(dropped).unwrap();
            async move {
                let _runs = runs;
                std::future::pending().await
            }
        });
        let taking_over = async move {
            let before = passed.recv().await.unwrap();
            fills.send_replace(false);
            assert!(before.await.is_err());
            assert!(passed.try_recv().is_err());
            fills.send_replace(true);
            passed.recv().await.unwrap();
        };
        futures::join!(filling, taking_over);
    }

    #[tokio::test]
    async fn a_blob_lands_while_its_stream_is_open_and_all_that_came_meanwhile_land_next() {
        let (mut arriving, arrived) = arriving();
        let (land, mut landings) = disk();
        let asking = async move {
            arriving.install(id(1), vec![1]).await?;
            let first = landings.recv().await.unwrap();
            assert_eq!(first.ids, [id(1)]);
            arriving.install(id(2), vec![2]).await?;
            arriving.install(id(3), vec![3]).await?;
            first.ends.send(Ok(1)).unwrap();
            let next = landings.recv().await.unwrap();
            assert_eq!(next.ids, [id(2), id(3)]);
            next.ends.send(Ok(2)).unwrap();
            Ok(())
        };
        assert_eq!(landed_beside(asking, arrived, land).await.unwrap(), 3);
    }

    #[tokio::test]
    async fn a_stream_waits_once_a_segment_of_bytes_has_not_landed() {
        let (mut arriving, arrived) = arriving();
        let (land, mut landings) = disk();
        let asking = async move {
            let segment = vec![0; SEGMENT_BYTES as usize];
            arriving.install(id(1), segment).await?;
            let first = landings.recv().await.unwrap();
            let mut second = Box::pin(arriving.install(id(2), vec![2]));
            assert!(second.as_mut().now_or_never().is_none());
            first.ends.send(Ok(1)).unwrap();
            second.await?;
            let next = landings.recv().await.unwrap();
            next.ends.send(Ok(1)).unwrap();
            Ok(())
        };
        assert_eq!(landed_beside(asking, arrived, land).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn a_stream_that_fails_still_lands_what_it_brought() {
        let (mut arriving, arrived) = arriving();
        let (land, mut landings) = disk();
        let asking = async move {
            arriving.install(id(1), vec![1]).await?;
            Err(crate::Error::Corrupt("the stream was cut".to_owned()))
        };
        let ending = async move {
            let landing = landings.recv().await.unwrap();
            landing.ends.send(Ok(1)).unwrap();
            landing.ids
        };
        let landing = landed_beside(asking, arrived, land);
        let (landed, ids) = futures::join!(landing, ending);
        assert!(landed.is_err());
        assert_eq!(ids, [id(1)]);
    }

    #[tokio::test]
    async fn a_landing_that_fails_ends_the_asking() {
        let (mut arriving, arrived) = arriving();
        let (land, mut landings) = disk();
        let asking = async move {
            arriving.install(id(1), vec![1]).await?;
            let landing = landings.recv().await.unwrap();
            let full = blob::Error::Io(std::io::ErrorKind::StorageFull.into());
            landing.ends.send(Err(full)).ok().unwrap();
            std::future::pending().await
        };
        assert!(landed_beside(asking, arrived, land).await.is_err());
    }

    #[test]
    fn a_blob_already_in_a_stream_is_not_claimed_again_until_it_is_answered() {
        let streams = Streams::default();
        let first = streams.claim([id(1), id(2)]);
        assert_eq!(first.ids, vec![id(1), id(2)]);
        assert_eq!(streams.claim([id(2), id(3)]).ids, vec![id(3)]);
        streams.answered(first.stream, &[id(2)]);
        assert_eq!(streams.claim([id(2)]).ids, vec![id(2)]);
    }

    #[test]
    fn a_stream_that_ends_leaves_in_flight_a_blob_another_stream_claimed_since() {
        let streams = Streams::default();
        let first = streams.claim([id(1)]);
        streams.answered(first.stream, &[id(1)]);
        let second = streams.claim([id(1)]);
        streams.answered(first.stream, &[id(1)]);
        assert!(streams.carries(&[id(1)]));
        streams.answered(second.stream, &[id(1)]);
        assert!(!streams.carries(&[id(1)]));
    }

    #[test]
    fn a_read_waits_until_every_blob_of_its_bundle_in_a_stream_is_answered() {
        let streams = Streams::default();
        let claimed = streams.claim([id(1), id(2)]);
        let bundle = [id(1), id(2), id(9)];
        let mut settled = std::pin::pin!(streams.settled(&bundle));
        assert_eq!(settled.as_mut().now_or_never(), None);
        streams.answered(claimed.stream, &[id(1)]);
        assert_eq!(settled.as_mut().now_or_never(), None);
        streams.answered(claimed.stream, &[id(2)]);
        assert_eq!(settled.as_mut().now_or_never(), Some(()));
    }

    #[test]
    fn a_read_of_a_bundle_no_stream_carries_does_not_wait() {
        let streams = Streams::default();
        streams.claim([id(5)]);
        assert_eq!(streams.settled(&[id(1), id(2)]).now_or_never(), Some(()));
    }
}
