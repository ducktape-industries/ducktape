// At every start, run fetches the blobs its state names and this node lacks before it applies a
// block: one streamed /v1/blobs from the node the join read its state from, installed several at
// once on the rpc runtime. A block missing a blob waits on the stream carrying it, then asks halo.

use std::collections::{BTreeMap, BTreeSet, btree_map};
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use futures::stream::{FuturesUnordered, StreamExt as _};

use abi::BlobId;
use blob::service::{Kept, Service, Source};
use statesync::{Exchange as _, Install as _};

use crate::exchange::Synced;
use crate::{Client, Context, Daemon, Error, Result, View, offload};

pub(crate) async fn fill<E: Context>(
    daemon: Arc<Daemon<E>>,
    source: Client,
    following: futures::channel::oneshot::Sender<()>,
) {
    let missing = match missing(&daemon).await {
        Ok(missing) => missing,
        Err(error) => return unfilled("missing_unread", &error),
    };
    if missing.is_empty() {
        return;
    }
    let blobs = missing.len();
    let began = Instant::now();
    let pause = Duration::from_millis(daemon.descriptor.block_time_ms);
    let mut held = Held {
        blobs: &daemon.blobs,
        landed: BTreeSet::new(),
        keeping: FuturesUnordered::new(),
        width: width(),
        following: Some(following),
        streams: None,
    };
    let context = daemon.context.child("fill");
    let streamed =
        statesync::fill(context, pause, Synced(source.clone()), missing, &mut held).await;
    let drained = held.drained().await;
    let filled = streamed.and_then(|unserved| drained.map(|()| unserved));
    held.follow();
    match &filled {
        Ok(unserved) => tracing::info!(
            target: "ducktape::sync",
            event = "blobs_filled",
            blobs,
            unserved = unserved.len(),
            elapsed_s = began.elapsed().as_secs(),
            "the node fetched every blob its state named when it started that its source still served; it applies blocks from now"
        ),
        Err(error) => unfilled("fill_failed", error),
    }
    if let Err(error) = settled(&daemon, held.landed).await {
        tracing::warn!(
            target: "ducktape::sync",
            event = "blobs_unsettled",
            %error,
            reason = "unnamed_unread",
            "the node keeps the blobs it fetched without knowing that its state still names each"
        );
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
    source: &Client,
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
    source: &Client,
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
    source: &Client,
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
    source: &Client,
    claimed: Claimed,
    streams: &Streams,
    cause: &'static str,
) {
    let Claimed { stream, ids } = claimed;
    let asked = ids.len();
    let mut held = Held {
        blobs: &daemon.blobs,
        landed: BTreeSet::new(),
        keeping: FuturesUnordered::new(),
        width: width(),
        following: None,
        streams: Some((streams, stream)),
    };
    let synced = Synced(source.clone());
    let answers = synced.stream_blobs(ids.clone());
    futures::pin_mut!(answers);
    let mut failed: Option<String> = None;
    for id in ids.iter().copied() {
        let answer = match answers.next().await {
            Some(Ok(answer)) => answer,
            Some(Err(error)) => {
                failed = Some(error.to_string());
                break;
            }
            None => break,
        };
        let Some(framed) = answer else {
            streams.answered(stream, &[id]);
            continue;
        };
        if let Err(error) = held.install(id, framed).await {
            failed = Some(error.to_string());
            break;
        }
    }
    if let Err(error) = held.drained().await {
        failed.get_or_insert(error.to_string());
    }
    streams.answered(stream, &ids);
    let landed = held.landed.len();
    match failed {
        None => tracing::info!(
            target: "ducktape::sync",
            event = "blobs_batched",
            cause,
            asked,
            landed,
            "the node asked its source in one stream for blobs a block put or read that it lacks, with every blob it still wants"
        ),
        Some(error) => tracing::warn!(
            target: "ducktape::sync",
            event = "blobs_unbatched",
            cause,
            asked,
            landed,
            %error,
            "the source did not stream every blob the node asked for, or one did not install; each block still fetches what it reads on its own"
        ),
    }
}

fn width() -> usize {
    std::thread::available_parallelism().map_or(1, NonZeroUsize::get)
}

fn unfilled(reason: &'static str, error: &dyn std::fmt::Display) {
    tracing::warn!(
        target: "ducktape::sync",
        event = "blobs_unfilled",
        %error,
        reason,
        "the node stopped fetching the blobs it lacks; it applies blocks and fetches each when it is first read"
    );
}

async fn missing<E: Context>(daemon: &Daemon<E>) -> Result<Vec<BlobId>> {
    let view = daemon.view()?;
    Ok(offload(move || view.source().missing_blobs()).await??)
}

type Keep = (BlobId, std::result::Result<Kept, &'static str>);

struct Held<'a> {
    blobs: &'a Service,
    landed: BTreeSet<BlobId>,
    keeping: FuturesUnordered<Pin<Box<dyn Future<Output = Keep> + Send + 'a>>>,
    width: usize,
    following: Option<futures::channel::oneshot::Sender<()>>,
    streams: Option<(&'a Streams, u64)>,
}

impl Held<'_> {
    fn follow(&mut self) -> bool {
        let Some(following) = self.following.take() else {
            return false;
        };
        let _ = following.send(());
        true
    }

    fn kept(&mut self, (id, kept): Keep) -> statesync::Result<()> {
        if let Some((streams, stream)) = self.streams {
            streams.answered(stream, &[id]);
        }
        match kept {
            Ok(Kept::Landed) => {
                self.landed.insert(id);
                Ok(())
            }
            Ok(Kept::Elsewhere) => Ok(()),
            Err(reason) => Err(statesync::Error::Install(id, reason.into())),
        }
    }

    async fn drained(&mut self) -> statesync::Result<()> {
        let mut first = Ok(());
        while let Some(keep) = self.keeping.next().await {
            let kept = self.kept(keep);
            first = first.and(kept);
        }
        first
    }
}

impl statesync::Install for Held<'_> {
    async fn install(&mut self, id: BlobId, framed: Vec<u8>) -> statesync::Result<()> {
        let blobs = self.blobs;
        self.keeping
            .push(Box::pin(async move { (id, blobs.keep(id, framed).await) }));
        let full = self.keeping.len() >= self.width;
        if !full {
            return Ok(());
        }
        match self.keeping.next().await {
            Some(keep) => self.kept(keep),
            None => Ok(()),
        }
    }

    fn cut(&mut self) {
        let released = self.follow();
        if released {
            tracing::warn!(
                target: "ducktape::sync",
                event = "blobs_deferred",
                reason = "source_cut",
                "the source did not answer the whole fill; the node applies blocks while it keeps asking"
            );
        }
    }
}

impl Source for Synced {
    async fn blob(&self, id: BlobId) -> std::result::Result<Option<Vec<u8>>, &'static str> {
        let mut answers = self
            .0
            .blobs(&[id])
            .await
            .map_err(|error| error.transient().unwrap_or("source_refused"))?;
        match answers.pop() {
            Some(answer) if answers.is_empty() => answer.held().map_err(|_| "source_unserved"),
            _ => Err("source_misanswered"),
        }
    }
}

async fn settled<E: Context>(daemon: &Arc<Daemon<E>>, landed: BTreeSet<BlobId>) -> Result<()> {
    if landed.is_empty() {
        return Ok(());
    }
    let mut tips = daemon.tips.subscribe();
    loop {
        let stopped = tips.changed().await.is_err();
        if stopped {
            return Ok(());
        }
        let view = daemon.view()?;
        let now = daemon.now();
        let ids = landed.clone();
        let unnamed = offload(move || unnamed_in(&view, &ids, now)).await??;
        if unnamed.is_empty() {
            return Ok(());
        }
        match daemon.drop_unnamed(unnamed.into_iter().collect()).await {
            Ok(true) | Err(Error::Stopped) => return Ok(()),
            Ok(false) => {}
            Err(error) => return Err(error),
        }
    }
}

fn view_is_current(viewed: u64, tip: u64) -> bool {
    viewed >= tip
}

fn unnamed_in<E: Context>(view: &View<E>, ids: &BTreeSet<BlobId>, now: u64) -> Result<Vec<BlobId>> {
    let source = view.source();
    let unnamed = tokio::runtime::Handle::current().block_on(source.unnamed(ids, now))?;
    Ok(unnamed)
}

impl<E: Context> Daemon<E> {
    pub async fn drop_unnamed(self: &Arc<Self>, ids: BTreeSet<BlobId>) -> Result<bool> {
        let daemon = self.clone();
        offload(move || {
            let held = tokio::runtime::Handle::current().block_on(daemon.hold())?;
            let dropped = daemon.unnamed_dropped(&held, &ids);
            held.release();
            dropped
        })
        .await?
    }

    pub fn unnamed_dropped(&self, _held: &crate::Held, ids: &BTreeSet<BlobId>) -> Result<bool> {
        let view = self.view()?;
        let current = view_is_current(view.tip().height, *self.tips.borrow());
        if !current {
            return Ok(false);
        }
        for id in unnamed_in(&view, ids, self.now())? {
            self.blobs.store().remove(&id)?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use abi::BlobId;
    use futures::FutureExt as _;

    use super::Streams;

    fn id(n: u8) -> BlobId {
        BlobId::Sha256([n; 32])
    }

    #[test]
    fn unnamed_blobs_are_dropped_only_from_a_view_at_the_tip() {
        assert!(super::view_is_current(9, 9));
        assert!(
            !super::view_is_current(8, 9),
            "the newest view lags the tip"
        );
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
