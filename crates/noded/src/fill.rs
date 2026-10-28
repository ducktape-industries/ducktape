// At every start, run fetches the blobs its state names and this node lacks before it applies a
// block: one streamed /v1/blobs from the node the join read its state from, installed several at
// once on the rpc runtime. A block that needs a blob no member gives over halo asks that node too.

use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::stream::{FuturesUnordered, StreamExt as _};

use abi::BlobId;
use blob::service::{Kept, Service, Source};
use statesync::{Exchange as _, Failure, Fault as _, Install as _};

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
    };
    let context = daemon.context.child("fill");
    let streamed = statesync::fill(context, pause, source, missing, &mut held).await;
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
        .filter(|id| !daemon.blobs.store().has(id))
        .collect()
}

pub(crate) fn batch<E: Context>(
    daemon: &Arc<Daemon<E>>,
    source: &Client,
    id: BlobId,
    block: &node::Block,
    batching: &Arc<AtomicBool>,
) {
    let busy = batching.swap(true, Ordering::AcqRel);
    if busy {
        return;
    }
    let mut first = vec![id];
    for put in put_by(daemon, block) {
        if !first.contains(&put) {
            first.push(put);
        }
    }
    let asking = daemon.clone();
    let source = source.clone();
    let batching = batching.clone();
    daemon.context.child("batch").spawn(move |_| async move {
        wanted(&asking, &source, first).await;
        batching.store(false, Ordering::Release);
    });
}

async fn wanted<E: Context>(daemon: &Daemon<E>, source: &Client, first: Vec<BlobId>) {
    let mut ids = first;
    let others: Vec<BlobId> = daemon
        .blobs
        .wanted()
        .into_iter()
        .filter(|wanted| !ids.contains(wanted))
        .collect();
    ids.extend(others);
    let asked = ids.len();
    let mut held = Held {
        blobs: &daemon.blobs,
        landed: BTreeSet::new(),
        keeping: FuturesUnordered::new(),
        width: width(),
        following: None,
    };
    let answers = source.stream_blobs(ids.clone());
    futures::pin_mut!(answers);
    let mut failed: Option<String> = None;
    for id in ids {
        let answer = match answers.next().await {
            Some(Ok(answer)) => answer,
            Some(Err(error)) => {
                failed = Some(error.to_string());
                break;
            }
            None => break,
        };
        let Some(framed) = answer else {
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
    let landed = held.landed.len();
    match failed {
        None => tracing::info!(
            target: "ducktape::sync",
            event = "blobs_batched",
            asked,
            landed,
            "a block read a blob this node lacks; beside fetching it, the node asked its source in one stream for it, every blob the block puts, and every blob it still wants"
        ),
        Some(error) => tracing::warn!(
            target: "ducktape::sync",
            event = "blobs_unbatched",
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

impl Source for Client {
    async fn blob(&self, id: BlobId) -> std::result::Result<Option<Vec<u8>>, &'static str> {
        let mut answers = self
            .blobs(&[id])
            .await
            .map_err(|error| match error.failure() {
                Failure::Transient(reason) => reason,
                Failure::Definite => "source_refused",
            })?;
        match answers.as_mut_slice() {
            [answer] => Ok(answer.take()),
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
        let behind = view.tip().height < *self.tips.borrow();
        if behind {
            return Ok(false);
        }
        for id in unnamed_in(&view, ids, self.now())? {
            self.blobs.store().remove(&id)?;
        }
        Ok(true)
    }
}
