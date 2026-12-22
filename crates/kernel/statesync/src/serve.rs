use std::collections::BTreeMap;
use std::ops::Range;
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use abi::{ProgramId, Refusal, reason};
use arc_swap::ArcSwap;
use commonware_codec::{Copying, DecodeExt as _, Encode as _, EncodeSize as _};
use commonware_consensus::types::Height;
use commonware_cryptography::{Hasher as _, Sha256};
use consensus::MarshalMailbox;
use futures::TryStreamExt as _;
use host::Tip;
use node::Node;
use state::{Serving, Source as _, SyncRequest, SyncResponse, SyncTarget};

use crate::wire::{Head, Manifest, Request, Response};
use crate::{Anchor, Context};

pub trait Anchors: Send + Sync {
    fn anchor(&self, tip: Tip) -> impl Future<Output = Option<Anchor>> + Send;
}

impl Anchors for MarshalMailbox {
    async fn anchor(&self, tip: Tip) -> Option<Anchor> {
        if tip.height == 0 {
            let genesis = self.get_block(Height::zero()).await?;
            return Some(Anchor::Genesis(genesis.inner().clone()));
        }
        self.get_finalization(Height::new(tip.height))
            .await
            .map(Anchor::Finalized)
    }
}

pub struct Published<E: Context> {
    tip: Tip,
    anchor: Option<Anchor>,
    programs: BTreeMap<ProgramId, Arc<Serving<E>>>,
    rules: Vec<u8>,
}

impl<E: Context> Anchors for Published<E> {
    async fn anchor(&self, tip: Tip) -> Option<Anchor> {
        let ours = tip == self.tip;
        ours.then(|| self.anchor.clone()).flatten()
    }
}

impl<E: Context> Published<E> {
    pub fn of(node: &Node<E>, anchor: Option<Anchor>) -> node::Result<Published<E>> {
        let programs = node
            .host()
            .store()
            .commitments()
            .map(|(program, commitment)| (program.clone(), commitment.serving()))
            .collect();
        Ok(Published {
            tip: node.tip()?,
            anchor,
            programs,
            rules: abi::encode(node.recovery()),
        })
    }

    pub fn tip(&self) -> Tip {
        self.tip
    }

    pub fn serving(&self, program: &str) -> Option<&Arc<Serving<E>>> {
        self.programs.get(program)
    }
}

pub struct Holds<E: Context> {
    held: Arc<ArcSwap<Vec<Weak<Pinned<E>>>>>,
    numbered: Arc<AtomicU64>,
}

/// A held head's programs a joiner has not synced yet, by the hold's number.
struct Pinned<E: Context> {
    number: u64,
    programs: Mutex<BTreeMap<ProgramId, Arc<Serving<E>>>>,
}

impl<E: Context> Pinned<E> {
    fn programs(&self) -> std::sync::MutexGuard<'_, BTreeMap<ProgramId, Arc<Serving<E>>>> {
        self.programs.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<E: Context> Default for Holds<E> {
    fn default() -> Holds<E> {
        Holds {
            held: Arc::default(),
            numbered: Arc::default(),
        }
    }
}

impl<E: Context> Clone for Holds<E> {
    fn clone(&self) -> Holds<E> {
        Holds {
            held: self.held.clone(),
            numbered: self.numbered.clone(),
        }
    }
}

impl<E: Context> Holds<E> {
    pub fn hold(&self, published: &Published<E>) -> Hold<E> {
        let pinned = Arc::new(Pinned {
            number: self.numbered.fetch_add(1, Ordering::Relaxed),
            programs: Mutex::new(published.programs.clone()),
        });
        let mine = Arc::downgrade(&pinned);
        self.held.rcu(|held| {
            let mut kept: Vec<_> = held
                .iter()
                .filter(|other| other.strong_count() > 0)
                .cloned()
                .collect();
            kept.push(mine.clone());
            kept
        });
        Hold {
            pinned,
            holds: self.clone(),
        }
    }

    pub fn serving(&self, hold: u64, program: &str) -> Option<Arc<Serving<E>>> {
        self.held
            .load()
            .iter()
            .filter_map(Weak::upgrade)
            .find(|pinned| pinned.number == hold)?
            .programs()
            .get(program)
            .cloned()
    }

    pub fn release(&self, hold: u64, program: &str) {
        let pinned = self
            .held
            .load()
            .iter()
            .filter_map(Weak::upgrade)
            .find(|pinned| pinned.number == hold);
        let Some(pinned) = pinned else {
            return;
        };
        pinned.programs().remove(program);
    }

    fn covering(&self, program: &str, request: &SyncRequest) -> Option<Arc<Serving<E>>> {
        self.held
            .load()
            .iter()
            .filter_map(Weak::upgrade)
            .find_map(|pinned| {
                let programs = pinned.programs();
                let serving = programs.get(program)?;
                let bounds = serving.bounds();
                let covers = bounds.start <= *request.start() && *request.size() <= bounds.end;
                covers.then(|| serving.clone())
            })
    }
}

pub struct Hold<E: Context> {
    pinned: Arc<Pinned<E>>,
    holds: Holds<E>,
}

impl<E: Context> Hold<E> {
    pub fn number(&self) -> u64 {
        self.pinned.number
    }
}

impl<E: Context> Drop for Hold<E> {
    fn drop(&mut self) {
        let mine = Arc::downgrade(&self.pinned);
        self.holds.held.rcu(|held| {
            held.iter()
                .filter(|other| other.strong_count() > 0 && !other.ptr_eq(&mine))
                .cloned()
                .collect::<Vec<_>>()
        });
    }
}

/// What one sync answer reads at most: operations up to `bytes`, for up to `time`.
#[derive(Clone, Copy, Debug)]
pub struct AnswerBounds {
    pub bytes: usize,
    pub time: Duration,
}

impl Default for AnswerBounds {
    fn default() -> AnswerBounds {
        AnswerBounds {
            bytes: abi::BLOCK_BYTES,
            time: Duration::from_secs(10),
        }
    }
}

pub enum Served {
    Answered(Response),
    Unanchored {
        tip: Tip,
        targets: BTreeMap<ProgramId, SyncTarget>,
    },
}

pub async fn serve<E: Context>(
    published: &Published<E>,
    holds: &Holds<E>,
    request: Request,
    bounds: AnswerBounds,
) -> Served {
    match request {
        Request::Head => head(published),
        Request::Sync { program, request } => {
            Served::Answered(sync(published, holds, &program, &request, bounds).await)
        }
        Request::Release { hold, program } => {
            holds.release(hold, &program);
            Served::Answered(Response::Released)
        }
        Request::Rules { at } => Served::Answered(rules(published, at, bounds)),
    }
}

fn rules<E: Context>(published: &Published<E>, at: u64, bounds: AnswerBounds) -> Response {
    let whole = published.rules.as_slice();
    let Some(rest) = usize::try_from(at).ok().and_then(|at| whole.get(at..)) else {
        return refused(reason::NOT_FOUND, "the cursor is past the protocol record");
    };
    let taken = rest.len().min(bounds.bytes.max(1));
    let next = (taken < rest.len()).then(|| at + taken as u64);
    Response::Rules {
        hash: Sha256::hash(&[whole]).0,
        bytes: rest[..taken].to_vec(),
        next,
    }
}

pub async fn anchored<A: Anchors>(served: Served, anchors: &A) -> Response {
    let (tip, targets) = match served {
        Served::Answered(response) => return response,
        Served::Unanchored { tip, targets } => (tip, targets),
    };
    let Some(anchor) = anchors.anchor(tip).await else {
        return refused(reason::NOT_FOUND, "the tip has no anchor to start from");
    };
    Response::Head(Head {
        tip,
        anchor,
        targets,
    })
}

pub fn held<E: Context>(published: Arc<Published<E>>, holds: &Holds<E>) -> (Served, Hold<E>) {
    (head(&published), holds.hold(&published))
}

fn head<E: Context>(published: &Published<E>) -> Served {
    Served::Unanchored {
        tip: published.tip,
        targets: targets(published),
    }
}

pub fn manifest<E: Context>(node: &Node<E>) -> Result<Manifest, Refusal> {
    let published = Published::of(node, None)
        .map_err(|error| Refusal::new(reason::NOT_FOUND, error.to_string()))?;
    Ok(Manifest {
        tip: published.tip,
        targets: targets(&published),
    })
}

fn targets<E: Context>(published: &Published<E>) -> BTreeMap<ProgramId, SyncTarget> {
    published
        .programs
        .iter()
        .map(|(program, serving)| (program.clone(), serving.target.clone()))
        .collect()
}

async fn sync<E: Context>(
    published: &Published<E>,
    holds: &Holds<E>,
    program: &str,
    request: &[u8],
    bounds: AnswerBounds,
) -> Response {
    let Some(newest) = published.programs.get(program) else {
        return refused(
            reason::UNKNOWN_PROGRAM,
            "the program is not on this network",
        );
    };
    let request = match SyncRequest::decode(Copying(request)) {
        Ok(request) => request,
        Err(error) => return refused(reason::PROTOCOL, error),
    };
    let retained = newest.bounds().start;
    let serving = if *request.start() < retained {
        holds.covering(program, &request)
    } else {
        Some(newest.clone())
    };
    let Some(serving) = serving else {
        tracing::debug!(
            target: "ducktape::sync",
            event = "sync_refused",
            program,
            reason = "pruned",
            start = *request.start(),
            retained,
        );
        return refused(
            reason::STALE,
            "this node pruned the operations the request starts at; read the head again",
        );
    };
    match answer(&serving, request, bounds).await {
        Ok(response) => Response::Sync(response.encode().to_vec()),
        Err(error) => refused(reason::INVALID_INPUT, error),
    }
}

async fn answer<E: Context>(
    serving: &Serving<E>,
    request: SyncRequest,
    bounds: AnswerBounds,
) -> state::Result<SyncResponse> {
    let SyncRequest::Operations {
        size,
        start,
        max_ops,
    } = request
    else {
        return serving.serve(request).await;
    };
    let end = size.min(start.saturating_add(max_ops.get()));
    let operations = read_within(serving, *start..*end, bounds).await?;
    let read = start.saturating_add(operations.len() as u64);
    let proof = serving.prove(size, start..read).await?;
    Ok(SyncResponse::Operations { proof, operations })
}

async fn read_within<E: Context>(
    serving: &Serving<E>,
    wanted: Range<u64>,
    bounds: AnswerBounds,
) -> state::Result<Vec<state::Op>> {
    let begun = Instant::now();
    let mut replayed = pin!(serving.replay(wanted).await?);
    let mut operations = Vec::new();
    let mut bytes = 0usize;
    while let Some(read) = replayed.try_next().await? {
        for operation in read {
            bytes = bytes.saturating_add(operation.encode_size());
            operations.push(operation);
            let fills_the_bytes = bytes >= bounds.bytes;
            let out_of_time = begun.elapsed() >= bounds.time;
            let answered = fills_the_bytes || out_of_time;
            if answered {
                return Ok(operations);
            }
        }
    }
    Ok(operations)
}

fn refused(reason: &str, sentence: impl ToString) -> Response {
    Response::Refused(Refusal::new(reason, sentence.to_string()))
}
