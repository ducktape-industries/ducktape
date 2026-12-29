mod own;
mod remote;
mod serve;
mod trust;
mod wire;

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use abi::{BlobId, ProgramId, Refusal, reason};
use chain_frame::finalized::{Certificate, OwnBlocks, validators_of};
use clock::Context;
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_cryptography::{Hasher as _, Sha256};
use commonware_parallel::Sequential;
use commonware_runtime::Handle;
use disk::Damage;
use futures::stream::FuturesUnordered;
use futures::{FutureExt as _, Stream, StreamExt as _};
use host::ComingCode;
use host::protocol::Recovery;
use light::Followed;
use node::{Node, Rules, Synced};
use state::{Adoption, Commitment, Files, SyncFailure, SyncTarget, commitment_name};

use trust::{Standing, has_passed, is_an_epoch_past, standing};

pub use chain_frame::finalized::Anchor;
pub use own::taken_back;
pub use remote::Remote;
pub use serve::{
    Anchors, AnswerBounds, Hold, Holds, Published, Served, anchored, held, manifest, serve,
};
pub use wire::{Form, Head, Manifest, Request, Response};

pub const ATTEMPTS_PER_LINE: u64 = 10;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Host(#[from] host::Error),
    #[error(transparent)]
    Node(#[from] node::Error),
    #[error(transparent)]
    State(#[from] state::Error),
    #[error("the old state store could not be removed: {0}")]
    Emptied(std::io::Error),
    #[error("the exchange failed: {0}")]
    Exchange(Box<dyn std::error::Error + Send + Sync>),
    #[error("the peer refused: {}: {}", .0.reason, .0.sentence)]
    Refused(Refusal),
    #[error("the peer answered another request: {0:?}")]
    Answer(Box<Response>),
    #[error("the peer's answer does not decode: {0}")]
    Codec(#[from] commonware_codec::Error),
    #[error("the peer's packed answer does not unpack: {0}")]
    Unpacked(std::io::Error),
    #[error("the peer's head names a tip its anchor and state do not")]
    Head,
    #[error(
        "the validators the state names for epoch {epoch} are not ones this node trusts, so the \
         state may be anyone's"
    )]
    Untrusted { epoch: u64 },
    #[error(
        "the source is behind: its newest block is in epoch {epoch}, and this node trusts its \
         network's validators from epoch {trusted} on; join again once the source has caught up, \
         or through another member"
    )]
    Behind { epoch: u64, trusted: u64 },
    #[error("the adopted root {actual:?} differs from the finalized root {expected:?}")]
    Root {
        expected: abi::Root,
        actual: abi::Root,
    },
    #[error("the adopted state belongs to another network")]
    Network,
    #[error(
        "the tip's certificate does not verify against the validators seated for epoch {epoch}"
    )]
    Certificate { epoch: u64 },
    #[error("the tip's certificate names epoch {epoch} and the state records no validators for it")]
    Unrecorded { epoch: u64 },
    #[error("the state names blob {0:?} and the peer does not serve it")]
    Blob(BlobId),
    #[error("the peer answered {answered} blobs of the {asked} asked")]
    Blobs { asked: usize, answered: usize },
    #[error("blob {0:?} does not install: {1}")]
    Install(BlobId, Box<dyn std::error::Error + Send + Sync>),
    #[error("the source's protocol record does not read whole")]
    Rules,
    #[error("the sync stopped short of the head it was to reach")]
    Stopped,
    #[error("the source did not answer the sync of the head it named: {0}")]
    Unanswered(&'static str),
}

impl Error {
    pub fn state_damage(&self) -> Damage {
        match self {
            Error::Host(error) => error.state_damage(),
            Error::Node(error) => error.state_damage(),
            Error::State(error) => state::damage(error),
            _ => Damage::None,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub type Holding = Box<dyn std::any::Any + Send>;

pub type Ending = std::pin::Pin<Box<dyn Future<Output = ()> + Send>>;

type Stopped = futures::future::Shared<Ending>;

type Open<E> = BTreeMap<ProgramId, Files<E>>;

/// A source's head and the number of the hold it keeps on it while `ending` is pending.
pub struct Held {
    pub head: Response,
    pub hold: Option<u64>,
    pub ending: Ending,
}

impl Held {
    pub fn unheld(head: Response) -> Held {
        Held {
            head,
            hold: None,
            ending: Box::pin(futures::future::pending()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Transient(&'static str),
    Definite,
}

pub trait Fault: std::error::Error + Send + Sync + 'static {
    fn failure(&self) -> Failure;
}

impl Fault for Infallible {
    fn failure(&self) -> Failure {
        match *self {}
    }
}

pub trait Exchange: Clone + Send + Sync + 'static {
    type Error: Fault;

    fn exchange(
        &self,
        request: Request,
    ) -> impl Future<Output = std::result::Result<Response, Self::Error>> + Send;

    fn hold(
        &self,
        past: Option<u64>,
    ) -> impl Future<Output = std::result::Result<Held, Self::Error>> + Send;

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = std::result::Result<Option<Vec<u8>>, Self::Error>> + Send;

    fn trusted(&self) -> impl Future<Output = std::result::Result<Followed, Self::Error>> + Send;

    fn founded(&self) -> Option<u64> {
        None
    }

    fn turn(&self) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
}

pub trait Install: Send {
    fn install(&mut self, id: BlobId, framed: Vec<u8>) -> impl Future<Output = Result<()>> + Send;
}

/// Lays a source's snapshot where [state::taken_in] takes it in from.
pub trait Place: Send {
    type Error: Fault;

    fn place(
        &mut self,
        name: &str,
    ) -> impl Future<Output = std::result::Result<Option<Head>, Self::Error>> + Send;

    fn discard(&mut self) -> impl Future<Output = std::result::Result<(), Self::Error>> + Send;
}

pub struct Unplaced;

impl Place for Unplaced {
    type Error = Infallible;

    async fn place(&mut self, _: &str) -> std::result::Result<Option<Head>, Infallible> {
        Ok(None)
    }

    async fn discard(&mut self) -> std::result::Result<(), Infallible> {
        Ok(())
    }
}

pub struct Joined<E: Context> {
    pub node: Node<E>,
    pub anchor: Anchor,
}

impl<E: Context> Joined<E> {
    async fn over(mut node: Node<E>, anchor: Anchor) -> Result<Joined<E>> {
        node.learn_renames().await?;
        Ok(Joined { node, anchor })
    }
}

pub async fn join<E: Context, X: Exchange>(
    context: E,
    name: &str,
    dir: &Path,
    network: Vec<u8>,
    pause: Duration,
    exchange: X,
) -> Result<Joined<E>> {
    join_with(context, name, dir, network, pause, exchange, Unplaced).await
}

pub async fn join_with<E: Context, X: Exchange, P: Place>(
    context: E,
    name: &str,
    dir: &Path,
    network: Vec<u8>,
    pause: Duration,
    exchange: X,
    place: P,
) -> Result<Joined<E>> {
    let asking = Asking {
        context: context.child("ask"),
        exchange,
        pause,
    };
    let placed = placed(&context, name, &asking, place).await?;
    let rules = rules(dir, &asking).await?;
    adopting(
        context,
        name,
        Over::Dir(dir),
        Adoption::default(),
        network,
        &asking,
        None,
        placed,
        rules,
        None,
    )
    .await
}

pub async fn rejoin<E: Context, X: Exchange>(
    context: E,
    name: &str,
    dir: &Path,
    network: Vec<u8>,
    pause: Duration,
    exchange: X,
    own: Option<&dyn OwnBlocks>,
) -> Result<Joined<E>> {
    let asking = Asking {
        context: context.child("ask"),
        exchange,
        pause,
    };
    let rules = rules(dir, &asking).await?;
    adopting(
        context,
        name,
        Over::Dir(dir),
        Adoption::default(),
        network,
        &asking,
        None,
        None,
        rules,
        own,
    )
    .await
}

/// A head past the block a node is at, held for it by the member that gave it until this goes.
pub struct Ahead {
    past: u64,
    head: Head,
    hold: Option<u64>,
    ending: Ending,
}

impl Ahead {
    pub fn height(&self) -> u64 {
        self.head.tip.height
    }
}

pub async fn ahead<E: Context, X: Exchange>(
    context: E,
    pause: Duration,
    exchange: X,
    past: u64,
) -> Result<Ahead> {
    let asking = Asking {
        context,
        exchange,
        pause,
    };
    let (head, hold, ending) = held_head(&asking, Some(past)).await?;
    Ok(Ahead {
        past,
        head,
        hold,
        ending,
    })
}

/// Takes the state at the head `ahead` holds in place of the one released. It turns to a later head only
/// where that hold ends, or the source went on too far meanwhile.
#[allow(clippy::too_many_arguments)]
pub async fn readopt<E: Context, X: Exchange>(
    context: E,
    name: &str,
    parts: host::Parts,
    adoption: Adoption<E>,
    network: Vec<u8>,
    pause: Duration,
    exchange: X,
    ahead: Ahead,
    recovery: Recovery,
) -> Result<Joined<E>> {
    let asking = Asking {
        context: context.child("ask"),
        exchange,
        pause,
    };
    adopting(
        context,
        name,
        Over::Parts(parts),
        adoption,
        network,
        &asking,
        Some(ahead),
        None,
        Rules::Kept(Box::new(recovery)),
        None,
    )
    .await
}

enum Over<'a> {
    Dir(&'a Path),
    Parts(host::Parts),
}

impl<'a> Over<'a> {
    fn dir(&self) -> Option<&'a Path> {
        match self {
            Over::Dir(dir) => Some(*dir),
            Over::Parts(_) => None,
        }
    }

    fn opened(&mut self) -> Result<host::Parts> {
        let parts = match self {
            Over::Dir(dir) => {
                emptied(&dir.join(host::STATE_DIR))?;
                host::Parts::open(dir)?
            }
            Over::Parts(parts) => return Ok(parts.clone()),
        };
        *self = Over::Parts(parts.clone());
        Ok(parts)
    }
}

async fn rules<E: Context, X: Exchange>(dir: &Path, asking: &Asking<E, X>) -> Result<Rules> {
    let mut own = None;
    if Recovery::installed(dir) {
        let recovery = Box::new(Recovery::read(dir)?);
        let settled = !recovery.unrecorded()?;
        if settled {
            return Ok(Rules::Kept(recovery));
        }
        own = Some(recovery);
    }
    let refusal = match recorded(asking).await {
        Ok(theirs) => {
            let theirs = Box::new(theirs);
            return Ok(Rules::Answered { theirs, own });
        }
        Err(Error::Refused(refusal)) => refusal,
        Err(error) => return Err(error),
    };
    match (own, asking.exchange.founded()) {
        (Some(own), _) => Ok(Rules::Kept(own)),
        (None, Some(time)) => Ok(Rules::Unrecorded { time }),
        (None, None) => Err(Error::Refused(refusal)),
    }
}

async fn recorded<E: Context, X: Exchange>(asking: &Asking<E, X>) -> Result<Recovery> {
    let mut record = Vec::new();
    let mut named = None;
    loop {
        let at = record.len() as u64;
        let (hash, bytes, next) = match asking.ask(Request::Rules { at }).await? {
            Response::Rules { hash, bytes, next } => (hash, bytes, next),
            Response::Refused(refusal) => return Err(Error::Refused(refusal)),
            other => return Err(Error::Answer(Box::new(other))),
        };
        if *named.get_or_insert(hash) != hash {
            return Err(Error::Rules);
        }
        record.extend_from_slice(&bytes);
        match next {
            None => break,
            Some(next) if !bytes.is_empty() && next == record.len() as u64 => {}
            Some(_) => return Err(Error::Rules),
        }
    }
    if named != Some(Sha256::hash(&[record.as_slice()]).0) {
        return Err(Error::Rules);
    }
    abi::decode(&record).map_err(|_| Error::Rules)
}

fn emptied(state: &Path) -> Result<()> {
    match std::fs::remove_dir_all(state) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(Error::Emptied(error)),
        _ => Ok(()),
    }
}

#[allow(clippy::too_many_arguments)]
async fn adopting<E: Context, X: Exchange>(
    mut context: E,
    name: &str,
    mut over: Over<'_>,
    mut adoption: Adoption<E>,
    network: Vec<u8>,
    asking: &Asking<E, X>,
    mut ahead: Option<Ahead>,
    mut placed: Option<Placed<E>>,
    rules: Rules,
    own: Option<&dyn OwnBlocks>,
) -> Result<Joined<E>> {
    let dir = over.dir();
    let past = ahead.as_ref().map(|ahead| ahead.past);
    let mut retargets: u64 = 0;
    let mut nearest = None;
    let mut healed = false;
    let mut fetched = BTreeSet::new();
    loop {
        let begun = match placed.take() {
            Some(placed) => begun(asking, placed, &mut adoption.files, own).await?,
            None => None,
        };
        let Begun {
            head,
            followed,
            commitments,
        } = match begun {
            Some(begun) => begun,
            None => {
                let sought = Sought {
                    past,
                    ahead: ahead.take(),
                };
                adopted_head(&context, name, asking, sought, &mut adoption.files, own).await?
            }
        };
        let synced = Synced {
            height: head.tip.height,
            commitments,
        };
        let adopted = Node::adopt_over(
            context.child("node"),
            name,
            over.opened()?,
            synced,
            &mut adoption,
            rules.clone(),
        )
        .await;
        let mut node = match adopted {
            Ok(node) => node,
            Err(error) => {
                let heals = !healed && error.state_damage() != Damage::None;
                if !heals {
                    return Err(error.into());
                }
                healed = true;
                adoption = Adoption::default();
                unkept(&context, name, &head, &error).await?;
                continue;
            }
        };
        let state_names_this_network = node.network() == network;
        if !state_names_this_network {
            return Err(Error::Network);
        }
        let state_records_the_tip = node.tip()? == head.tip;
        if !state_records_the_tip {
            return Err(Error::Head);
        }
        if let Anchor::Finalized(certificate) = &head.anchor {
            verified(&mut context, &network, &node, certificate)?;
        }
        let vouched = match own {
            Some(own) => own::vouched(&node, own).await?,
            None => false,
        };
        let stands = match vouched {
            true => Standing::Trusted,
            false => standing(&node, &head, &followed?)?,
        };
        let short = match stands {
            Standing::Passed { epoch, trusted } => Some(Short::Passed { epoch, trusted }),
            Standing::Trusted => {
                let code = unheld_code(&node)?;
                let mut joining = Joining {
                    context: &asking.context,
                    coming: Arc::new(node.host().coming_code()?),
                    compiling: FuturesUnordered::new(),
                    fetched: &mut fetched,
                };
                let unserved = installed(asking, code, &mut joining).await?;
                joining.compiled_but(0).await?;
                let short = unserved.first().map(|blob| Short::Unserved { blob: *blob });
                if short.is_none() {
                    node.sync_code()?;
                }
                short
            }
        };
        let (reason, left) = match short {
            Some(short) => {
                let source_moved = crate::head(asking).await?.tip != head.tip;
                if !source_moved {
                    return Err(short.into());
                }
                (short.reason(), None)
            }
            None => {
                let left = match vouched {
                    true => None,
                    false => left_behind(asking, &head).await,
                };
                let is_nearer = left.is_some_and(|left| nearest.is_none_or(|before| left < before));
                if !is_nearer {
                    if retargets > 0 {
                        node.host().mark_unnamed(&fetched, node.now()).await?;
                    }
                    let joined = Joined::over(node, head.anchor).await?;
                    if let Some(dir) = dir {
                        joined.node.recovery().install(dir)?;
                    }
                    return Ok(joined);
                }
                nearest = left;
                ("left_behind", left)
            }
        };
        let rewritten = adoption.replaced().len();
        (_, adoption) = node.release().await?;
        retargets += 1;
        tracing::info!(
            target: "ducktape::sync",
            event = "join_retargeted",
            reason,
            height = head.tip.height,
            left_behind = left,
            rewritten,
            retargets,
            "the source moved past the state the join adopted; it reads the head again"
        );
    }
}

async fn left_behind<E: Context, X: Exchange>(asking: &Asking<E, X>, head: &Head) -> Option<u64> {
    let Ok(Response::Head(now)) = asking.exchange.exchange(Request::Head).await else {
        return None;
    };
    let is_worth_a_pass = is_an_epoch_past(&now, head);
    is_worth_a_pass.then(|| now.tip.height.saturating_sub(head.tip.height))
}

/// Why an adopted state is not the one to run, though its source may give a later one that is.
enum Short {
    /// The source no longer serves code the state runs.
    Unserved {
        blob: BlobId,
    },
    Passed {
        epoch: u64,
        trusted: u64,
    },
}

impl Short {
    fn reason(&self) -> &'static str {
        match self {
            Short::Unserved { .. } => "blob_released",
            Short::Passed { .. } => "trust_passed",
        }
    }
}

impl From<Short> for Error {
    fn from(short: Short) -> Error {
        match short {
            Short::Unserved { blob } => Error::Blob(blob),
            Short::Passed { epoch, trusted } => Error::Behind { epoch, trusted },
        }
    }
}

async fn unkept<E: Context>(
    context: &E,
    name: &str,
    head: &Head,
    error: &node::Error,
) -> Result<()> {
    tracing::warn!(
        target: "ducktape::sync",
        event = "join_kept_damaged",
        programs = head.targets.len(),
        %error,
        "what the join kept from before does not read; it syncs every program again from nothing"
    );
    for program in head.targets.keys() {
        Commitment::destroy_named(context, &commitment_name(name, program)).await?;
    }
    Ok(())
}

pub async fn fill<E: Context, X: Exchange>(
    context: E,
    pause: Duration,
    exchange: X,
    missing: Vec<BlobId>,
    install: &mut impl Install,
) -> Result<Vec<BlobId>> {
    let asking = Asking {
        context,
        exchange,
        pause,
    };
    installed(&asking, missing, install).await
}

type Placed<E> = (Head, BTreeMap<ProgramId, Commitment<E>>);

/// A head whose commitments the join holds, and what the node was told to trust as it read it.
struct Begun<E: Context> {
    head: Head,
    followed: Result<Followed>,
    commitments: BTreeMap<ProgramId, Commitment<E>>,
}

async fn begun<E: Context, X: Exchange>(
    asking: &Asking<E, X>,
    (head, commitments): Placed<E>,
    open: &mut Open<E>,
    own: Option<&dyn OwnBlocks>,
) -> Result<Option<Begun<E>>> {
    let followed = trusted_unless_own_blocks_vouch(asking, own).await?;
    if !overtaken(asking, &head, &followed).await? {
        return Ok(Some(Begun {
            head,
            followed,
            commitments,
        }));
    }
    for (program, commitment) in commitments {
        let files = commitment.into_files().await?;
        open.insert(program, files);
    }
    Ok(None)
}

async fn trusted_unless_own_blocks_vouch<E: Context, X: Exchange>(
    asking: &Asking<E, X>,
    own: Option<&dyn OwnBlocks>,
) -> Result<Result<Followed>> {
    match (asking.trusted().await, own) {
        (Err(error), None) => Err(error),
        (followed, _) => Ok(followed),
    }
}

async fn overtaken<E: Context, X: Exchange>(
    asking: &Asking<E, X>,
    head: &Head,
    followed: &Result<Followed>,
) -> Result<bool> {
    let Ok(followed) = followed else {
        return Ok(false);
    };
    if !has_passed(head, followed) {
        return Ok(false);
    }
    let source_moved = crate::head(asking).await?.tip != head.tip;
    if source_moved {
        tracing::info!(
            target: "ducktape::sync",
            event = "join_retargeted",
            reason = "trust_passed",
            height = head.tip.height,
            epoch = followed.trust.epoch,
            "the epoch the join trusts is past the head it read, and so is the source; it reads the head again before it adopts any state"
        );
    }
    Ok(source_moved)
}

async fn placed<E: Context, X: Exchange, P: Place>(
    context: &E,
    name: &str,
    asking: &Asking<E, X>,
    mut place: P,
) -> Result<Option<Placed<E>>> {
    let mut attempts: u64 = 0;
    let head = loop {
        let error = match place.place(name).await {
            Ok(Some(head)) => break head,
            Ok(None) => return Ok(None),
            Err(error) => error,
        };
        let Failure::Transient(reason) = error.failure() else {
            let unplaced = Unmatched {
                reason: "snapshot_unplaced",
                sentence: error.to_string(),
            };
            return refused(&mut place, unplaced).await;
        };
        asking.waited(reason, &mut attempts).await;
    };
    let anchor_names_the_tip = head.anchor.names(head.tip);
    if !anchor_names_the_tip {
        let unanchored = Unmatched {
            reason: "snapshot_unanchored",
            sentence: format!(
                "the snapshot's anchor does not name its tip at {}",
                head.tip.height
            ),
        };
        return refused(&mut place, unanchored).await;
    }
    let commitments = match state::taken_in(context, name, &head.targets).await {
        Ok(commitments) => commitments,
        Err(error) => return refused(&mut place, untaken(error)).await,
    };
    tracing::info!(
        target: "ducktape::sync",
        event = "join_snapshot_opened",
        height = head.tip.height,
        programs = commitments.len(),
        "the join wrote every program's operations from the source's snapshot into a log of its own, and each gives the target the snapshot's head names; it adopts them"
    );
    Ok(Some((head, commitments)))
}

struct Unmatched {
    reason: &'static str,
    sentence: String,
}

async fn refused<P: Place, T>(place: &mut P, unmatched: Unmatched) -> Result<Option<T>> {
    tracing::warn!(
        target: "ducktape::sync",
        event = "join_snapshot_refused",
        reason = unmatched.reason,
        sentence = %unmatched.sentence,
        "the join refuses its source's snapshot, removes what it placed and syncs the state by proof"
    );
    place
        .discard()
        .await
        .map_err(|error| Error::Exchange(Box::new(error)))?;
    Ok(None)
}

fn untaken(error: state::Error) -> Unmatched {
    let ends_elsewhere = match &error {
        state::Error::Copied { source, .. } => {
            matches!(**source, state::Error::RootMismatch { .. })
        }
        _ => false,
    };
    let reason = match ends_elsewhere {
        true => "snapshot_target",
        false => "snapshot_unopened",
    };
    Unmatched {
        reason,
        sentence: error.to_string(),
    }
}

/// Which head to adopt: the one that is held already, else the first past a height.
struct Sought {
    past: Option<u64>,
    ahead: Option<Ahead>,
}

async fn adopted_head<E: Context, X: Exchange>(
    context: &E,
    name: &str,
    asking: &Asking<E, X>,
    Sought { past, mut ahead }: Sought,
    open: &mut Open<E>,
    own: Option<&dyn OwnBlocks>,
) -> Result<Begun<E>> {
    let mut retargets: u64 = 0;
    let mut ended: u64 = 0;
    let mut unanswered: u64 = 0;
    loop {
        let (head, number, hold) = match ahead.take() {
            Some(ahead) => (ahead.head, ahead.hold, ahead.ending),
            None => held_head(asking, past).await?,
        };
        let anchor_names_the_tip = head.anchor.names(head.tip);
        if !anchor_names_the_tip {
            return Err(Error::Head);
        }
        let followed = trusted_unless_own_blocks_vouch(asking, own).await?;
        if overtaken(asking, &head, &followed).await? {
            continue;
        }
        let synced = synced_to(context, name, asking, &head.targets, number, hold, open).await;
        let error = match synced {
            Ok(commitments) => {
                return Ok(Begun {
                    head,
                    followed,
                    commitments,
                });
            }
            Err(error) => error,
        };
        if matches!(error, Error::Stopped) {
            retargets += 1;
            ended += 1;
            if ended.is_power_of_two() {
                tracing::info!(
                    target: "ducktape::sync",
                    event = "join_retargeted",
                    reason = "hold_ended",
                    height = head.tip.height,
                    retargets,
                    ended,
                    "the source's hold on the head this join synced to ended; it reads the head again under a new hold"
                );
            }
            asking.context.sleep(asking.pause).await;
            continue;
        }
        if let Error::Unanswered(reason) = error {
            asking.elsewhere(reason, &mut unanswered).await;
            continue;
        }
        if !pruned_past(&error) {
            return Err(error);
        }
        retargets += 1;
        tracing::info!(
            target: "ducktape::sync",
            event = "join_retargeted",
            reason = "source_pruned",
            height = head.tip.height,
            retargets,
            "the source pruned past the head this join synced to; it reads the head again"
        );
    }
}

async fn synced_to<E: Context, X: Exchange>(
    context: &E,
    name: &str,
    asking: &Asking<E, X>,
    targets: &BTreeMap<ProgramId, SyncTarget>,
    hold: Option<u64>,
    ending: Ending,
    open: &mut Open<E>,
) -> Result<BTreeMap<ProgramId, Commitment<E>>> {
    let (stop, stopping) = futures::channel::oneshot::channel::<()>();
    let stopped: Ending = Box::pin(async move {
        futures::future::select(ending, stopping).await;
    });
    let stopped = stopped.shared();
    let mut stop = Some(stop);
    let mut syncing: FuturesUnordered<_> = targets
        .iter()
        .map(|(program, target)| {
            let source = Remote {
                exchange: asking.exchange.clone(),
                program: program.clone(),
                stopped: stopped.clone(),
            };
            let mut files = open.remove(program);
            async move {
                let synced = Commitment::sync_over(
                    context
                        .child("sync")
                        .with_attribute("program", program.as_str()),
                    &commitment_name(name, program),
                    &mut files,
                    target.clone(),
                    source,
                )
                .await;
                (program, synced, files)
            }
        })
        .collect();
    let mut commitments = BTreeMap::new();
    let mut unsynced = None;
    while let Some((program, synced, files)) = syncing.next().await {
        let error = match synced {
            Ok(commitment) => {
                commitments.insert(program.clone(), commitment);
                tracing::debug!(
                    target: "ducktape::sync",
                    event = "join_synced",
                    program = program.as_str(),
                    synced = commitments.len(),
                    programs = targets.len(),
                    "the join synced a program's commitment"
                );
                release(asking, hold, program);
                continue;
            }
            Err(SyncFailure::Source(error)) => error,
            Err(SyncFailure::State(error)) => return Err(error.into()),
        };
        let goes_on = pruned_past(&error) || matches!(error, Error::Stopped | Error::Unanswered(_));
        if !goes_on {
            return Err(error);
        }
        open.extend(files.map(|files| (program.clone(), files)));
        unsynced.get_or_insert(error);
        stop = None;
    }
    drop(stop);
    let Some(error) = unsynced else {
        return Ok(commitments);
    };
    for (program, commitment) in commitments {
        let files = commitment.into_files().await?;
        open.insert(program, files);
    }
    Err(error)
}

fn release<E: Context, X: Exchange>(asking: &Asking<E, X>, hold: Option<u64>, program: &ProgramId) {
    let Some(hold) = hold else {
        return;
    };
    let release = Request::Release {
        hold,
        program: program.clone(),
    };
    let exchange = asking.exchange.clone();
    let program = program.clone();
    let sent = asking.context.child("release").spawn(move |_| async move {
        let answered = exchange.exchange(release).await;
        let taken = matches!(answered, Ok(Response::Released));
        if taken {
            return;
        }
        tracing::debug!(
            target: "ducktape::sync",
            event = "join_release_untaken",
            program = program.as_str(),
            hold,
            "the source did not take the release of a program the join synced; its hold keeps it until the join ends"
        );
    });
    drop(sent);
}

fn pruned_past(error: &Error) -> bool {
    matches!(error, Error::Refused(refusal) if refusal.reason == reason::STALE)
}

fn verified<E: Context>(
    context: &mut E,
    network: &[u8],
    node: &Node<E>,
    certificate: &Certificate,
) -> Result<()> {
    let epoch = certificate.round().epoch().get();
    let seated = node
        .epoch_validators(epoch)?
        .ok_or(Error::Unrecorded { epoch })?;
    let validators = validators_of(&seated).ok_or(Error::Certificate { epoch })?;
    let scheme = Scheme::verifier(network, validators);
    let verifies = certificate.verify(context, &scheme, &Sequential);
    if !verifies {
        return Err(Error::Certificate { epoch });
    }
    Ok(())
}

async fn head<E: Context, X: Exchange>(asking: &Asking<E, X>) -> Result<Head> {
    match asking.ask(Request::Head).await? {
        Response::Head(head) => Ok(head),
        Response::Refused(refusal) => Err(Error::Refused(refusal)),
        other => Err(Error::Answer(Box::new(other))),
    }
}

async fn held_head<E: Context, X: Exchange>(
    asking: &Asking<E, X>,
    past: Option<u64>,
) -> Result<(Head, Option<u64>, Ending)> {
    let held = asking.held(past).await?;
    match held.head {
        Response::Head(head) => Ok((head, held.hold, held.ending)),
        Response::Refused(refusal) => Err(Error::Refused(refusal)),
        other => Err(Error::Answer(Box::new(other))),
    }
}

/// Compiles each code beside the ones that still come, as many at once as there are cores.
struct Joining<'a, E> {
    context: &'a E,
    coming: Arc<ComingCode>,
    compiling: FuturesUnordered<Handle<host::Result<()>>>,
    fetched: &'a mut BTreeSet<BlobId>,
}

impl<E: Context> Joining<'_, E> {
    async fn compiled_but(&mut self, most: usize) -> Result<()> {
        while self.compiling.len() > most {
            if let Some(compiled) = self.compiling.next().await {
                compiled.map_err(host::Error::Unloaded)??;
            }
        }
        Ok(())
    }
}

impl<E: Context> Install for Joining<'_, E> {
    async fn install(&mut self, id: BlobId, framed: Vec<u8>) -> Result<()> {
        self.coming.write(&id, &framed)?;
        self.fetched.insert(id);
        self.compiled_but(self.coming.at_once() - 1).await?;
        let coming = self.coming.clone();
        let beside = self.context.child("compile").shared(true);
        let compiling = beside.spawn(move |_| async move { coming.compile(&id) });
        self.compiling.push(compiling);
        Ok(())
    }
}

fn unheld_code<E: Context>(node: &Node<E>) -> Result<Vec<BlobId>> {
    let host = node.host();
    let mut code = BTreeSet::new();
    for id in host.programs()?.into_values() {
        if !host.blobs().has(&id).map_err(host::Error::from)? {
            code.insert(id);
        }
    }
    Ok(code.into_iter().collect())
}

async fn installed<E: Context, X: Exchange>(
    asking: &Asking<E, X>,
    mut missing: Vec<BlobId>,
    install: &mut impl Install,
) -> Result<Vec<BlobId>> {
    tracing::info!(
        target: "ducktape::sync",
        event = "join_fetching_blobs",
        blobs = missing.len(),
        "the node asks its source for the blobs it lacks, in one stream"
    );
    let mut attempts: u64 = 0;
    let mut progress = Progress {
        blobs: missing.len(),
        installed: 0,
    };
    let mut unserved = Vec::new();
    while !missing.is_empty() {
        let streamed = streamed(&asking.exchange, install, &missing, &mut progress).await?;
        missing.drain(..streamed.answered);
        unserved.extend(streamed.unserved);
        if let Some(error) = streamed.cut {
            asking.again(error, &mut attempts).await?;
        }
    }
    Ok(unserved)
}

struct Progress {
    blobs: usize,
    installed: usize,
}

impl Progress {
    fn installed(&mut self) {
        let percent = |installed: usize| installed * 100 / self.blobs;
        let before = percent(self.installed);
        self.installed += 1;
        let crossed_a_percent = percent(self.installed) != before;
        if !crossed_a_percent {
            return;
        }
        tracing::debug!(
            target: "ducktape::sync",
            event = "join_blobs",
            installed = self.installed,
            blobs = self.blobs,
            "the node installed another hundredth of the blobs it asked its source for"
        );
    }
}

struct Streamed<F> {
    answered: usize,
    unserved: Vec<BlobId>,
    cut: Option<F>,
}

async fn streamed<X: Exchange>(
    exchange: &X,
    install: &mut impl Install,
    missing: &[BlobId],
    progress: &mut Progress,
) -> Result<Streamed<X::Error>> {
    let mut answers = std::pin::pin!(exchange.stream_blobs(missing.to_vec()));
    let mut streamed = Streamed {
        answered: 0,
        unserved: Vec::new(),
        cut: None,
    };
    while let Some(answer) = answers.next().await {
        let framed = match answer {
            Ok(framed) => framed,
            Err(error) => {
                streamed.cut = Some(error);
                return Ok(streamed);
            }
        };
        let Some(&id) = missing.get(streamed.answered) else {
            return Err(Error::Blobs {
                asked: missing.len(),
                answered: streamed.answered + 1,
            });
        };
        streamed.answered += 1;
        let Some(framed) = framed else {
            streamed.unserved.push(id);
            continue;
        };
        install.install(id, framed).await?;
        progress.installed();
    }
    let answered_every_blob = streamed.answered == missing.len();
    if !answered_every_blob {
        return Err(Error::Blobs {
            asked: missing.len(),
            answered: streamed.answered,
        });
    }
    Ok(streamed)
}

struct Asking<E, X> {
    context: E,
    exchange: X,
    pause: Duration,
}

impl<E: Context, X: Exchange> Asking<E, X> {
    async fn ask(&self, request: Request) -> Result<Response> {
        let mut attempts: u64 = 0;
        loop {
            let error = match self.exchange.exchange(request.clone()).await {
                Ok(response) => return Ok(response),
                Err(error) => error,
            };
            self.again(error, &mut attempts).await?;
        }
    }

    async fn held(&self, past: Option<u64>) -> Result<Held> {
        let mut attempts: u64 = 0;
        loop {
            let error = match self.exchange.hold(past).await {
                Ok(held) => return Ok(held),
                Err(error) => error,
            };
            self.again(error, &mut attempts).await?;
        }
    }

    async fn trusted(&self) -> Result<Followed> {
        let mut attempts: u64 = 0;
        loop {
            let error = match self.exchange.trusted().await {
                Ok(followed) => return Ok(followed),
                Err(error) => error,
            };
            self.again(error, &mut attempts).await?;
        }
    }

    async fn again(&self, error: X::Error, attempts: &mut u64) -> Result<()> {
        let Failure::Transient(reason) = error.failure() else {
            return Err(Error::Exchange(Box::new(error)));
        };
        self.elsewhere(reason, attempts).await;
        Ok(())
    }

    async fn elsewhere(&self, reason: &'static str, attempts: &mut u64) {
        self.exchange.turn().await;
        self.waited(reason, attempts).await;
    }

    async fn waited(&self, reason: &'static str, attempts: &mut u64) {
        *attempts += 1;
        let worth_a_line = *attempts == 1 || attempts.is_multiple_of(ATTEMPTS_PER_LINE);
        if worth_a_line {
            tracing::warn!(
                target: "ducktape::sync",
                event = "join_unanswered",
                reason,
                attempts = *attempts,
                "the source did not answer the join; it asks again, another where it knows one"
            );
        }
        self.context.sleep(self.pause).await;
    }
}
