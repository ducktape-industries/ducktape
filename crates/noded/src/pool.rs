// The node's pool task: on a thread of its own it owns the mempool, answers each submit over a
// oneshot against the newest view and what it already holds, rechecks what it holds after each
// block, and builds the blocks consensus proposes. It predicts one frame at a time and looks at
// what else is asked between two, so a frame waits for the predictions before its own and nothing
// else does. Nothing it does waits on the writer.

use std::collections::HashMap;
use std::future::ready;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use abi::Refusal;
use bytes::Bytes;
use commonware_cryptography::ed25519::PublicKey;
use commonware_p2p::{Delivery, Fate};
use consensus::Arrived;
use host::{SubmissionId, Tip};
use node::pool::{Order, Weights};
use node::{Block, Checked, Mempool, Preconfirm, Source, Taken, Verified};
use tokio::sync::{mpsc, oneshot, watch};

use crate::changes::{Changes, Shown};
use crate::mesh::Outbound;
use crate::relay::Relay;
use crate::turns::Party;
use crate::view::{Current, Speculative, View};
use crate::wire::{REQUEST_HEAD_BYTES, SESSION_MESSAGE_BYTES};
use crate::{Context, Error, Result};

const TARGET: &str = "ducktape::pool";

/// A frame weighs in the pool what the ask that brings it does in its sender's turns.
pub(crate) const WEIGHTS: Weights = Weights {
    each: REQUEST_HEAD_BYTES,
    largest: SESSION_MESSAGE_BYTES,
};

type Answer = Result<std::result::Result<Taken, Refusal>>;

pub(crate) struct Submit {
    checked: Checked,
    from: Party,
    source: Source,
    preconfirm: Preconfirm,
    /// Whether the member that handed it over hears who read it, and so names it once a quorum
    /// holds it.
    is_to_be_named: bool,
    reply: oneshot::Sender<Answer>,
}

pub(crate) struct Receipt {
    pub(crate) says: blob::service::Says,
    pub(crate) posted: Option<Vec<u8>>,
    pub(crate) fresh: Vec<u8>,
    pub(crate) reseated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reposted {
    Pending,
    Retaken,
    Refused,
    Unheld,
}

impl Reposted {
    fn of(taken: &Answer) -> Reposted {
        match taken {
            Ok(Ok(Taken::Held(_) | Taken::Unanchored)) => Reposted::Pending,
            Ok(Ok(Taken::New(_))) => Reposted::Retaken,
            Ok(Err(refusal)) if refusal.reason == abi::reason::DUPLICATE => Reposted::Refused,
            Ok(Err(_)) | Err(_) => Reposted::Unheld,
        }
    }

    fn wants_fresh(self, reseated: bool) -> bool {
        match self {
            Reposted::Pending | Reposted::Retaken => false,
            Reposted::Refused => reseated,
            Reposted::Unheld => true,
        }
    }
}

pub(crate) struct Build {
    parent: Tip,
    unapplied: Vec<Arc<Block>>,
    time: u64,
    reply: oneshot::Sender<Block>,
}

pub(crate) enum Event<E: Context> {
    Build(Build),
    Receipt(Receipt),
    Viewed(Arc<View<E>>),
    Withdrawn,
    Predict,
    Submit(Submit),
    Seated(Vec<PublicKey>),
    Relayed(Fate<PublicKey>),
    HeardOfNames(Fate<PublicKey>),
    Named(Bytes, Delivery),
    Close(oneshot::Sender<()>),
    Unasked,
}

enum Flow {
    Pooling,
    Closing(oneshot::Sender<()>),
    Closed,
}

pub(crate) struct Pooling<E: Context> {
    inbox: mpsc::UnboundedSender<Event<E>>,
    closes: mpsc::UnboundedSender<oneshot::Sender<()>>,
    builds: mpsc::UnboundedSender<Build>,
    receipts: mpsc::UnboundedSender<Receipt>,
    applied: Arc<AtomicU64>,
}

impl<E: Context> Clone for Pooling<E> {
    fn clone(&self) -> Pooling<E> {
        Pooling {
            inbox: self.inbox.clone(),
            closes: self.closes.clone(),
            builds: self.builds.clone(),
            receipts: self.receipts.clone(),
            applied: self.applied.clone(),
        }
    }
}

impl<E: Context> Pooling<E> {
    pub(crate) async fn submit(
        &self,
        checked: Checked,
        from: Party,
        source: Source,
        preconfirm: Preconfirm,
    ) -> Answer {
        let (reply, answer) = oneshot::channel();
        let submit = Submit {
            checked,
            from,
            source,
            preconfirm,
            is_to_be_named: false,
            reply,
        };
        self.ask(submit, answer).await
    }

    /// Submits a frame `member` handed over.
    pub(crate) async fn handed_over(
        &self,
        checked: Checked,
        from: Party,
        member: PublicKey,
        hears_who_read_it: bool,
    ) -> Answer {
        let (reply, answer) = oneshot::channel();
        let submit = Submit {
            checked,
            from,
            source: Source::Peer(member),
            preconfirm: Preconfirm::Off,
            is_to_be_named: hears_who_read_it,
            reply,
        };
        self.ask(submit, answer).await
    }

    async fn ask(&self, submit: Submit, answer: oneshot::Receiver<Answer>) -> Answer {
        self.inbox
            .send(Event::Submit(submit))
            .map_err(|_| Error::Stopped)?;
        answer.await.map_err(|_| Error::Stopped)?
    }

    pub(crate) fn seated(&self, validators: Vec<PublicKey>) {
        let _ = self.inbox.send(Event::Seated(validators));
    }

    pub(crate) fn relayed(&self, fate: Fate<PublicKey>) {
        let _ = self.inbox.send(Event::Relayed(fate));
    }

    pub(crate) fn heard_of_names(&self, fate: Fate<PublicKey>) {
        let _ = self.inbox.send(Event::HeardOfNames(fate));
    }

    pub(crate) fn named(&self, names: Bytes, delivery: Delivery) {
        let _ = self.inbox.send(Event::Named(names, delivery));
    }

    pub(crate) fn receipt(&self, receipt: Receipt) {
        let _ = self.receipts.send(receipt);
    }

    pub(crate) fn applied(&self) -> u64 {
        self.applied.load(Ordering::Acquire)
    }

    pub(crate) async fn build(
        &self,
        parent: Tip,
        unapplied: Vec<Arc<Block>>,
        time: u64,
    ) -> Option<Block> {
        let (reply, built) = oneshot::channel();
        let build = Build {
            parent,
            unapplied,
            time,
            reply,
        };
        self.builds.send(build).ok()?;
        built.await.ok()
    }

    pub(crate) async fn close(&self) {
        let (reply, closed) = oneshot::channel();
        if self.closes.send(reply).is_ok() {
            let _ = closed.await;
        }
    }
}

struct Pool<E: Context> {
    based: Based<E>,
    relay: Relay<Outbound<E>>,
    network: Vec<u8>,
    kept: Kept,
}

struct Based<E: Context> {
    mempool: Mempool<E, Party>,
    base: Arc<View<E>>,
    published: Arc<Current<E>>,
    applied: Arc<AtomicU64>,
    steps: u64,
    changes: Changes<E>,
    /// Whether the layer over `base` was shown.
    shown: bool,
    asking: Asking,
    /// What submitters hear once the layer that holds their frames is shown: their next read is
    /// answered from it.
    predicted: Vec<(oneshot::Sender<Answer>, Answer)>,
}

/// Who waits to hear the prediction of each frame, and what they hear it with.
type Asking = HashMap<SubmissionId, Vec<(Taken, oneshot::Sender<Answer>)>>;

/// What goes first of two that both wait: they take turns, so neither a crowd of asks nor what the
/// pool still predicts keeps the other waiting for more than one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum First {
    Prediction,
    #[default]
    Ask,
}

struct Wakes<E: Context> {
    closes: mpsc::UnboundedReceiver<oneshot::Sender<()>>,
    builds: mpsc::UnboundedReceiver<Build>,
    receipts: mpsc::UnboundedReceiver<Receipt>,
    tips: watch::Receiver<u64>,
    inbox: mpsc::UnboundedReceiver<Event<E>>,
}

pub(crate) const THREAD: &str = "pool";

pub(crate) struct Publishing<E: Context> {
    pub(crate) published: Arc<Current<E>>,
    pub(crate) changes: Changes<E>,
}

/// Where the node's own receipts are kept: among the frames that arrived, as any other, and with the
/// blobs they speak of.
pub(crate) struct Kept {
    pub(crate) arrived: Arrived,
    pub(crate) posts: blob::service::Posts,
}

pub(crate) fn start<E: Context>(
    context: E,
    verified: Verified,
    base: Arc<View<E>>,
    publishing: Publishing<E>,
    relay: Relay<Outbound<E>>,
    kept: Kept,
    tips: watch::Receiver<u64>,
) -> Result<Pooling<E>> {
    let Publishing { published, changes } = publishing;
    let network = verified.network().to_vec();
    let mempool = Mempool::new(context, verified, WEIGHTS, base.snapshot())?;
    let applied = Arc::new(AtomicU64::new(mempool.applied().height));
    published
        .speculative
        .store(Some(Arc::new(speculative(&base, &mempool, 0))));
    let (inbox, asked) = mpsc::unbounded_channel();
    let (closes, closing) = mpsc::unbounded_channel();
    let (builds, building) = mpsc::unbounded_channel();
    let (receipts, receipting) = mpsc::unbounded_channel();
    let pooling = Pooling {
        inbox,
        closes,
        builds,
        receipts,
        applied: applied.clone(),
    };
    let based = Based {
        mempool,
        base,
        published,
        applied,
        steps: 0,
        changes,
        shown: true,
        asking: Asking::new(),
        predicted: Vec::new(),
    };
    let pool = Pool {
        based,
        relay,
        network,
        kept,
    };
    let wakes = Wakes {
        closes: closing,
        builds: building,
        receipts: receipting,
        tips,
        inbox: asked,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    std::thread::Builder::new()
        .name(THREAD.into())
        .spawn(move || runtime.block_on(pooled(pool, wakes)))?;
    Ok(pooling)
}

async fn pooled<E: Context>(mut pool: Pool<E>, mut wakes: Wakes<E>) {
    let mut first = First::default();
    loop {
        let predicting = pool.based.mempool.predicting().then_some(first);
        let event = next(&pool.based.published, predicting, &mut wakes).await;
        first = match event {
            Event::Predict => First::Ask,
            Event::Submit(_) | Event::Receipt(_) => First::Prediction,
            _ => first,
        };
        let flow = match event {
            Event::Build(build) => built(&mut pool, build),
            Event::Receipt(receipt) => receipted(&mut pool, receipt),
            Event::Viewed(view) => viewed(&mut pool, view),
            Event::Withdrawn => withdrawn(),
            Event::Predict => predicted(&mut pool).await,
            Event::Submit(submit) => submitted(&mut pool, submit),
            Event::Seated(validators) => seated(&mut pool, &validators),
            Event::Relayed(fate) => relayed(&mut pool, fate, Relay::hear),
            Event::HeardOfNames(fate) => relayed(&mut pool, fate, Relay::hear_of_names),
            Event::Named(names, delivery) => named(&mut pool, &names, delivery),
            Event::Close(closer) => Flow::Closing(closer),
            Event::Unasked => Flow::Closed,
        };
        match flow {
            Flow::Pooling => {}
            Flow::Closing(closer) => return close(pool, closer),
            Flow::Closed => return,
        }
    }
}

/// What to do next. `predicting` says what goes first while a frame waits to be predicted.
async fn next<E: Context>(
    published: &Current<E>,
    predicting: Option<First>,
    wakes: &mut Wakes<E>,
) -> Event<E> {
    tokio::select! {
        biased;
        closer = wakes.closes.recv() => closer.map_or(Event::Unasked, Event::Close),
        build = wakes.builds.recv() => build.map_or(Event::Unasked, Event::Build),
        changed = wakes.tips.changed() => match (changed, published.views.load_full()) {
            (Ok(()), Some(view)) => Event::Viewed(view),
            (Ok(()), None) => Event::Withdrawn,
            (Err(_), _) => Event::Unasked,
        },
        () = ready(()), if predicting == Some(First::Prediction) => Event::Predict,
        receipt = wakes.receipts.recv() => receipt.map_or(Event::Unasked, Event::Receipt),
        asked = wakes.inbox.recv() => asked.unwrap_or(Event::Unasked),
        () = ready(()), if predicting == Some(First::Ask) => Event::Predict,
    }
}

fn built<E: Context>(pool: &mut Pool<E>, build: Build) -> Flow {
    let Build {
        parent,
        unapplied,
        time,
        reply,
    } = build;
    let unapplied = unapplied.iter().map(AsRef::as_ref);
    let others_hold = pool.relay.others_hold();
    let mempool = &mut pool.based.mempool;
    let block = mempool.build(parent, unapplied, time, others_hold);
    let _ = reply.send(block);
    Flow::Pooling
}

fn viewed<E: Context>(pool: &mut Pool<E>, view: Arc<View<E>>) -> Flow {
    rebase_onto(&mut pool.based, view);
    relay(pool);
    Flow::Pooling
}

fn relay<E: Context>(pool: &mut Pool<E>) {
    let mempool = &pool.based.mempool;
    pool.relay.send(mempool.pool(), mempool.applied().height);
}

fn rebase_onto<E: Context>(based: &mut Based<E>, view: Arc<View<E>>) {
    let same_height = view.tip().height == based.base.tip().height;
    if same_height {
        return;
    }
    show_what_is_late(based);
    let gone = match based.mempool.rebase(view.snapshot()) {
        Ok(gone) => gone,
        Err(error) => {
            tracing::warn!(
                target: TARGET,
                event = "pool_unrebased",
                height = view.tip().height,
                %error,
                reason = "rebase_failed",
                "the pool could not recheck what it holds against a new block"
            );
            return;
        }
    };
    tracing::debug!(
        target: TARGET,
        height = view.tip().height,
        dropped = gone.len(),
        held = based.mempool.len(),
        "the pool rechecked what it holds against a new block"
    );
    based.base = view;
    based.shown = false;
    based
        .applied
        .store(based.mempool.applied().height, Ordering::Release);
    for (id, refusal) in gone {
        for (_, reply) in based.asking.remove(&id).into_iter().flatten() {
            let _ = reply.send(Ok(Err(refusal.clone())));
        }
    }
    if based.mempool.caught_up() {
        show(based);
    }
}

/// Shows how far the layer came before another block begins it anew. What the parties take turns over
/// may never all be predicted between two blocks, and whoever reads the layer waits for none of it.
fn show_what_is_late<E: Context>(based: &mut Based<E>) {
    let in_turns = based.mempool.order() == Order::Turns;
    let somebody_waits = !based.predicted.is_empty();
    if somebody_waits || in_turns && !based.shown {
        show(based);
    }
}

fn withdrawn() -> Flow {
    Flow::Pooling
}

async fn predicted<E: Context>(pool: &mut Pool<E>) -> Flow {
    predict_one(&mut pool.based).await;
    relay(pool);
    Flow::Pooling
}

/// Predicts the next frame, and shows the layer once it holds what it did over the block before, then
/// each time somebody waits to hear of their frame, and when nothing is left to predict.
async fn predict_one<E: Context>(based: &mut Based<E>) {
    let Some((id, predicted)) = based.mempool.predict_next().await else {
        return;
    };
    if let Err(error) = &predicted {
        tracing::warn!(
            target: TARGET,
            event = "pool_unpredicted",
            %error,
            reason = "predict_failed",
            "the pool could not predict a held frame"
        );
    }
    let mut failed = None;
    let predicted = predicted.map_err(|error| failed = Some(error)).ok();
    for (taken, reply) in based.asking.remove(&id).into_iter().flatten() {
        let answer = match &predicted {
            Some(Ok(receipt)) => Ok(Ok(taken.predicted(receipt.clone()))),
            Some(Err(refusal)) => Ok(Err(refusal.clone())),
            None => Err(failed.take().unwrap_or(node::Error::Unpredicted).into()),
        };
        based.predicted.push((reply, answer));
    }
    let somebody_waits = !based.shown || !based.predicted.is_empty();
    let is_whole = !based.mempool.predicting();
    if is_whole || somebody_waits && based.mempool.caught_up() {
        show(based);
    }
}

fn submitted<E: Context>(pool: &mut Pool<E>, submit: Submit) -> Flow {
    let id = submit.checked.id();
    let names_it = match &submit.source {
        Source::Peer(member) if submit.is_to_be_named => Some(member.clone()),
        _ => None,
    };
    let holds = |pool: &Pool<E>| pool.based.mempool.pool().get(&id).is_some();
    let held_before = holds(pool);
    take(&mut pool.based, submit);
    if let Some(member) = names_it
        && !held_before
        && holds(pool)
    {
        pool.relay.took(id, member);
    }
    relay(pool);
    Flow::Pooling
}

/// Answers a submit, one to be preconfirmed or from outside once its frame is predicted.
fn take<E: Context>(based: &mut Based<E>, submit: Submit) {
    let Submit {
        checked,
        from,
        source,
        preconfirm,
        reply,
        ..
    } = submit;
    let id = checked.id();
    let hears_its_prediction = preconfirm == Preconfirm::On || source == Source::Outside;
    let taken = hold(based, checked, from, source, preconfirm);
    let waits = hears_its_prediction && based.mempool.unpredicted(&id);
    match taken {
        Ok(Ok(taken)) if waits => based.asking.entry(id).or_default().push((taken, reply)),
        taken => {
            let _ = reply.send(taken);
        }
    }
}

fn hold<E: Context>(
    based: &mut Based<E>,
    checked: Checked,
    from: Party,
    source: Source,
    preconfirm: Preconfirm,
) -> Answer {
    if let Some(newest) = based.published.views.load_full() {
        rebase_onto(based, newest);
    }
    match based.mempool.take(checked, from, source, preconfirm) {
        Err(node::Error::Full) => Err(Error::Full),
        taken => Ok(taken?),
    }
}

fn own<E: Context>(pool: &mut Pool<E>, frame: Vec<u8>) -> Answer {
    let frame = pool.kept.arrived.keep(frame.into());
    let checked = match node::admissible(frame, &pool.network) {
        Ok(checked) => checked,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let itself = Party::Node(pool.relay.me().as_ref().to_vec());
    let (source, preconfirm) = (Source::Client, Preconfirm::Off);
    let taken = hold(&mut pool.based, checked, itself, source, preconfirm);
    relay(pool);
    if let Err(error) = &taken {
        tracing::warn!(
            target: TARGET,
            event = "receipt_untaken",
            %error,
            reason = "take_failed",
            "the pool could not take the node's own receipt"
        );
    }
    taken
}

fn receipted<E: Context>(pool: &mut Pool<E>, receipt: Receipt) -> Flow {
    let Receipt {
        says,
        posted,
        fresh,
        reseated,
    } = receipt;
    let reposted = match posted {
        Some(frame) => Reposted::of(&own(pool, frame)),
        None => Reposted::Unheld,
    };
    if !reposted.wants_fresh(reseated) {
        return Flow::Pooling;
    }
    match own(pool, fresh.clone()) {
        Ok(Ok(Taken::New(_))) => {
            pool.kept.posts.posted(&says, fresh);
        }
        Ok(Ok(Taken::Held(_) | Taken::Unanchored)) | Err(_) => {}
        Ok(Err(refusal)) => tracing::debug!(
            target: "ducktape::blob",
            ?says,
            reason = refusal.reason,
            "the node did not take its own word to the blobs program"
        ),
    }
    Flow::Pooling
}

fn seated<E: Context>(pool: &mut Pool<E>, validators: &[PublicKey]) -> Flow {
    pool.relay.seat(validators);
    relay(pool);
    Flow::Pooling
}

/// What becomes of the messages to one member changes what that one may be handed, and nobody else.
fn relayed<E: Context>(
    pool: &mut Pool<E>,
    fate: Fate<PublicKey>,
    hear: impl FnOnce(&mut Relay<Outbound<E>>, Fate<PublicKey>),
) -> Flow {
    let member = fate.peer().clone();
    hear(&mut pool.relay, fate);
    pool.relay.send_to(&member, pool.based.mempool.pool());
    Flow::Pooling
}

/// The member that sent the names has room for more once they are looked for, as `delivery` goes.
fn named<E: Context>(pool: &mut Pool<E>, names: &[u8], delivery: Delivery) -> Flow {
    pool.relay.named(names);
    drop(delivery);
    Flow::Pooling
}

fn close<E: Context>(pool: Pool<E>, closer: oneshot::Sender<()>) {
    pool.based.published.speculative.store(None);
    drop(pool);
    let _ = closer.send(());
}

fn publish<E: Context>(based: &mut Based<E>) -> Arc<Speculative<E>> {
    based.steps += 1;
    let published = Arc::new(speculative(&based.base, &based.mempool, based.steps));
    based.published.speculative.store(Some(published.clone()));
    published
}

/// Publishes the layer as far as it is predicted, tells who follows it, and answers whose frames it
/// holds.
fn show<E: Context>(based: &mut Based<E>) {
    tell(based);
    for (reply, answer) in based.predicted.drain(..) {
        let _ = reply.send(answer);
    }
}

/// Tells who follows the layer what it gained: the whole of it the first time over a block, and what
/// the frames after that flushed.
fn tell<E: Context>(based: &mut Based<E>) {
    let view = publish(based);
    let writes = based.mempool.take_flushed();
    let base = based.base.tip().height;
    let shown = match std::mem::replace(&mut based.shown, true) {
        false => Shown::Rebased {
            base,
            flushed: view.flushed(),
            view,
        },
        true if writes.is_empty() => return,
        true => Shown::Frame { base, writes, view },
    };
    based.changes.shown(shown);
}

fn speculative<E: Context>(
    base: &Arc<View<E>>,
    mempool: &Mempool<E, Party>,
    step: u64,
) -> Speculative<E> {
    Speculative::over(base.clone(), mempool.speculative().clone(), step)
}

#[cfg(test)]
mod tests {
    use abi::Refusal;
    use tokio::sync::{mpsc, oneshot, watch};

    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    use abi::{HostOp, HostReply, Outcome};
    use commonware_runtime::Supervisor as _;
    use fixture_probe::{Reply, Step};
    use host::{Layer, Tip};
    use node::{Frame, Mempool, Preconfirm, Signing as _, Source, Taken, Verified};

    use super::{
        Answer, Asking, Based, Event, First, Party, Receipt, Reposted, Submit, Wakes, Weights,
        next, predict_one, rebase_onto, take,
    };
    use crate::changes::Changes;
    use crate::view::tests::{NETWORK, founded};
    use crate::view::{Current, View};

    type Context = node::Steady<commonware_runtime::tokio::Context>;

    fn over(
        base: Arc<View<Context>>,
        mempool: node::Mempool<Context, Party>,
        published: &Arc<Current<Context>>,
    ) -> Based<Context> {
        Based {
            mempool,
            base,
            published: published.clone(),
            applied: Arc::new(AtomicU64::new(0)),
            steps: 0,
            changes: Changes::unheard(),
            shown: true,
            asking: Asking::new(),
            predicted: Vec::new(),
        }
    }

    fn asked(
        based: &mut Based<Context>,
        frame: &Frame,
        preconfirm: Preconfirm,
    ) -> oneshot::Receiver<Answer> {
        asked_by(based, Party::Strangers, frame, preconfirm)
    }

    fn asked_by(
        based: &mut Based<Context>,
        from: Party,
        frame: &Frame,
        preconfirm: Preconfirm,
    ) -> oneshot::Receiver<Answer> {
        given_by(based, (from, Source::Client), frame, preconfirm)
    }

    fn given_by(
        based: &mut Based<Context>,
        (from, source): (Party, Source),
        frame: &Frame,
        preconfirm: Preconfirm,
    ) -> oneshot::Receiver<Answer> {
        let (reply, answer) = oneshot::channel();
        let submit = Submit {
            checked: node::admissible(frame.encode(), NETWORK).unwrap(),
            from,
            source,
            preconfirm,
            is_to_be_named: false,
            reply,
        };
        take(based, submit);
        answer
    }

    async fn taken(based: &mut Based<Context>, frame: &Frame, preconfirm: Preconfirm) -> Answer {
        let mut answer = asked(based, frame, preconfirm);
        while answer.is_empty() {
            predict_one(based).await;
        }
        answer.try_recv().expect("the pool answers every submit")
    }

    #[test]
    fn a_receipt_is_signed_again_only_when_its_posted_one_is_gone() {
        let refused = |reason| -> Answer { Ok(Err(Refusal::new(reason, "refused"))) };
        assert_eq!(
            Reposted::of(&refused(abi::reason::DUPLICATE)),
            Reposted::Refused
        );
        assert_eq!(
            Reposted::of(&refused(abi::reason::INVALID_INPUT)),
            Reposted::Unheld
        );
        assert_eq!(Reposted::of(&Err(crate::Error::Stopped)), Reposted::Unheld);
        assert!(!Reposted::Pending.wants_fresh(true));
        assert!(!Reposted::Retaken.wants_fresh(true));
        assert!(!Reposted::Refused.wants_fresh(false));
        assert!(Reposted::Refused.wants_fresh(true));
        assert!(Reposted::Unheld.wants_fresh(false));
    }

    #[tokio::test]
    async fn the_writers_receipts_follow_their_block_and_go_before_every_client_submit() {
        let (inbox, asked) = mpsc::unbounded_channel();
        let (_builds, building) = mpsc::unbounded_channel();
        let (receipts, receipting) = mpsc::unbounded_channel();
        let (tips, tipped) = watch::channel(0);
        let (_closes, closing) = mpsc::unbounded_channel();
        let mut wakes = Wakes::<Context> {
            closes: closing,
            builds: building,
            receipts: receipting,
            tips: tipped,
            inbox: asked,
        };
        let published = Current::<Context>::new();
        inbox.send(Event::Seated(Vec::new())).unwrap();
        tips.send_replace(1);
        receipts
            .send(Receipt {
                says: blob::service::Says::Receipt(0),
                posted: None,
                fresh: Vec::new(),
                reseated: false,
            })
            .unwrap();
        let event = next(&published, None, &mut wakes).await;
        assert!(matches!(event, Event::Withdrawn));
        let event = next(&published, None, &mut wakes).await;
        assert!(matches!(event, Event::Receipt(_)));
        let event = next(&published, None, &mut wakes).await;
        assert!(matches!(event, Event::Seated(_)));
    }

    #[tokio::test]
    async fn a_close_goes_before_every_tip_prediction_receipt_and_ask_queued_ahead_of_it() {
        let (inbox, asked) = mpsc::unbounded_channel();
        let (_builds, building) = mpsc::unbounded_channel();
        let (receipts, receipting) = mpsc::unbounded_channel();
        let (closes, closing) = mpsc::unbounded_channel();
        let (tips, tipped) = watch::channel(0);
        let mut wakes = Wakes::<Context> {
            closes: closing,
            builds: building,
            receipts: receipting,
            tips: tipped,
            inbox: asked,
        };
        let published = Current::<Context>::new();
        inbox.send(Event::Seated(Vec::new())).unwrap();
        tips.send_replace(1);
        receipts
            .send(Receipt {
                says: blob::service::Says::Receipt(0),
                posted: None,
                fresh: Vec::new(),
                reseated: false,
            })
            .unwrap();
        let (closer, _closed) = oneshot::channel();
        closes.send(closer).unwrap();
        let event = next(&published, Some(First::Prediction), &mut wakes).await;
        assert!(matches!(event, Event::Close(_)));
    }

    #[tokio::test]
    async fn an_ask_and_a_prediction_take_turns_while_both_wait() {
        let (inbox, asked) = mpsc::unbounded_channel();
        let (_builds, building) = mpsc::unbounded_channel();
        let (_receipts, receipting) = mpsc::unbounded_channel();
        let (_tips, tipped) = watch::channel(0);
        let (_closes, closing) = mpsc::unbounded_channel();
        let mut wakes = Wakes::<Context> {
            closes: closing,
            builds: building,
            receipts: receipting,
            tips: tipped,
            inbox: asked,
        };
        let published = Current::<Context>::new();
        inbox.send(Event::Seated(Vec::new())).unwrap();
        let event = next(&published, Some(First::Prediction), &mut wakes).await;
        assert!(matches!(event, Event::Predict));
        let event = next(&published, Some(First::Ask), &mut wakes).await;
        assert!(matches!(event, Event::Seated(_)));
        let event = next(&published, Some(First::Ask), &mut wakes).await;
        assert!(matches!(event, Event::Predict), "nobody asks");
    }

    #[test]
    fn a_frame_anchored_at_the_published_tip_is_taken_before_the_writer_sends_that_tip() {
        founded(|founded| async move {
            let published = Arc::new(Current::new());
            published.views.store(Some(founded.next.clone()));
            let mut based = over(founded.first.clone(), founded.mempool, &published);
            let anchor = founded.next.tip();
            let frame = Frame::sign(&founded.key, NETWORK, anchor, None, "valset", Vec::new());
            let taken = taken(&mut based, &frame, Preconfirm::Off).await;
            match taken {
                Ok(Ok(Taken::New(_))) => {}
                Ok(Ok(Taken::Held(_) | Taken::Unanchored)) => {
                    panic!("a frame never sent before was held already")
                }
                Ok(Err(refusal)) => panic!("refused: {}: {}", refusal.reason, refusal.sentence),
                Err(error) => panic!("the pool failed: {error}"),
            }
            assert_eq!(based.base.tip(), anchor);
        });
    }

    #[test]
    fn a_frame_taken_in_the_gap_is_predicted_after_the_frames_the_pool_already_holds() {
        founded(|founded| async move {
            let published = Arc::new(Current::new());
            published.views.store(Some(founded.first.clone()));
            let mut based = over(founded.first.clone(), founded.mempool, &published);
            let script = |op: HostOp| abi::encode(&vec![Step::Op(op)]);
            let set = HostOp::Set {
                key: b"k".to_vec(),
                value: b"v".to_vec(),
            };
            let held = Frame::sign(
                &founded.key,
                NETWORK,
                founded.first.tip(),
                None,
                "probe",
                script(set),
            );
            let first = taken(&mut based, &held, Preconfirm::On).await;
            assert!(matches!(first, Ok(Ok(Taken::New(Some(_))))));
            published.views.store(Some(founded.next.clone()));
            let get = HostOp::Get(b"k".to_vec());
            let reading = Frame::sign(
                &founded.key,
                NETWORK,
                founded.next.tip(),
                None,
                "probe",
                script(get),
            );
            let receipt = match taken(&mut based, &reading, Preconfirm::On).await {
                Ok(Ok(Taken::New(Some(receipt)))) => receipt,
                Ok(Ok(Taken::New(None))) => panic!("a preconfirmed frame came back unpredicted"),
                Ok(Ok(Taken::Held(_) | Taken::Unanchored)) => {
                    panic!("a frame never sent before was held already")
                }
                Ok(Err(refusal)) => panic!("refused: {}: {}", refusal.reason, refusal.sentence),
                Err(error) => panic!("the pool failed: {error}"),
            };
            let read_the_held_write =
                abi::encode(&vec![Reply::Host(HostReply::Value(Some(b"v".to_vec())))]);
            assert_eq!(
                receipt.outcome,
                Outcome::Applied {
                    output: read_the_held_write
                }
            );
        });
    }

    fn preconfirmed(published: &Current<Context>, key: &[u8]) -> Option<Vec<u8>> {
        let layer = published
            .speculative
            .load_full()
            .expect("the pool publishes a preconfirmed layer");
        let source = layer.source();
        let place = source.place_of("probe").expect("probe is founded");
        source.view(Layer::Preconfirmed).get(&place, key).unwrap()
    }

    fn preconfirmed_over(published: &Current<Context>) -> Option<Tip> {
        let layer = published.speculative.load_full()?;
        Some(layer.source().tip().unwrap())
    }

    #[test]
    fn a_preconfirmed_read_between_a_block_and_the_replay_of_the_held_frames_sees_their_writes() {
        founded(|founded| async move {
            let published = Arc::new(Current::new());
            published.views.store(Some(founded.first.clone()));
            let mut based = over(founded.first.clone(), founded.mempool, &published);
            let set = HostOp::Set {
                key: b"k".to_vec(),
                value: b"v".to_vec(),
            };
            let held = Frame::sign(
                &founded.key,
                NETWORK,
                founded.first.tip(),
                None,
                "probe",
                abi::encode(&vec![Step::Op(set)]),
            );
            let taken = taken(&mut based, &held, Preconfirm::On).await;
            assert!(
                matches!(taken, Ok(Ok(Taken::New(Some(_))))),
                "taken: {taken:?}"
            );
            assert_eq!(preconfirmed(&published, b"k"), Some(b"v".to_vec()));
            published.views.store(Some(founded.next.clone()));
            rebase_onto(&mut based, founded.next.clone());
            assert!(
                based.mempool.predicting(),
                "the held frame waits to be predicted again over the new block"
            );
            assert_eq!(
                preconfirmed(&published, b"k"),
                Some(b"v".to_vec()),
                "a preconfirmed read after a block, before the pool replays what it holds over it"
            );
            while based.mempool.predicting() {
                predict_one(&mut based).await;
            }
            assert_eq!(preconfirmed_over(&published), Some(founded.next.tip()));
            assert_eq!(preconfirmed(&published, b"k"), Some(b"v".to_vec()));
        });
    }

    #[test]
    fn a_new_block_with_nothing_held_publishes_its_preconfirmed_layer_at_once() {
        founded(|founded| async move {
            let published = Arc::new(Current::new());
            published.views.store(Some(founded.next.clone()));
            let mut based = over(founded.first.clone(), founded.mempool, &published);
            rebase_onto(&mut based, founded.next.clone());
            assert!(
                !based.mempool.predicting(),
                "the pool holds nothing to replay"
            );
            assert_eq!(preconfirmed_over(&published), Some(founded.next.tip()));
            assert_eq!(preconfirmed(&published, b"k"), None);
        });
    }

    fn writing(founded: &crate::view::tests::Founded, key: &[u8]) -> Frame {
        let set = HostOp::Set {
            key: key.to_vec(),
            value: b"v".to_vec(),
        };
        let script = abi::encode(&vec![Step::Op(set)]);
        let anchor = founded.first.tip();
        Frame::sign(&founded.key, NETWORK, anchor, None, "probe", script)
    }

    #[test]
    fn a_frame_not_to_be_preconfirmed_is_answered_while_others_wait_for_their_prediction() {
        founded(|founded| async move {
            let (first, second) = (writing(&founded, b"a"), writing(&founded, b"b"));
            let published = Arc::new(Current::new());
            published.views.store(Some(founded.first.clone()));
            let mut based = over(founded.first.clone(), founded.mempool, &published);
            let mut waiting = asked(&mut based, &first, Preconfirm::On);
            assert!(waiting.is_empty(), "its prediction has not come up");
            let mut pooled = asked(&mut based, &second, Preconfirm::Off);
            assert!(matches!(pooled.try_recv(), Ok(Ok(Ok(Taken::New(None))))));
            predict_one(&mut based).await;
            assert_eq!(
                preconfirmed(&published, b"a"),
                Some(b"v".to_vec()),
                "whoever hears it landed reads it at once"
            );
            assert!(matches!(
                waiting.try_recv(),
                Ok(Ok(Ok(Taken::New(Some(_)))))
            ));
        });
    }

    #[test]
    fn a_frame_from_outside_is_answered_once_predicted_and_let_go_where_it_would_be_refused() {
        founded(|founded| async move {
            let fits = writing(&founded, b"a");
            let refused = abi::encode(&vec![Step::Fail("no".to_owned())]);
            let (key, anchor) = (&founded.key, founded.first.tip());
            let refused = Frame::sign(key, NETWORK, anchor, None, "probe", refused);
            let published = Arc::new(Current::new());
            published.views.store(Some(founded.first.clone()));
            let mut based = over(founded.first.clone(), founded.mempool, &published);
            let given = |based: &mut Based<Context>, frame: &Frame| {
                let from_outside = (Party::Strangers, Source::Outside);
                given_by(based, from_outside, frame, Preconfirm::Off)
            };
            let mut answer = given(&mut based, &refused);
            assert!(
                answer.is_empty(),
                "it waits for a prediction it did not ask for"
            );
            predict_one(&mut based).await;
            let refusal = match answer.try_recv() {
                Ok(Ok(Err(refusal))) => refusal,
                other => panic!("the refused frame was taken: {other:?}"),
            };
            assert_eq!(refusal.reason, "probe");
            assert!(based.mempool.is_empty());
            let mut answer = given(&mut based, &fits);
            predict_one(&mut based).await;
            assert!(matches!(answer.try_recv(), Ok(Ok(Ok(Taken::New(Some(_)))))));
            assert_eq!(based.mempool.len(), 1);
        });
    }

    #[test]
    fn over_a_new_block_only_a_crowds_writes_go_until_its_turns_and_a_late_layer_is_shown_as_it_is()
    {
        founded(|founded| async move {
            let frame = |key: &str| writing(&founded, key.as_bytes());
            let crowd = ["a0", "a1", "a2", "a3"].map(|key| (Party::Account(1), frame(key)));
            let other = ["b0", "b1"].map(|key| (Party::Account(2), frame(key)));
            let weights = Weights {
                each: 1 << 20,
                largest: 7 << 19,
            };
            let (context, applied) = (founded.context.child("crowded"), founded.first.snapshot());
            let mempool = Mempool::new(context, Verified::new(NETWORK), weights, applied).unwrap();
            let published = Arc::new(Current::new());
            let mut based = over(founded.first.clone(), mempool, &published);
            for (from, frame) in crowd.into_iter().chain(other) {
                let mut answer = asked_by(&mut based, from, &frame, Preconfirm::On);
                predict_one(&mut based).await;
                let answer = answer.try_recv();
                assert!(matches!(answer, Ok(Ok(Ok(Taken::New(Some(_)))))));
            }
            let (first, next) = (founded.first.tip(), founded.next.tip());
            let shows = |key: &str| preconfirmed(&published, key.as_bytes()).is_some();
            assert!(["a0", "a1", "a2", "a3", "b0", "b1"].into_iter().all(shows));

            rebase_onto(&mut based, founded.next.clone());
            let newcomer = Party::Account(3);
            let mut waiting = asked_by(&mut based, newcomer, &frame("c0"), Preconfirm::On);
            for _predicted in ["a0", "b0", "c0", "a1"] {
                predict_one(&mut based).await;
                assert_eq!(preconfirmed_over(&published), Some(first));
                assert!(waiting.is_empty(), "b1 would be gone from what is shown");
            }
            predict_one(&mut based).await;
            assert_eq!(preconfirmed_over(&published), Some(next));
            assert!(["a0", "a1", "b0", "b1", "c0"].into_iter().all(shows));
            assert!(!shows("a2") && !shows("a3"), "the crowd's own wait");
            assert!(matches!(
                waiting.try_recv(),
                Ok(Ok(Ok(Taken::New(Some(_)))))
            ));

            rebase_onto(&mut based, founded.first.clone());
            predict_one(&mut based).await;
            assert_eq!(preconfirmed_over(&published), Some(next));
            rebase_onto(&mut based, founded.next.clone());
            assert_eq!(preconfirmed_over(&published), Some(first), "one block late");
        });
    }

    #[test]
    fn whoever_waits_for_a_prediction_hears_why_a_block_ended_the_wait() {
        founded(|founded| async move {
            let published = Arc::new(Current::new());
            let mut based = over(founded.first.clone(), founded.mempool, &published);
            rebase_onto(&mut based, founded.next.clone());
            let anchor = founded.next.tip();
            let frame = Frame::sign(&founded.key, NETWORK, anchor, None, "probe", Vec::new());
            let mut waiting = asked(&mut based, &frame, Preconfirm::On);
            assert!(waiting.is_empty());
            rebase_onto(&mut based, founded.first.clone());
            let refusal = match waiting.try_recv() {
                Ok(Ok(Err(refusal))) => refusal,
                other => panic!("the frame anchored at no block here was not refused: {other:?}"),
            };
            assert_eq!(refusal.reason, abi::reason::ANCHOR);
        });
    }
}
