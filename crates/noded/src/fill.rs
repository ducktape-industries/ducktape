// How a node fetches the blobs its state names and it lacks while it applies blocks: a page at a time
// from the node it follows, from its start and from each state it takes over. A block that lacks a blob
// asks for it in a stream of its own, then halo, and those on the lines beside it come in another.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use futures::stream::{Stream, StreamExt as _};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

use abi::BlobId;
use blob::{Named, SEGMENT_BYTES};
use statesync::{Exchange as _, Install as _};

use crate::source::Source;
use crate::wire::MOST_LISTED;
use crate::{Context, Daemon, Result, offload};

/// As many ids as weigh what a block may.
const PAGE: u64 = (abi::BLOCK_BYTES / size_of::<BlobId>()) as u64;

const READ_AHEAD_BYTES: u64 = abi::BLOCK_BYTES as u64;

const LAST_SHA256: BlobId = BlobId::Sha256([u8::MAX; 32]);

/// A stretch of the list of the ids a node lacks, past `after` and up to `last` where there is one, and
/// how many streams it comes in. The list says no more of a blob than its id, so a SHA-1 id is taken for
/// a git object's, and the objects of a SHA-256 repository are in the other stretch.
#[derive(Clone, Copy)]
struct Part {
    after: Option<BlobId>,
    last: Option<BlobId>,
    streams: NonZeroUsize,
}

fn git_objects_first(at_once: NonZeroUsize) -> [Part; 2] {
    [
        Part {
            after: Some(LAST_SHA256),
            last: None,
            streams: at_once,
        },
        Part {
            after: None,
            last: Some(LAST_SHA256),
            streams: NonZeroUsize::MIN,
        },
    ]
}

impl Part {
    fn its_own_and_the_rest_past(
        self,
        mut missing: Vec<BlobId>,
        next: Option<BlobId>,
    ) -> (Vec<BlobId>, Option<Part>) {
        let is_its_own = |id: &BlobId| self.last.is_none_or(|last| *id <= last);
        missing.retain(is_its_own);
        let after = next.filter(is_its_own);
        let left = after.is_some().then_some(Part { after, ..self });
        (missing, left)
    }

    fn shares(self, missing: &[BlobId]) -> impl Iterator<Item = &[BlobId]> {
        missing.chunks(missing.len().div_ceil(self.streams.get()).max(1))
    }
}

/// Fills for the state the node starts on and each one it takes over. While it takes one over
/// `may_fill` is false: the takeover has the disk and the source to itself, and the state it brings is
/// looked through from its first blob.
pub(crate) async fn filling<E: Context>(
    daemon: Arc<Daemon<E>>,
    source: Source,
    streams: Arc<Streams>,
    at_once: NonZeroUsize,
    may_fill: watch::Receiver<bool>,
) {
    let pass = || async {
        let missed_last = streams.missed_last.subscribe();
        let beside = |id| read_ahead_beside(&daemon, &source, &streams, id);
        let ahead = reading_ahead(missed_last, beside);
        futures::join!(fill(&daemon, &source, at_once), ahead);
    };
    passes(may_fill, pass).await;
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

async fn fill<E: Context>(daemon: &Daemon<E>, source: &Source, at_once: NonZeroUsize) {
    let began = Instant::now();
    let (arriving, arrived) = arriving();
    let mut lacked = 0;
    let mut unserved = 0;
    let asking = async {
        let arriving = arriving;
        for whole in git_objects_first(at_once) {
            let mut left = Some(whole);
            while let Some(part) = left {
                let view = daemon.view()?;
                let page = offload(move || view.source().missing_among(part.after, PAGE));
                let (listed, next) = page.await??;
                let (missing, rest) = part.its_own_and_the_rest_past(listed, next);
                left = rest;
                if missing.is_empty() {
                    continue;
                }
                lacked += missing.len();
                let shares = part.shares(&missing);
                let streamed =
                    shares.map(|share| {
                        let context = daemon.context.child("fill");
                        let pause = daemon.block_time();
                        let (source, share) = (source.clone(), share.to_vec());
                        let mut arriving = arriving.clone();
                        async move {
                            statesync::fill(context, pause, source, share, &mut arriving).await
                        }
                    });
                let unserved_by_each = futures::future::try_join_all(streamed).await?;
                unserved += unserved_by_each.iter().map(Vec::len).sum::<usize>();
            }
        }
        Ok(())
    };
    let land = |page| daemon.blobs.land(page, Named::Before, || {});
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

async fn reading_ahead<F: Future<Output = ()>>(
    mut missed_last: watch::Receiver<Option<BlobId>>,
    beside: impl Fn(BlobId) -> F,
) {
    loop {
        let missed = *missed_last.borrow_and_update();
        if let Some(id) = missed {
            beside(id).await;
        }
        if missed_last.changed().await.is_err() {
            return;
        }
    }
}

async fn read_ahead_beside<E: Context>(
    daemon: &Daemon<E>,
    source: &Source,
    streams: &Arc<Streams>,
    id: BlobId,
) {
    let listing = async {
        let view = daemon.view()?;
        let most = u64::from(MOST_LISTED);
        offload(move || view.source().lacked_on_lines_beside(&id, most))
            .await?
            .map_err(crate::Error::from)
    };
    let lacked: Result<Vec<BlobId>> = listing.await;
    let claimed = match lacked {
        Ok(lacked) => streams.claim(Cause::ReadAhead, lacked),
        Err(error) => {
            tracing::warn!(
                target: "ducktape::sync",
                event = "read_ahead_unlisted",
                ?id,
                %error,
                "the node could not read which blobs lie beside one a block missed; each block fetches what it reads on its own"
            );
            return;
        }
    };
    if !claimed.ids.is_empty() {
        streamed(daemon, source, claimed).await;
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
    missed_last: watch::Sender<Option<BlobId>>,
}

#[derive(Default)]
struct Asked {
    opened: u64,
    carrying: BTreeMap<BlobId, Carried>,
}

struct Carried {
    stream: u64,
    cause: Cause,
    is_next: bool,
}

/// What one stream is to bring until it lands, the stream ends or a block asks for it too.
struct Claimed {
    streams: Arc<Streams>,
    stream: u64,
    cause: Cause,
    ids: Vec<BlobId>,
}

impl Claimed {
    async fn bring(
        &self,
        answers: impl Stream<Item = Result<Option<Vec<u8>>>>,
        mut arriving: Arriving,
    ) -> Result<()> {
        let most = match self.cause {
            Cause::PutLanded | Cause::BlockMissed => u64::MAX,
            Cause::ReadAhead => READ_AHEAD_BYTES,
        };
        let mut brought = 0;
        futures::pin_mut!(answers);
        for id in self.ids.iter().copied() {
            if brought >= most {
                break;
            }
            self.streams.come_to(self.stream, &id);
            let Some(answer) = answers.next().await else {
                break;
            };
            match answer? {
                Some(framed) => {
                    brought += framed.len() as u64;
                    arriving.install(id, framed).await?;
                }
                None => self.streams.given_up(self.stream, &[id]),
            }
        }
        Ok(())
    }
}

impl Drop for Claimed {
    fn drop(&mut self) {
        self.streams.given_up(self.stream, &self.ids);
    }
}

/// Why a stream was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    PutLanded,
    BlockMissed,
    /// A block may release one while it is on its way.
    ReadAhead,
}

impl Cause {
    fn name(self) -> &'static str {
        match self {
            Cause::PutLanded => "put_landed",
            Cause::BlockMissed => "block_missed",
            Cause::ReadAhead => "read_ahead",
        }
    }

    fn named(self) -> Named {
        match self {
            Cause::PutLanded | Cause::BlockMissed => Named::Next,
            Cause::ReadAhead => Named::Before,
        }
    }
}

impl Streams {
    fn asked(&self) -> MutexGuard<'_, Asked> {
        self.asked
            .lock()
            .expect("the streamed blob ids are never poisoned")
    }

    fn claim_missed(self: &Arc<Self>, id: BlobId) -> Claimed {
        let mut asked = self.asked();
        let is_next = asked
            .carrying
            .get(&id)
            .is_some_and(|carried| carried.is_next);
        if !is_next {
            asked.carrying.remove(&id);
        }
        self.claimed(asked, Cause::BlockMissed, [id])
    }

    fn claim(self: &Arc<Self>, cause: Cause, ids: impl IntoIterator<Item = BlobId>) -> Claimed {
        self.claimed(self.asked(), cause, ids)
    }

    fn claimed(
        self: &Arc<Self>,
        mut asked: MutexGuard<'_, Asked>,
        cause: Cause,
        ids: impl IntoIterator<Item = BlobId>,
    ) -> Claimed {
        asked.opened += 1;
        let stream = asked.opened;
        let a_block_needs_it = cause != Cause::ReadAhead;
        let ids = ids
            .into_iter()
            .filter(|id| {
                let carried = asked.carrying.get(id);
                let is_free = carried.is_none_or(|carried| {
                    let only_read_ahead = carried.cause == Cause::ReadAhead;
                    only_read_ahead && a_block_needs_it
                });
                if is_free {
                    let carried = Carried {
                        stream,
                        cause,
                        is_next: false,
                    };
                    asked.carrying.insert(*id, carried);
                }
                is_free
            })
            .collect();
        let streams = self.clone();
        Claimed {
            streams,
            stream,
            cause,
            ids,
        }
    }

    fn come_to(&self, stream: u64, id: &BlobId) {
        let mut asked = self.asked();
        let carried = asked.carrying.get_mut(id);
        if let Some(carried) = carried.filter(|carried| carried.stream == stream) {
            carried.is_next = true;
        }
    }

    fn readable(&self, ids: &[BlobId]) {
        let mut asked = self.asked();
        for id in ids {
            asked.carrying.remove(id);
        }
        drop(asked);
        self.answered.notify_waiters();
    }

    fn given_up(&self, stream: u64, ids: &[BlobId]) {
        let mut asked = self.asked();
        for id in ids {
            let carried = asked.carrying.get(id);
            let is_its_own = carried.is_some_and(|carried| carried.stream == stream);
            if is_its_own {
                asked.carrying.remove(id);
            }
        }
        drop(asked);
        self.answered.notify_waiters();
    }

    fn carries(&self, id: &BlobId) -> bool {
        self.asked().carrying.contains_key(id)
    }

    pub(crate) async fn settled(&self, id: &BlobId) {
        loop {
            let mut answered = std::pin::pin!(self.answered.notified());
            answered.as_mut().enable();
            if !self.carries(id) {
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
    let puts = streams.claim(Cause::PutLanded, put_by(daemon, block));
    if puts.ids.is_empty() {
        return;
    }
    stream(daemon, source, puts);
}

pub(crate) fn batch<E: Context>(
    daemon: &Arc<Daemon<E>>,
    source: &Source,
    id: BlobId,
    streams: &Arc<Streams>,
) -> std::result::Result<(), blob::Error> {
    let bundled = daemon.blobs.bundled(&id)?;
    let wanted = daemon.blobs.wanted()?;
    let is_on_its_way = streams.carries(&id);
    let missed = streams.claim_missed(id);
    let others = bundled.into_iter().chain(wanted);
    let beside = streams.claim(Cause::BlockMissed, others.filter(|other| *other != id));
    for claimed in [missed, beside] {
        if !claimed.ids.is_empty() {
            stream(daemon, source, claimed);
        }
    }
    if !is_on_its_way {
        streams.missed_last.send_replace(Some(id));
    }
    Ok(())
}

fn stream<E: Context>(daemon: &Arc<Daemon<E>>, source: &Source, claimed: Claimed) {
    let asking = daemon.clone();
    let source = source.clone();
    daemon.context.child("batch").spawn(move |_| async move {
        streamed(&asking, &source, claimed).await;
    });
}

async fn streamed<E: Context>(daemon: &Daemon<E>, source: &Source, claimed: Claimed) {
    let asked = claimed.ids.len();
    let cause = claimed.cause.name();
    let (arriving, arrived) = arriving();
    let asking = claimed.bring(source.stream_blobs(claimed.ids.clone()), arriving);
    let land = |page: Page| {
        let ids: Vec<BlobId> = page.iter().map(|(id, _)| *id).collect();
        let streams = claimed.streams.clone();
        let readable = move || streams.readable(&ids);
        daemon.blobs.land(page, claimed.cause.named(), readable)
    };
    let batched = landed_beside(asking, arrived, land).await;
    drop(claimed);
    match batched {
        Ok(landed) => tracing::info!(
            target: "ducktape::sync",
            event = "blobs_batched",
            cause,
            asked,
            landed,
            "the node asked its source in one stream for blobs it lacks: those a block put, those one read and every one it still wants, or those beside one it read"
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

/// What streams brought and no landing has taken yet, a segment of bytes at most over all that share
/// it: streams faster than this node's disk wait for it.
#[derive(Clone)]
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
    use std::collections::BTreeSet;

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
    async fn streams_wait_once_a_segment_of_bytes_over_all_of_them_has_not_landed() {
        let (mut arriving, arrived) = arriving();
        let mut beside = arriving.clone();
        let (land, mut landings) = disk();
        let asking = async move {
            let segment = vec![0; SEGMENT_BYTES as usize];
            arriving.install(id(1), segment).await?;
            let first = landings.recv().await.unwrap();
            let mut second = Box::pin(beside.install(id(2), vec![2]));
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
    fn a_fill_asks_for_every_git_object_first_and_in_as_many_streams_as_it_may() {
        let git = |n: u8| BlobId::Sha1([n; 20]);
        let lacked = BTreeSet::from([id(1), id(2), id(255), git(0), git(1), git(255)]);
        let at_once = NonZeroUsize::new(2).unwrap();
        for most in 1..=lacked.len() + 1 {
            let mut asked = Vec::new();
            for whole in git_objects_first(at_once) {
                let mut left = Some(whole);
                while let Some(part) = left {
                    let past = lacked.iter().filter(|id| Some(**id) > part.after);
                    let page: Vec<BlobId> = past.take(most).copied().collect();
                    let next = page.last().copied().filter(|_| page.len() == most);
                    let (missing, rest) = part.its_own_and_the_rest_past(page, next);
                    let shares: Vec<&[BlobId]> = part.shares(&missing).collect();
                    assert_eq!(shares.concat(), missing, "{most} to a page");
                    let is_git = matches!(missing.first(), Some(BlobId::Sha1(_)));
                    let streams = if is_git { at_once.get() } else { 1 };
                    assert_eq!(shares.len(), missing.len().min(streams), "{most} to a page");
                    asked.extend(missing);
                    left = rest;
                }
            }
            let git_first = [git(0), git(1), git(255), id(1), id(2), id(255)];
            assert_eq!(asked, git_first, "{most} to a page");
        }
    }

    fn missed(streams: &Arc<Streams>, ids: impl IntoIterator<Item = u8>) -> Claimed {
        streams.claim(Cause::BlockMissed, ids.into_iter().map(id))
    }

    fn read_ahead(streams: &Arc<Streams>, ids: impl IntoIterator<Item = u8>) -> Claimed {
        streams.claim(Cause::ReadAhead, ids.into_iter().map(id))
    }

    #[test]
    fn a_blob_already_in_a_stream_is_not_claimed_again_until_it_is_answered() {
        let streams = Arc::<Streams>::default();
        let first = missed(&streams, [1, 2]);
        assert_eq!(first.ids, [id(1), id(2)]);
        assert_eq!(missed(&streams, [2, 3]).ids, [id(3)]);
        assert_eq!(read_ahead(&streams, [2, 4]).ids, [id(4)]);
        streams.readable(&[id(2)]);
        assert_eq!(missed(&streams, [2]).ids, [id(2)]);
    }

    #[test]
    fn a_stream_that_is_dropped_carries_no_blob() {
        let streams = Arc::<Streams>::default();
        let ahead = read_ahead(&streams, [1, 2]);
        let read = id(1);
        let mut settled = std::pin::pin!(streams.settled(&read));
        assert_eq!(settled.as_mut().now_or_never(), None);
        drop(ahead);
        assert_eq!(settled.as_mut().now_or_never(), Some(()));
        assert!(!streams.carries(&id(2)));
    }

    #[test]
    fn a_block_asks_itself_for_a_blob_that_is_read_ahead_and_goes_on_with_the_first_to_land() {
        let streams = Arc::<Streams>::default();
        let ahead = read_ahead(&streams, [1, 2]);
        let read = id(1);

        let asked = missed(&streams, [1]);
        assert_eq!(asked.ids, [id(1)]);
        let mut settled = std::pin::pin!(streams.settled(&read));
        assert_eq!(settled.as_mut().now_or_never(), None);
        streams.readable(&[id(1)]);
        assert_eq!(settled.as_mut().now_or_never(), Some(()));

        let asked_again = missed(&streams, [2]);
        drop(ahead);
        assert!(streams.carries(&id(2)), "the block's own stream brings it");
        drop(asked_again);
        assert!(!streams.carries(&id(2)));
    }

    #[tokio::test]
    async fn a_read_ahead_ends_once_it_brought_what_a_block_may_weigh() {
        let streams = Arc::<Streams>::default();
        let half = vec![0; READ_AHEAD_BYTES as usize / 2];
        let answers = || {
            let half = half.clone();
            futures::stream::repeat_with(move || Ok(Some(half.clone())))
        };
        let brought_by = async |claimed: Claimed| {
            let (arriving, mut arrived) = arriving();
            let took = async {
                let mut took = Vec::new();
                while let Some(came) = arrived.recv().await {
                    took.push(came.blob.0);
                }
                took
            };
            let (asked, took) = futures::join!(claimed.bring(answers(), arriving), took);
            asked.unwrap();
            took
        };
        let ahead = read_ahead(&streams, 1..=5);
        assert_eq!(brought_by(ahead).await, [id(1), id(2)]);
        assert!((3..=5).all(|left| !streams.carries(&id(left))));
        let needed = missed(&streams, 1..=5);
        assert_eq!(brought_by(needed).await.len(), 5);
    }

    #[tokio::test]
    async fn a_read_ahead_ends_before_the_next_which_starts_at_the_blob_missed_last() {
        let (began, mut reads) = unbounded_channel();
        let missed = watch::Sender::new(None);
        let reading = reading_ahead(missed.subscribe(), |id| {
            let (ends, ended) = oneshot::channel::<()>();
            began.send((id, ends)).unwrap();
            async move { ended.await.unwrap() }
        });
        let missing = async move {
            missed.send_replace(Some(id(1)));
            let (first, ends) = reads.recv().await.unwrap();
            assert_eq!(first, id(1));
            missed.send_replace(Some(id(2)));
            missed.send_replace(Some(id(3)));
            tokio::task::yield_now().await;
            assert!(reads.try_recv().is_err());
            ends.send(()).unwrap();
            let (last, ends) = reads.recv().await.unwrap();
            assert_eq!(last, id(3));
            drop(missed);
            ends.send(()).unwrap();
        };
        futures::join!(reading, missing);
    }

    #[test]
    fn a_stream_that_ends_leaves_in_flight_a_blob_another_stream_claimed_since() {
        let streams = Arc::<Streams>::default();
        let first = missed(&streams, [1]);
        streams.readable(&[id(1)]);
        let second = missed(&streams, [1]);
        drop(first);
        assert!(streams.carries(&id(1)));
        drop(second);
        assert!(!streams.carries(&id(1)));
    }

    #[test]
    fn a_block_goes_on_with_the_blob_it_stands_at_while_the_rest_of_its_bundle_is_on_its_way() {
        let streams = Arc::<Streams>::default();
        let asked = streams.claim_missed(id(2));
        assert_eq!(asked.ids, [id(2)]);
        let beside = missed(&streams, [1, 2, 3]);
        assert_eq!(beside.ids, [id(1), id(3)]);
        let read = id(2);
        let mut settled = std::pin::pin!(streams.settled(&read));
        assert_eq!(settled.as_mut().now_or_never(), None);
        streams.readable(&[id(2)]);
        assert_eq!(settled.as_mut().now_or_never(), Some(()));
        assert!(streams.carries(&id(1)) && streams.carries(&id(3)));
    }

    #[tokio::test]
    async fn a_block_asks_itself_for_a_blob_unless_it_is_the_next_its_stream_brings() {
        let streams = Arc::<Streams>::default();
        let puts = streams.claim(Cause::PutLanded, [id(1), id(2), id(3)]);
        let (source, answers) = futures::channel::mpsc::unbounded();
        let (arriving, _arrived) = arriving();
        let mut bringing = std::pin::pin!(puts.bring(answers, arriving));
        let asks_itself_for = |n| streams.claim_missed(id(n));

        assert!(bringing.as_mut().now_or_never().is_none());
        assert_eq!(asks_itself_for(1).ids.len(), 0, "it is the next");
        let passed_over = asks_itself_for(3);
        assert_eq!(passed_over.ids, [id(3)], "two are to come before it");

        source.unbounded_send(Ok(Some(vec![0]))).unwrap();
        assert!(bringing.as_mut().now_or_never().is_none());
        assert_eq!(asks_itself_for(1).ids.len(), 0, "it lands");
        assert_eq!(asks_itself_for(2).ids.len(), 0, "it is the next");

        source.unbounded_send(Ok(Some(vec![0]))).unwrap();
        source.unbounded_send(Ok(None)).unwrap();
        bringing.now_or_never().unwrap().unwrap();
        assert!(streams.carries(&id(3)), "the block's own stream brings it");
        drop(passed_over);
        assert!(!streams.carries(&id(3)));
    }

    #[test]
    fn a_read_of_a_blob_no_stream_carries_does_not_wait() {
        let streams = Arc::<Streams>::default();
        let _other = missed(&streams, [5]);
        assert_eq!(streams.settled(&id(1)).now_or_never(), Some(()));
    }
}
