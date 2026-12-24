// The node's pool task: on a thread of its own it owns the mempool, answers each submit over a
// oneshot against the newest view and what it already holds, rechecks what it holds after each
// block, and builds the blocks consensus proposes. Nothing it does waits on the writer.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use abi::Refusal;
use commonware_cryptography::ed25519::PublicKey;
use commonware_p2p::Fate;
use host::Tip;
use node::{Block, Checked, Mempool, Preconfirm, Source, Taken, Verified};
use tokio::sync::{mpsc, oneshot, watch};

use crate::changes::{Changes, Shown};
use crate::mesh::Outbound;
use crate::relay::Relay;
use crate::view::{Current, Speculative, View};
use crate::{Context, Error, Result};

const TARGET: &str = "ducktape::pool";

type Answer = Result<std::result::Result<Taken, Refusal>>;

pub(crate) struct Submit {
    checked: Checked,
    source: Source,
    preconfirm: Preconfirm,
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
    Replay,
    Submit(Submit),
    Seated(Vec<PublicKey>),
    Relayed(Fate<PublicKey>),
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
        source: Source,
        preconfirm: Preconfirm,
    ) -> Answer {
        let (reply, answer) = oneshot::channel();
        let submit = Submit {
            checked,
            source,
            preconfirm,
            reply,
        };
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
    posts: blob::service::Posts,
}

struct Based<E: Context> {
    mempool: Mempool<E>,
    base: Arc<View<E>>,
    published: Arc<Current<E>>,
    applied: Arc<AtomicU64>,
    steps: u64,
    changes: Changes<E>,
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

pub(crate) fn start<E: Context>(
    context: E,
    verified: Verified,
    base: Arc<View<E>>,
    publishing: Publishing<E>,
    relay: Relay<Outbound<E>>,
    posts: blob::service::Posts,
    tips: watch::Receiver<u64>,
) -> Result<Pooling<E>> {
    let Publishing { published, changes } = publishing;
    let network = verified.network().to_vec();
    let mempool = Mempool::new(context, verified, base.snapshot())?;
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
    };
    let pool = Pool {
        based,
        relay,
        network,
        posts,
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
    loop {
        let event = next(
            &pool.based.published,
            pool.based.mempool.replaying(),
            &mut wakes,
        )
        .await;
        let flow = match event {
            Event::Build(build) => built(&mut pool.based, build),
            Event::Receipt(receipt) => receipted(&mut pool, receipt).await,
            Event::Viewed(view) => viewed(&mut pool.based, view),
            Event::Withdrawn => withdrawn(),
            Event::Replay => replayed(&mut pool.based).await,
            Event::Submit(submit) => submitted(&mut pool, submit).await,
            Event::Seated(validators) => seated(&mut pool, &validators),
            Event::Relayed(fate) => relayed(&mut pool, fate),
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

async fn next<E: Context>(
    published: &Current<E>,
    replaying: bool,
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
        () = std::future::ready(()), if replaying => Event::Replay,
        receipt = wakes.receipts.recv() => receipt.map_or(Event::Unasked, Event::Receipt),
        asked = wakes.inbox.recv() => asked.unwrap_or(Event::Unasked),
    }
}

fn built<E: Context>(based: &mut Based<E>, build: Build) -> Flow {
    let Build {
        parent,
        unapplied,
        time,
        reply,
    } = build;
    let block = based
        .mempool
        .build(parent, unapplied.iter().map(AsRef::as_ref), time);
    let _ = reply.send(block);
    Flow::Pooling
}

fn viewed<E: Context>(based: &mut Based<E>, view: Arc<View<E>>) -> Flow {
    rebase_onto(based, view);
    Flow::Pooling
}

fn rebase_onto<E: Context>(based: &mut Based<E>, view: Arc<View<E>>) {
    let same_height = view.tip().height == based.base.tip().height;
    if same_height {
        return;
    }
    let stale = match based.mempool.rebase(view.snapshot()) {
        Ok(stale) => stale,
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
        dropped = stale.len(),
        held = based.mempool.len(),
        "the pool rechecked what it holds against a new block"
    );
    based.base = view;
    based
        .applied
        .store(based.mempool.applied().height, Ordering::Release);
    if !based.mempool.replaying() {
        rebuilt(based);
    }
}

async fn caught_up<E: Context>(based: &mut Based<E>) {
    if let Some(newest) = based.published.views.load_full() {
        rebase_onto(based, newest);
    }
    while based.mempool.replaying() {
        replay_one(based).await;
    }
}

fn withdrawn() -> Flow {
    Flow::Pooling
}

async fn replayed<E: Context>(based: &mut Based<E>) -> Flow {
    replay_one(based).await;
    Flow::Pooling
}

async fn replay_one<E: Context>(based: &mut Based<E>) {
    if let Err(error) = based.mempool.replay().await {
        tracing::warn!(
            target: TARGET,
            event = "pool_unreplayed",
            %error,
            reason = "replay_failed",
            "the pool could not predict a held frame again over a new block"
        );
    }
    let replayed = !based.mempool.replaying();
    if replayed {
        rebuilt(based);
    }
}

async fn submitted<E: Context>(pool: &mut Pool<E>, submit: Submit) -> Flow {
    let Submit {
        checked,
        source,
        preconfirm,
        reply,
    } = submit;
    let taken = take(&mut pool.based, checked, source, preconfirm).await;
    let _ = reply.send(taken);
    pool.relay.send(pool.based.mempool.pool());
    Flow::Pooling
}

async fn take<E: Context>(
    based: &mut Based<E>,
    checked: Checked,
    source: Source,
    preconfirm: Preconfirm,
) -> Answer {
    caught_up(based).await;
    let taken = based
        .mempool
        .take(checked, source, preconfirm)
        .await
        .map_err(Error::from);
    let predicted = matches!(taken, Ok(Ok(Taken::New(Some(_)))));
    if predicted {
        foreseen(based);
    }
    taken
}

async fn own<E: Context>(pool: &mut Pool<E>, frame: Vec<u8>) -> Answer {
    let checked = match node::admissible(frame, &pool.network) {
        Ok(checked) => checked,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let taken = take(&mut pool.based, checked, Source::Client, Preconfirm::Off).await;
    pool.relay.send(pool.based.mempool.pool());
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

async fn receipted<E: Context>(pool: &mut Pool<E>, receipt: Receipt) -> Flow {
    let Receipt {
        says,
        posted,
        fresh,
        reseated,
    } = receipt;
    let reposted = match posted {
        Some(frame) => Reposted::of(&own(pool, frame).await),
        None => Reposted::Unheld,
    };
    if !reposted.wants_fresh(reseated) {
        return Flow::Pooling;
    }
    match own(pool, fresh.clone()).await {
        Ok(Ok(Taken::New(_))) => {
            pool.posts.posted(&says, fresh);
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
    pool.relay.send(pool.based.mempool.pool());
    Flow::Pooling
}

fn relayed<E: Context>(pool: &mut Pool<E>, fate: Fate<PublicKey>) -> Flow {
    pool.relay.hear(fate);
    pool.relay.send(pool.based.mempool.pool());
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

fn rebuilt<E: Context>(based: &mut Based<E>) {
    let view = publish(based);
    based.changes.shown(Shown::Rebased {
        base: based.base.tip().height,
        flushed: view.flushed(),
        view,
    });
}

fn foreseen<E: Context>(based: &mut Based<E>) {
    let view = publish(based);
    let flushed = based.mempool.flushed();
    if flushed.is_empty() {
        return;
    }
    based.changes.shown(Shown::Frame {
        base: based.base.tip().height,
        writes: flushed.clone(),
        view,
    });
}

fn speculative<E: Context>(base: &Arc<View<E>>, mempool: &Mempool<E>, step: u64) -> Speculative<E> {
    Speculative::over(base.clone(), mempool.speculative().clone(), step)
}

#[cfg(test)]
mod tests {
    use abi::Refusal;
    use tokio::sync::{mpsc, oneshot, watch};

    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    use abi::{HostOp, HostReply, Outcome};
    use fixture_probe::{Reply, Step};
    use host::{Layer, Tip};
    use node::{Frame, Preconfirm, Signing as _, Source, Taken};

    use super::{
        Answer, Based, Event, Receipt, Reposted, Wakes, next, rebase_onto, replay_one, take,
    };
    use crate::changes::Changes;
    use crate::view::Current;
    use crate::view::tests::{NETWORK, founded};

    type Context = node::Steady<commonware_runtime::tokio::Context>;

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
        let event = next(&published, false, &mut wakes).await;
        assert!(matches!(event, Event::Withdrawn));
        let event = next(&published, false, &mut wakes).await;
        assert!(matches!(event, Event::Receipt(_)));
        let event = next(&published, false, &mut wakes).await;
        assert!(matches!(event, Event::Seated(_)));
    }

    #[tokio::test]
    async fn a_close_goes_before_every_tip_replay_receipt_and_ask_queued_ahead_of_it() {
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
        let event = next(&published, true, &mut wakes).await;
        assert!(matches!(event, Event::Close(_)));
    }

    #[test]
    fn a_frame_anchored_at_the_published_tip_is_taken_before_the_writer_sends_that_tip() {
        founded(|founded| async move {
            let published = Arc::new(Current::new());
            published.views.store(Some(founded.next.clone()));
            let mut based = Based {
                mempool: founded.mempool,
                base: founded.first,
                published,
                applied: Arc::new(AtomicU64::new(0)),
                steps: 0,
                changes: Changes::unheard(),
            };
            let anchor = founded.next.tip();
            let frame = Frame::sign(&founded.key, NETWORK, anchor, None, "valset", Vec::new());
            let checked = node::admissible(frame.encode(), NETWORK).unwrap();
            let taken = take(&mut based, checked, Source::Client, Preconfirm::Off).await;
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
            let mut based = Based {
                mempool: founded.mempool,
                base: founded.first.clone(),
                published: published.clone(),
                applied: Arc::new(AtomicU64::new(0)),
                steps: 0,
                changes: Changes::unheard(),
            };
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
            let checked = node::admissible(held.encode(), NETWORK).unwrap();
            let first = take(&mut based, checked, Source::Client, Preconfirm::On).await;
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
            let checked = node::admissible(reading.encode(), NETWORK).unwrap();
            let receipt = match take(&mut based, checked, Source::Client, Preconfirm::On).await {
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
            let mut based = Based {
                mempool: founded.mempool,
                base: founded.first.clone(),
                published: published.clone(),
                applied: Arc::new(AtomicU64::new(0)),
                steps: 0,
                changes: Changes::unheard(),
            };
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
            let checked = node::admissible(held.encode(), NETWORK).unwrap();
            let taken = take(&mut based, checked, Source::Client, Preconfirm::On).await;
            assert!(
                matches!(taken, Ok(Ok(Taken::New(Some(_))))),
                "taken: {taken:?}"
            );
            assert_eq!(preconfirmed(&published, b"k"), Some(b"v".to_vec()));
            published.views.store(Some(founded.next.clone()));
            rebase_onto(&mut based, founded.next.clone());
            assert!(
                based.mempool.replaying(),
                "the held frame waits to be predicted again over the new block"
            );
            assert_eq!(
                preconfirmed(&published, b"k"),
                Some(b"v".to_vec()),
                "a preconfirmed read after a block, before the pool replays what it holds over it"
            );
            while based.mempool.replaying() {
                replay_one(&mut based).await;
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
            let mut based = Based {
                mempool: founded.mempool,
                base: founded.first.clone(),
                published: published.clone(),
                applied: Arc::new(AtomicU64::new(0)),
                steps: 0,
                changes: Changes::unheard(),
            };
            rebase_onto(&mut based, founded.next.clone());
            assert!(
                !based.mempool.replaying(),
                "the pool holds nothing to replay"
            );
            assert_eq!(preconfirmed_over(&published), Some(founded.next.tip()));
            assert_eq!(preconfirmed(&published, b"k"), None);
        });
    }
}
