#[path = "sync/damage.rs"]
mod damage;
#[path = "sync/own.rs"]
mod own;
#[path = "sync/placed.rs"]
mod placed;
#[path = "sync/trust.rs"]
mod trust;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use abi::{BlobId, HostOp, kernel::validators, role};

use chain_frame::finalized::{Certificate, validators_of};
use commonware_codec::{Decode as _, Encode as _, EncodeSize as _};
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::simplex::types::{Finalization, Finalize, Proposal};
use commonware_consensus::types::{Epoch, Round, View};
use commonware_cryptography::{Digestible as _, Signer as _, ed25519, sha256};
use commonware_parallel::Sequential;
use commonware_runtime::{
    Clock as _, Runner as _, Spawner as _, Storage as _, Supervisor as _, deterministic,
};
use commonware_utils::iter::NonEmpty;
use fixture_halo as halo;
use fixture_probe::Step;
use fixture_programs::Change;
use fixture_wasm::{ACCESS, AWAITS, BLOBS, HALO, IDENTITY, PROBE, PROGRAMS, RELAY, VALSET};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::{Stream, StreamExt as _};
use host::{Founding, Genesis, Layer, Limits, Tip};
use light::{Followed, Trust};
use node::{Block, Frame, Node, Sequenced, Signing as _};
use state::{Storage, Store};
use statesync::{
    Ahead, Anchor, Anchors, Error, Exchange, Failure, Fault, Form, Request, Response, anchored,
    join, join_with, serve,
};

const WEIGHTS: node::pool::Weights = node::pool::Weights {
    each: 0,
    largest: node::BLOCK_BYTES,
};
const NETWORK: &[u8] = b"sync";
const TIME: u64 = 1_700_000_000;
const EPOCH_LENGTH: u64 = 4;

type Ctx = deterministic::Context;
type Shared = Arc<futures::lock::Mutex<Node<Ctx>>>;

fn key(seed: u64) -> ed25519::PrivateKey {
    ed25519::PrivateKey::from_seed(seed)
}

fn member(key: &ed25519::PrivateKey) -> validators::Member {
    validators::Member {
        key: key.public_key().as_ref().to_vec(),
        address: Some(format!("{}:1", key.public_key())),
        halo: format!("{}:2", key.public_key()),
    }
}

fn roles_of(program: &str) -> Vec<String> {
    let roles: &[&str] = match program {
        "programs" => &[role::PROGRAMS],
        "valset" => &[role::VALIDATORS],
        "identity" => &[role::IDENTITY],
        "blobs" => &[role::BLOBS],
        "awaits" => &[role::AWAITS],
        "halo" => &[role::HALO],
        "access" => &[role::ACCESS],
        _ => &[],
    };
    roles.iter().map(|role| (*role).to_owned()).collect()
}

fn genesis(members: &[validators::Member]) -> Genesis {
    Genesis {
        network: NETWORK.to_vec(),
        validators: members.to_vec(),
        programs: vec![
            Founding {
                program: "programs".into(),
                roles: roles_of("programs"),
                code: PROGRAMS.to_vec(),
                params: Vec::new(),
            },
            Founding {
                program: "valset".into(),
                roles: roles_of("valset"),
                code: VALSET.to_vec(),
                params: Vec::new(),
            },
            Founding {
                program: "identity".into(),
                roles: roles_of("identity"),
                code: IDENTITY.to_vec(),
                params: abi::encode(&Vec::<(Vec<u8>, u64)>::new()),
            },
            Founding {
                program: "blobs".into(),
                roles: roles_of("blobs"),
                code: BLOBS.to_vec(),
                params: Vec::new(),
            },
            Founding {
                program: "ping".into(),
                roles: roles_of("ping"),
                code: RELAY.to_vec(),
                params: Vec::new(),
            },
            Founding {
                program: "probe".into(),
                roles: roles_of("probe"),
                code: PROBE.to_vec(),
                params: abi::encode(&Vec::<Step>::new()),
            },
            Founding {
                program: "awaits".into(),
                roles: roles_of("awaits"),
                code: AWAITS.to_vec(),
                params: Vec::new(),
            },
            Founding {
                program: "halo".into(),
                roles: roles_of("halo"),
                code: HALO.to_vec(),
                params: abi::encode(&halo::Genesis { lanes: Vec::new() }),
            },
            Founding {
                program: "access".into(),
                roles: roles_of("access"),
                code: ACCESS.to_vec(),
                params: Vec::new(),
            },
        ],
        blobs: Vec::new(),
        hooks: Vec::new(),
        limits: Some(Limits::default()),
        epoch_length: EPOCH_LENGTH,
        time: TIME,
        member_cap: 16,
        block_time_ms: std::num::NonZeroU64::MIN,
        founder: None,
        queries: abi::kernel::validators::QueryPolicy::Signed,
    }
}

fn set(key: &[u8], value: &[u8]) -> Step {
    Step::Op(HostOp::Set {
        key: key.to_vec(),
        value: value.to_vec(),
    })
}

fn delete(key: &[u8]) -> Step {
    Step::Op(HostOp::Delete(key.to_vec()))
}

fn origin() -> Tip {
    let members: Vec<_> = (1..=3).map(|seed| member(&key(seed))).collect();
    Block::founded(NETWORK, TIME, &genesis(&members).beginning()).tip()
}

fn frame(key: &ed25519::PrivateKey, steps: Vec<Step>) -> Vec<u8> {
    Frame::sign(key, NETWORK, origin(), None, "probe", abi::encode(&steps)).encode()
}

async fn seal(
    context: &Ctx,
    node: &mut Node<Ctx>,
    frames: Vec<Vec<u8>>,
    preconfirm: node::Preconfirm,
) -> Block {
    let mut pool = node::Mempool::new(
        context.child("pool"),
        node.verified(),
        WEIGHTS,
        node.snapshot().unwrap(),
    )
    .unwrap();
    for frame in frames {
        let taken = pool
            .submit(frame, (), node::Source::Client, preconfirm)
            .await
            .unwrap()
            .unwrap();
        let predicted = taken.into_prediction();
        assert!(
            predicted
                .as_ref()
                .is_none_or(|receipt| matches!(receipt.outcome, abi::Outcome::Applied { .. })),
            "{predicted:?}"
        );
    }
    let tip = node.tip().unwrap();
    let block = pool.build(tip, std::iter::empty(), TIME + tip.height + 1, |_| true);
    drop(pool);
    let Sequenced::Applied { .. } = node.apply(&block).await.unwrap() else {
        panic!("block {} was already applied", block.height);
    };
    block
}

fn certify(
    signers: &[ed25519::PrivateKey],
    members: &[validators::Member],
    tip: Tip,
) -> Certificate {
    let keys: Vec<_> = members.iter().map(|member| member.key.clone()).collect();
    let validators = validators_of(&keys).unwrap();
    let epoch = tip.height / EPOCH_LENGTH;
    let proposal = Proposal::new(
        Round::new(Epoch::new(epoch), View::new(tip.height)),
        View::new(tip.height - 1),
        sha256::Digest(tip.id),
    );
    let mut finalizes: Vec<_> = signers
        .iter()
        .map(|signer| {
            let scheme = Scheme::signer(NETWORK, validators.clone(), signer.clone()).unwrap();
            Finalize::sign(&scheme, proposal.clone()).unwrap()
        })
        .collect();
    let first = finalizes.remove(0);
    let verifier = Scheme::verifier(NETWORK, validators);
    Finalization::from_owned_finalizes(
        &verifier,
        NonEmpty::new(first, finalizes.into_iter()),
        &Sequential,
    )
    .unwrap()
}

struct Source {
    node: Shared,
    context: Ctx,
    genesis: Block,
    certificates: Mutex<BTreeMap<u64, Certificate>>,
    blocks: Mutex<Vec<Block>>,
    holds: statesync::Holds<Ctx>,
    answers: statesync::AnswerBounds,
    followed: Mutex<Followed>,
    applied: Mutex<Vec<futures::channel::oneshot::Sender<()>>>,
}

impl Anchors for Source {
    async fn anchor(&self, tip: Tip) -> Option<Anchor> {
        if tip.height == 0 {
            return Some(Anchor::Genesis(self.genesis.clone()));
        }
        self.certificates
            .lock()
            .unwrap()
            .get(&tip.height)
            .cloned()
            .map(Anchor::Finalized)
    }
}

/// A source and the form it is asked to answer in.
#[derive(Clone)]
struct Loopback(Arc<Source>, Form);

impl Exchange for Loopback {
    type Error = Infallible;

    async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
        let request: Request = abi::decode(&abi::encode(&request)).unwrap();
        let node = self.0.node.lock().await;
        let published = statesync::Published::of(&node, None).unwrap();
        drop(node);
        let served = serve(&published, &self.0.holds, request, self.0.answers).await;
        let response = anchored(served, &*self.0).await;
        let response = response.in_form(self.1).unwrap();
        Ok(abi::decode(&abi::encode(&response)).unwrap())
    }

    async fn hold(&self, past: Option<u64>) -> Result<statesync::Held, Infallible> {
        let published = loop {
            let (told, applied) = futures::channel::oneshot::channel();
            self.0.applied.lock().unwrap().push(told);
            let node = self.0.node.lock().await;
            let published = Arc::new(statesync::Published::of(&node, None).unwrap());
            drop(node);
            if past.is_none_or(|past| published.tip().height > past) {
                break published;
            }
            applied.await.unwrap();
        };
        let (served, hold) = statesync::held(published, &self.0.holds);
        let number = Some(hold.number());
        let response = anchored(served, &*self.0).await;
        let ending: statesync::Ending = Box::pin(async move {
            let _hold = hold;
            futures::future::pending::<()>().await
        });
        Ok(statesync::Held {
            head: abi::decode(&abi::encode(&response)).unwrap(),
            hold: number,
            ending,
        })
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        Ok(self.0.followed.lock().unwrap().clone())
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        let source = self.0.clone();
        futures::stream::iter(ids).then(move |id| {
            let source = source.clone();
            async move {
                let node = source.node.lock().await;
                Ok(node.host().blob(&id, node.now()).await.unwrap())
            }
        })
    }
}

#[derive(Clone)]
struct Refusing;

impl Exchange for Refusing {
    type Error = Infallible;

    async fn exchange(&self, _: Request) -> Result<Response, Infallible> {
        Ok(Response::Refused(abi::Refusal::new(
            abi::reason::NOT_FOUND,
            "nothing here",
        )))
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        unreachable!("a source that refused its head is not asked what it stands on")
    }

    async fn hold(&self, _: Option<u64>) -> Result<statesync::Held, Infallible> {
        Ok(statesync::Held::unheld(self.exchange(Request::Head).await?))
    }

    fn stream_blobs(
        &self,
        _: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        futures::stream::empty()
    }
}

/// Serves from the source, except what `withheld` picks: that it refuses
/// when `refuses`, and otherwise never answers, as a peer gone quiet.
#[derive(Clone)]
struct Withholding {
    source: Loopback,
    withheld: fn(Asked<'_>) -> bool,
    refuses: bool,
}

impl Exchange for Withholding {
    type Error = Infallible;

    async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
        if !(self.withheld)(Asked::Request(&request)) {
            return self.source.exchange(request).await;
        }
        if !self.refuses {
            futures::future::pending::<()>().await;
        }
        Ok(Response::Refused(abi::Refusal::new(
            abi::reason::NOT_FOUND,
            "withheld",
        )))
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        self.source.trusted().await
    }

    async fn hold(&self, _: Option<u64>) -> Result<statesync::Held, Infallible> {
        Ok(statesync::Held::unheld(self.exchange(Request::Head).await?))
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        let withheld = (self.withheld)(Asked::Blob(0));
        match (withheld, self.refuses) {
            (false, _) => self.source.stream_blobs(ids).left_stream(),
            (true, false) => futures::stream::pending().left_stream().right_stream(),
            (true, true) => futures::stream::iter(ids.into_iter().map(|_| Ok(None)))
                .right_stream()
                .right_stream(),
        }
    }
}

/// Serves from the source and counts probe's sync requests in `asked`;
/// past `serves` of them it refuses each, and the join ends on it.
#[derive(Clone)]
struct Counting {
    source: Loopback,
    asked: Arc<AtomicUsize>,
    held: Arc<AtomicUsize>,
    serves: usize,
}

impl Exchange for Counting {
    type Error = Infallible;

    async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
        let refused = probe_sync(Asked::Request(&request))
            && self.asked.fetch_add(1, Ordering::SeqCst) >= self.serves;
        if refused {
            return Ok(Response::Refused(abi::Refusal::new(
                abi::reason::NOT_FOUND,
                "no more",
            )));
        }
        self.source.exchange(request).await
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        self.source.trusted().await
    }

    async fn hold(&self, past: Option<u64>) -> Result<statesync::Held, Infallible> {
        self.held.fetch_add(1, Ordering::SeqCst);
        self.source.hold(past).await
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        self.source.stream_blobs(ids)
    }
}

/// Every blob, which a joiner fetches once it has adopted the state.
fn blobs(asked: Asked<'_>) -> bool {
    matches!(asked, Asked::Blob(_))
}

/// `program`'s sync; the head lists the reserved programs, then identity
/// and ping, before probe.
fn syncing(asked: Asked<'_>, program: &str) -> bool {
    matches!(asked, Asked::Request(Request::Sync { program: syncing, .. }) if syncing == program)
}

fn probe_sync(asked: Asked<'_>) -> bool {
    syncing(asked, "probe")
}

fn identity_sync(asked: Asked<'_>) -> bool {
    syncing(asked, "identity")
}

#[derive(Clone, Copy)]
enum Asked<'a> {
    Request(&'a Request),
    Blob(usize),
}

fn past_the_first_blob(asked: Asked<'_>) -> bool {
    matches!(asked, Asked::Blob(nth) if nth > 0)
}

/// Joins `name` into `dir` and cuts the join off once it waits on what
/// `exchange` never answers, as a crash or a Ctrl-C does: nothing after the
/// cut runs.
async fn cut_off<X: Exchange>(context: &Ctx, name: &'static str, dir: &Path, exchange: X) {
    let joining = join(
        context.child(name),
        name,
        dir,
        NETWORK.to_vec(),
        PAUSE,
        exchange,
    );
    let waited = context.sleep(std::time::Duration::from_secs(5));
    futures::pin_mut!(joining, waited);
    let cut = futures::future::select(joining, waited).await;
    assert!(
        matches!(cut, futures::future::Either::Right(_)),
        "the join was cut off"
    );
}

async fn advance(
    source: &Arc<Source>,
    keys: &[ed25519::PrivateKey],
    members: &[validators::Member],
    frames: Vec<Vec<u8>>,
) -> Tip {
    let (source, keys, members) = (source.clone(), keys.to_vec(), members.to_vec());
    let a_node_apart_from_the_joiner = source.context.child("source");
    a_node_apart_from_the_joiner
        .spawn(|_| async move { apply(&source, &keys, &members, frames).await })
        .await
        .unwrap()
}

async fn apply(
    source: &Source,
    keys: &[ed25519::PrivateKey],
    members: &[validators::Member],
    frames: Vec<Vec<u8>>,
) -> Tip {
    let mut node = source.node.lock().await;
    let block = seal(&source.context, &mut node, frames, node::Preconfirm::On).await;
    drop(node);
    let tip = block.tip();
    source.blocks.lock().unwrap().push(block);
    let certificate = certify(keys, members, tip);
    source
        .certificates
        .lock()
        .unwrap()
        .insert(tip.height, certificate);
    for waiting in source.applied.lock().unwrap().drain(..) {
        let _ = waiting.send(());
    }
    tip
}

struct Network {
    keys: Vec<ed25519::PrivateKey>,
    members: Vec<validators::Member>,
    source: Arc<Source>,
    _dir: fixture_wasm::Home,
}

async fn found(context: &Ctx) -> Network {
    found_as(context, "source").await
}

/// Founds the network as the source's store `name`.
async fn found_as(context: &Ctx, name: &'static str) -> Network {
    found_answering_as(context, name, statesync::AnswerBounds::default()).await
}

async fn found_answering_as(
    context: &Ctx,
    name: &'static str,
    answers: statesync::AnswerBounds,
) -> Network {
    found_by(context, name, answers, (1..=3).map(key).collect()).await
}

fn founding(members: &[validators::Member]) -> Followed {
    let mut validators: Vec<_> = members.iter().map(|member| member.key.clone()).collect();
    validators.sort();
    Followed {
        trust: Trust {
            network: String::from_utf8(NETWORK.to_vec()).unwrap(),
            epoch_length: EPOCH_LENGTH,
            epoch: 0,
            validators,
        },
        close: None,
    }
}

async fn found_by(
    context: &Ctx,
    name: &'static str,
    answers: statesync::AnswerBounds,
    keys: Vec<ed25519::PrivateKey>,
) -> Network {
    let members: Vec<_> = keys.iter().map(member).collect();
    let followed = Mutex::new(founding(&members));
    let dir = fixture_wasm::home();
    let (node, genesis, _) = Node::found(
        context.child(name),
        name,
        dir.path(),
        self::genesis(&members),
    )
    .await
    .unwrap();
    Network {
        keys,
        members,
        source: Arc::new(Source {
            node: Arc::new(futures::lock::Mutex::new(node)),
            context: context.child("pool"),
            genesis,
            certificates: Mutex::new(BTreeMap::new()),
            blocks: Mutex::new(Vec::new()),
            holds: statesync::Holds::default(),
            answers,
            followed,
            applied: Mutex::default(),
        }),
        _dir: dir,
    }
}

impl Network {
    async fn advance(&mut self, frames: Vec<Vec<u8>>) -> Tip {
        advance(&self.source, &self.keys, &self.members, frames).await
    }

    fn exchange(&self) -> Loopback {
        self.exchange_in(Form::Zstd)
    }

    fn exchange_in(&self, form: Form) -> Loopback {
        Loopback(self.source.clone(), form)
    }

    fn withholding(&self, withheld: fn(Asked<'_>) -> bool, refuses: bool) -> Withholding {
        Withholding {
            source: self.exchange(),
            withheld,
            refuses,
        }
    }

    fn counting(&self, asked: &Arc<AtomicUsize>, serves: usize) -> Counting {
        Counting {
            source: self.exchange(),
            asked: asked.clone(),
            held: Arc::default(),
            serves,
        }
    }

    async fn root(&self) -> abi::Root {
        self.source.node.lock().await.host().root().unwrap()
    }
}

#[test]
fn a_node_behind_its_source_asks_once_and_goes_on_when_the_source_applies_a_block() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let past = network.advance(Vec::new()).await.height;
        let asked = network.counting(&Arc::default(), usize::MAX);
        let held = asked.held.clone();
        let source = network.source.clone();
        let began = context.current();
        let pause = Duration::from_secs(3600);
        let waiting = statesync::ahead(context.child("waiter"), pause, asked, past);
        let applying = async {
            while source.applied.lock().unwrap().is_empty() {
                commonware_runtime::reschedule().await;
            }
            network.advance(Vec::new()).await
        };
        let (went_on, tip) = futures::join!(waiting, applying);
        went_on.unwrap();
        assert_eq!(tip.height, past + 1);
        assert_eq!(held.load(Ordering::SeqCst), 1);
        let waited = context.current().duration_since(began).unwrap();
        assert!(waited < pause, "the node slept through no pause");
    });
}

#[test]
fn a_joiner_adopts_the_state_at_a_finalized_tip() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let alice = key(11);
        network
            .advance(vec![frame(&alice, vec![set(b"a", b"1")])])
            .await;
        let tip = network
            .advance(vec![frame(&alice, vec![set(b"b", b"2")])])
            .await;
        assert_eq!(tip.height, 2);

        let dir = fixture_wasm::home();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.exchange(),
        )
        .await
        .unwrap();

        let source = network.source.node.lock().await;
        assert_eq!(joined.node.tip().unwrap(), tip);
        assert_eq!(
            joined.node.host().root().unwrap(),
            source.host().root().unwrap()
        );
        assert_eq!(
            joined.node.host().programs().unwrap(),
            source.host().programs().unwrap()
        );
        assert!(joined.node.host().missing_blobs().unwrap().is_empty());
        assert_eq!(
            joined.node.block_time_ms().unwrap(),
            source.block_time_ms().unwrap()
        );
        assert_eq!(
            joined
                .node
                .view(Layer::Confirmed)
                .get("probe", b"b")
                .unwrap(),
            Some(b"2".to_vec())
        );
        assert_eq!(
            joined.node.epoch_members(0).unwrap(),
            Some(network.members.clone())
        );
        let Anchor::Finalized(certificate) = joined.anchor else {
            panic!("a finalized tip starts from its certificate");
        };
        assert_eq!(certificate, network.source.certificates.lock().unwrap()[&2]);
    });
}

#[test]
fn a_joined_node_applies_the_next_block_like_the_source() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let alice = key(11);
        network
            .advance(vec![frame(&alice, vec![set(b"a", b"1")])])
            .await;
        let dir = fixture_wasm::home();
        let mut joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.exchange(),
        )
        .await
        .unwrap();

        let mut source = network.source.node.lock().await;
        let block = seal(
            &network.source.context,
            &mut source,
            vec![frame(&alice, vec![set(b"c", b"3")])],
            node::Preconfirm::Off,
        )
        .await;
        let Sequenced::Applied { applied, .. } = joined.node.apply(&block).await.unwrap() else {
            panic!("the joiner had not seen block {}", block.height);
        };
        assert_eq!(applied.root, source.host().root().unwrap());
        assert_eq!(
            joined
                .node
                .view(Layer::Confirmed)
                .get("probe", b"c")
                .unwrap(),
            Some(b"3".to_vec())
        );
        assert_eq!(
            joined
                .node
                .view(Layer::Confirmed)
                .get("probe", b"a")
                .unwrap(),
            Some(b"1".to_vec())
        );
    });
}

#[test]
fn a_joined_node_finds_the_rows_of_a_program_whose_rename_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let alice = key(11);
        let closed = abi::encode(&(b"#closed/probe".to_vec(), 1u64));
        let closed = Frame::sign(&alice, NETWORK, origin(), None, "identity", closed);
        let kept = frame(&alice, vec![set(b"a", b"1")]);
        network.advance(vec![kept, closed.encode()]).await;
        let change = Change::Rename {
            from: "probe".into(),
            to: "owner/probe".into(),
        };
        let change = abi::encode(&change);
        let rename = Frame::sign(&alice, NETWORK, origin(), None, "programs", change);
        network.advance(vec![rename.encode()]).await;
        network.advance(Vec::new()).await;

        let dir = fixture_wasm::home();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.exchange(),
        )
        .await
        .unwrap();
        let host = joined.node.host();
        assert!(host.programs().unwrap().contains_key("probe"));
        let row = host.source().get(Layer::Confirmed, "owner/probe", b"a");
        assert_eq!(row.unwrap(), Some(b"1".to_vec()));
    });
}

#[test]
fn a_joiner_at_genesis_starts_from_the_genesis_block() {
    deterministic::Runner::default().start(|context| async move {
        let network = found(&context).await;
        let dir = fixture_wasm::home();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.exchange(),
        )
        .await
        .unwrap();
        assert_eq!(joined.node.tip().unwrap(), network.source.genesis.tip());
        let Anchor::Genesis(block) = joined.anchor else {
            panic!("a genesis tip starts from the genesis block");
        };
        assert_eq!(block, network.source.genesis);
    });
}

#[test]
fn a_certificate_from_strangers_is_rejected() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let tip = network.advance(Vec::new()).await;
        let strangers: Vec<_> = (21..=23).map(key).collect();
        let stranger_members: Vec<_> = strangers.iter().map(member).collect();
        let forged = certify(&strangers, &stranger_members, tip);
        network
            .source
            .certificates
            .lock()
            .unwrap()
            .insert(tip.height, forged);

        let dir = fixture_wasm::home();
        let error = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.exchange(),
        )
        .await
        .err()
        .expect("strangers cannot certify the tip");
        assert!(matches!(error, Error::Certificate { epoch: 0 }), "{error}");
    });
}

/// Epoch 1 seats the three validators and admits three residents beside
/// them; the tip's certificate carries the validators' quorum, which the
/// six members would not make.
#[test]
fn a_tip_certificate_verifies_against_the_validators_not_the_members() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let residents: Vec<_> = (21..=23).map(|seed| member(&key(seed))).collect();
        let enrolls = (21..=23).map(|seed| {
            let resident = key(seed);
            let enroll = fixture_valset::Op::Enroll {
                address: member(&resident).address,
                halo: member(&resident).halo,
                invite: None,
            };
            Frame::sign(
                &resident,
                NETWORK,
                origin(),
                None,
                "valset",
                abi::encode(&enroll),
            )
            .encode()
        });
        let mut tip = network.advance(enrolls.collect()).await;
        while tip.height < EPOCH_LENGTH {
            tip = network.advance(Vec::new()).await;
        }

        let dir = fixture_wasm::home();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.exchange(),
        )
        .await
        .unwrap();
        assert_eq!(joined.node.tip().unwrap(), tip);
        let members = [network.members.clone(), residents].concat();
        assert_eq!(joined.node.epoch_members(1).unwrap(), Some(members));
    });
}

#[test]
fn a_certificate_naming_an_unrecorded_epoch_is_rejected() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let tip = network.advance(Vec::new()).await;
        let unrecorded = Tip {
            height: 9 * EPOCH_LENGTH,
            ..tip
        };
        let forged = certify(&network.keys, &network.members, unrecorded);
        network
            .source
            .certificates
            .lock()
            .unwrap()
            .insert(tip.height, forged);

        let dir = fixture_wasm::home();
        let error = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.exchange(),
        )
        .await
        .err()
        .expect("no state records epoch 9");
        assert!(matches!(error, Error::Unrecorded { epoch: 9 }), "{error}");
    });
}

#[test]
fn a_refusal_ends_the_join() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let error = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            Refusing,
        )
        .await
        .err()
        .expect("a refused head cannot be joined");
        assert!(matches!(error, Error::Refused(_)), "{error}");
    });
}

/// A join cut off after it adopted the state, retried once the source
/// deleted a key there, reads the key as the source does.
#[test]
fn a_retry_after_a_cut_off_join_reads_what_the_source_reads() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let alice = key(11);
        network
            .advance(vec![frame(&alice, vec![set(b"gone", b"1")])])
            .await;
        let dir = fixture_wasm::home();
        cut_off(
            &context,
            "joiner",
            dir.path(),
            network.withholding(blobs, false),
        )
        .await;
        assert!(dir.path().join("state").exists());

        network
            .advance(vec![frame(&alice, vec![delete(b"gone")])])
            .await;
        let joined = join(
            context.child("retried"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.exchange(),
        )
        .await
        .unwrap();
        assert_eq!(joined.node.host().root().unwrap(), network.root().await);
        let read = joined
            .node
            .view(Layer::Confirmed)
            .get("probe", b"gone")
            .unwrap();
        assert_eq!(read, None);
    });
}

/// A join resumes a sync it was cut off in: identity, synced before the
/// cut, is asked for nothing more.
#[test]
fn a_retried_join_resumes_the_programs_it_synced() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let tip = network
            .advance(vec![frame(&key(11), vec![set(b"a", b"1")])])
            .await;
        let dir = fixture_wasm::home();
        cut_off(
            &context,
            "joiner",
            dir.path(),
            network.withholding(probe_sync, false),
        )
        .await;

        let joined = join(
            context.child("retried"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.withholding(identity_sync, true),
        )
        .await
        .unwrap();
        assert_eq!(joined.node.tip().unwrap(), tip);
        assert_eq!(joined.node.host().root().unwrap(), network.root().await);
    });
}

/// A join cut off mid-sync on one chain leaves commitments that another
/// chain's join under the same name syncs over from nothing.
#[test]
fn a_join_resyncs_what_another_chain_left_under_its_name() {
    deterministic::Runner::default().start(|context| async move {
        let alice = key(11);
        let mut other = found(&context).await;
        other
            .advance(vec![frame(&alice, vec![set(b"a", b"other")])])
            .await;
        let dir = fixture_wasm::home();
        cut_off(
            &context,
            "joiner",
            dir.path(),
            other.withholding(probe_sync, false),
        )
        .await;
        assert!(!dir.path().join("state").exists());
        drop(other);

        let mut network = found_as(&context, "second").await;
        let tip = network
            .advance(vec![frame(&alice, vec![set(b"a", b"this")])])
            .await;
        let joined = join(
            context.child("joined"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.exchange(),
        )
        .await
        .unwrap();
        assert_eq!(joined.node.tip().unwrap(), tip);
        assert_eq!(joined.node.host().root().unwrap(), network.root().await);
    });
}

/// A join that failed after it adopted one chain's state leaves none of
/// that state to another chain's join under the same name.
#[test]
fn a_join_reads_nothing_another_chains_failed_join_adopted() {
    deterministic::Runner::default().start(|context| async move {
        let alice = key(11);
        let mut other = found(&context).await;
        other
            .advance(vec![frame(&alice, vec![set(b"other", b"1")])])
            .await;
        let dir = fixture_wasm::home();
        let error = join(
            context.child("other"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            other.withholding(blobs, true),
        )
        .await
        .err()
        .expect("a blob the source does not serve ends the join");
        assert!(matches!(error, Error::Blob(_)), "{error}");
        drop(other);

        let mut network = found_as(&context, "second").await;
        network
            .advance(vec![frame(&alice, vec![set(b"a", b"this")])])
            .await;
        let joined = join(
            context.child("joined"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.exchange(),
        )
        .await
        .unwrap();
        assert_eq!(joined.node.host().root().unwrap(), network.root().await);
        let read = joined
            .node
            .view(Layer::Confirmed)
            .get("probe", b"other")
            .unwrap();
        assert_eq!(read, None);
    });
}

/// A founding under the name of a join cut off mid-sync founds the root a
/// founding under a clean name does, over the half-synced commitment the
/// cut left.
#[test]
fn a_founding_after_a_cut_off_join_founds_the_clean_root() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        // a block past genesis puts probe's sync floor past 0
        network
            .advance(vec![frame(&key(11), vec![set(b"a", b"1")])])
            .await;
        let dir = fixture_wasm::home();
        cut_off(
            &context,
            "joiner",
            dir.path(),
            network.withholding(probe_sync, false),
        )
        .await;

        let clean = fixture_wasm::home();
        let (clean, _, _) = Node::found(
            context.child("clean"),
            "clean",
            clean.path(),
            genesis(&network.members),
        )
        .await
        .unwrap();
        let fresh = fixture_wasm::home();
        let (node, _, _) = Node::found(
            context.child("founded"),
            "joiner",
            fresh.path(),
            genesis(&network.members),
        )
        .await
        .unwrap();
        assert_eq!(node.host().root().unwrap(), clean.host().root().unwrap());
    });
}

/// A founding into a directory a join adopted a state in is refused: block
/// 0 is not that store's next.
#[test]
fn a_founding_over_a_joined_dir_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network
            .advance(vec![frame(&key(11), vec![set(b"a", b"1")])])
            .await;
        let dir = fixture_wasm::home();
        drop(
            join(
                context.child("joined"),
                "joiner",
                dir.path(),
                NETWORK.to_vec(),
                PAUSE,
                network.exchange(),
            )
            .await
            .unwrap(),
        );

        let refused = Node::found(
            context.child("founded"),
            "joiner",
            dir.path(),
            genesis(&network.members),
        )
        .await
        .err()
        .expect("a joined store has a height");
        let height = matches!(
            refused,
            node::Error::Host(host::Error::Height {
                expected: 2,
                got: 0
            })
        );
        assert!(height, "{refused}");
    });
}

/// A join a source's refusal ended mid-sync asks for all of probe when
/// retried: what it had of a program it did not finish is thrown away.
#[test]
fn a_retried_join_starts_over_a_program_its_source_refused_the_rest_of() {
    deterministic::Runner::default().start(|context| async move {
        let some_operations = statesync::AnswerBounds { bytes: 4096 };
        let mut network = found_answering_as(&context, "source", some_operations).await;
        let alice = key(11);
        let section = state::Tuning::default().items_per_section.get() as usize;
        let frames = (0..4 * section / 64)
            .map(|n| {
                let steps = (0..64)
                    .map(|i| set(format!("{n}-{i}").as_bytes(), b"1"))
                    .collect();
                frame(&alice, steps)
            })
            .collect();
        let tip = network.advance(frames).await;
        let fetch = answered(&network, some_operations).await.0.len();
        let serves = 1 + 2 * section / fetch + 1;
        let whole = Arc::new(AtomicUsize::new(0));
        let elsewhere = fixture_wasm::home();
        join(
            context.child("whole"),
            "whole",
            elsewhere.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.counting(&whole, usize::MAX),
        )
        .await
        .unwrap();
        let whole = whole.load(Ordering::SeqCst);
        assert!(whole > serves, "a whole sync of probe asks {whole} times");

        let dir = fixture_wasm::home();
        let refused = Arc::new(AtomicUsize::new(0));
        let error = join(
            context.child("refused"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.counting(&refused, serves),
        )
        .await
        .err()
        .expect("a request past the second whole section is refused");
        assert!(
            matches!(&error, Error::Refused(refusal) if refusal.reason == abi::reason::NOT_FOUND),
            "{error}"
        );

        let retried = Arc::new(AtomicUsize::new(0));
        let joined = join(
            context.child("retried"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.counting(&retried, usize::MAX),
        )
        .await
        .unwrap();
        assert_eq!(joined.node.tip().unwrap(), tip);
        assert_eq!(joined.node.host().root().unwrap(), network.root().await);
        let retried = retried.load(Ordering::SeqCst);
        assert_eq!(retried, whole);
    });
}

#[test]
fn a_join_asks_for_each_gap_whole_and_the_sources_byte_bound_decides_how_much_one_answer_carries() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let alice = key(11);
        let section = state::Tuning::default().items_per_section.get() as usize;
        let frames = (0..4 * section / 64)
            .map(|n| {
                let steps = (0..64)
                    .map(|i| set(format!("{n}-{i}").as_bytes(), b"1"))
                    .collect();
                frame(&alice, steps)
            })
            .collect();
        let tip = network.advance(frames).await;
        let (whole, wanted) = answered(&network, statesync::AnswerBounds::default()).await;
        assert_eq!(
            whole.len() as u64,
            wanted,
            "one answer holds all {wanted} operations"
        );
        let asked = Arc::new(AtomicUsize::new(0));
        let dir = fixture_wasm::home();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.counting(&asked, usize::MAX),
        )
        .await
        .unwrap();
        assert_eq!(joined.node.tip().unwrap(), tip);
        assert_eq!(joined.node.host().root().unwrap(), network.root().await);
        let asked = asked.load(Ordering::SeqCst);
        assert_eq!(
            asked, 2,
            "a join asks probe once for its boundary and once for all {wanted} operations, not {asked} times"
        );
    });
}

/// A program dropped from a store whose commitment a cut-off join left
/// half-synced is removed: the commitment does not open, so it is destroyed
/// by name, as `Host::open` removes each program the last block dropped.
#[test]
fn a_dropped_program_left_half_synced_is_removed() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        // a block past genesis puts probe's sync floor past 0
        network
            .advance(vec![frame(&key(11), vec![set(b"a", b"1")])])
            .await;
        let dir = fixture_wasm::home();
        cut_off(
            &context,
            "joiner",
            dir.path(),
            network.withholding(probe_sync, false),
        )
        .await;

        let state = tempfile::tempdir().unwrap();
        let mut store = Store::open(
            context.child("store"),
            "joiner",
            Storage::open(state.path()).unwrap(),
            Vec::new(),
        )
        .await
        .unwrap();
        store.remove_program("probe").await.unwrap();
    });
}

const PRUNES: usize = 3;
const CHURN_ROUNDS: u64 = 200;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hold {
    Unheld,
    Held,
    Restarted,
}

#[derive(Clone)]
struct Pruning {
    source: Loopback,
    keys: Vec<ed25519::PrivateKey>,
    members: Vec<validators::Member>,
    held: Arc<AtomicUsize>,
    heads: Arc<AtomicUsize>,
    stale: Arc<AtomicUsize>,
    prunes: Arc<Mutex<Vec<u64>>>,
    hold: Hold,
    releases: Vec<Vec<u8>>,
    kept: Arc<Mutex<Vec<statesync::Ending>>>,
    passed: Arc<Mutex<Option<(u64, u64, u64)>>>,
}

fn pruning_source(network: &Network, hold: Hold, releases: Vec<Vec<u8>>) -> Pruning {
    Pruning {
        source: network.exchange(),
        keys: network.keys.clone(),
        members: network.members.clone(),
        held: Arc::new(AtomicUsize::new(0)),
        heads: Arc::new(AtomicUsize::new(0)),
        stale: Arc::new(AtomicUsize::new(0)),
        prunes: Arc::new(Mutex::new(Vec::new())),
        hold,
        releases,
        kept: Arc::new(Mutex::new(Vec::new())),
        passed: Arc::new(Mutex::new(None)),
    }
}

impl Pruning {
    async fn probe_start(&self) -> u64 {
        let node = self.source.0.node.lock().await;
        let commitment = node.host().store().commitment("probe").unwrap();
        commitment.bounds().unwrap().start
    }

    async fn probe_floor(&self) -> u64 {
        let node = self.source.0.node.lock().await;
        let commitment = node.host().store().commitment("probe").unwrap();
        commitment.floor().unwrap()
    }

    async fn prune_past(&self, start: u64) {
        let mut starts = vec![self.probe_start().await];
        for round in 0..CHURN_ROUNDS {
            let past = *starts.last().unwrap() > start;
            let prunes = starts.windows(2).filter(|pair| pair[1] > pair[0]).count();
            if past && prunes >= PRUNES {
                break;
            }
            advance(&self.source.0, &self.keys, &self.members, churn(round)).await;
            starts.push(self.probe_start().await);
        }
        starts.dedup();
        *self.prunes.lock().unwrap() = starts;
    }

    async fn churn_past_floor(&self, start: u64) {
        if !self.releases.is_empty() {
            let releases = self.releases.clone();
            advance(&self.source.0, &self.keys, &self.members, releases).await;
        }
        let section = state::Tuning::default().items_per_section.get();
        for round in 0..CHURN_ROUNDS {
            let floor_passed = self.probe_floor().await > start + section;
            if floor_passed {
                break;
            }
            advance(&self.source.0, &self.keys, &self.members, churn(round)).await;
        }
        let floor = self.probe_floor().await;
        let kept = self.probe_start().await;
        *self.passed.lock().unwrap() = Some((start, floor, kept));
    }
}

impl Exchange for Pruning {
    type Error = Infallible;

    async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
        let held =
            probe_sync(Asked::Request(&request)) && self.held.fetch_add(1, Ordering::SeqCst) == 0;
        if let (true, Some(start)) = (held, sync_start(&request)) {
            match self.hold {
                Hold::Unheld => self.prune_past(start).await,
                Hold::Held => self.churn_past_floor(start).await,
                Hold::Restarted => {
                    self.kept.lock().unwrap().clear();
                    self.prune_past(start).await;
                }
            }
        }
        let response = self.source.exchange(request).await?;
        match &response {
            Response::Head(_) => {
                self.heads.fetch_add(1, Ordering::SeqCst);
            }
            Response::Refused(refusal) if refusal.reason == abi::reason::STALE => {
                self.stale.fetch_add(1, Ordering::SeqCst);
            }
            Response::Sync(_)
            | Response::SyncZstd(_)
            | Response::Refused(_)
            | Response::Released
            | Response::Rules { .. } => {}
        }
        Ok(response)
    }

    async fn hold(&self, past: Option<u64>) -> Result<statesync::Held, Infallible> {
        if self.hold == Hold::Unheld {
            return Ok(statesync::Held::unheld(self.exchange(Request::Head).await?));
        }
        self.heads.fetch_add(1, Ordering::SeqCst);
        let held = self.source.hold(past).await?;
        if self.hold == Hold::Held {
            return Ok(held);
        }
        self.kept.lock().unwrap().push(held.ending);
        let restartable: statesync::Ending = Box::pin(futures::future::pending());
        Ok(statesync::Held {
            ending: restartable,
            ..held
        })
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        self.source.trusted().await
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        self.source.stream_blobs(ids)
    }
}

fn sync_start(request: &Request) -> Option<u64> {
    let Request::Sync { request, .. } = request else {
        return None;
    };
    let decoded =
        <state::SyncRequest as commonware_codec::DecodeExt<_>>::decode(request.clone()).unwrap();
    Some(*decoded.start())
}

fn churn(round: u64) -> Vec<Vec<u8>> {
    let alice = key(11);
    (0..8)
        .map(|n| {
            let steps = (0..64)
                .map(|i| set(format!("churn-{n}-{i}").as_bytes(), &round.to_be_bytes()))
                .collect();
            frame(&alice, steps)
        })
        .collect()
}

#[test]
fn a_join_the_source_prunes_past_reads_the_head_again_and_adopts_the_later_root() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let first = network.advance(churn(CHURN_ROUNDS)).await;
        let pruning = pruning_source(&network, Hold::Unheld, Vec::new());

        let dir = fixture_wasm::home();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            pruning.clone(),
        )
        .await
        .unwrap();

        let prunes = pruning.prunes.lock().unwrap().clone();
        assert!(prunes.len() > PRUNES, "probe's log start moved {prunes:?}");
        assert!(pruning.stale.load(Ordering::SeqCst) >= 1);
        assert!(pruning.heads.load(Ordering::SeqCst) >= 2);
        let source = network.source.node.lock().await;
        let tip = source.tip().unwrap();
        assert!(tip.height > first.height);
        assert_eq!(joined.node.tip().unwrap(), tip);
        assert_eq!(
            joined.node.host().root().unwrap(),
            source.host().root().unwrap()
        );
        assert_eq!(
            joined
                .node
                .view(Layer::Confirmed)
                .get("probe", b"churn-7-63")
                .unwrap(),
            source
                .view(Layer::Confirmed)
                .get("probe", b"churn-7-63")
                .unwrap()
        );
    });
}

type Churn = fn(usize, &[BlobId]) -> Vec<Vec<Step>>;

#[derive(Clone)]
struct Churning {
    source: Loopback,
    keys: Vec<ed25519::PrivateKey>,
    members: Vec<validators::Member>,
    churn: Churn,
    asked: Arc<Mutex<Vec<Vec<BlobId>>>>,
}

impl Exchange for Churning {
    type Error = Infallible;

    async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
        self.source.exchange(request).await
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        self.source.trusted().await
    }

    async fn hold(&self, _: Option<u64>) -> Result<statesync::Held, Infallible> {
        Ok(statesync::Held::unheld(self.exchange(Request::Head).await?))
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        let round = {
            let mut asked = self.asked.lock().unwrap();
            asked.push(ids.clone());
            asked.len() - 1
        };
        let blocks: Vec<Vec<u8>> = (self.churn)(round, &ids)
            .into_iter()
            .enumerate()
            .map(|(n, steps)| {
                let mut unique = vec![set(format!("churn-{round}-{n}").as_bytes(), b"1")];
                unique.extend(steps);
                frame(&key(11), unique)
            })
            .collect();
        let blocks = Arc::new(blocks);
        let churning = self.clone();
        futures::stream::iter(ids.into_iter().enumerate()).then(move |(nth, id)| {
            let churning = churning.clone();
            let blocks = blocks.clone();
            async move {
                let node = churning.source.0.node.lock().await;
                let framed = node.host().blob(&id, node.now()).await.unwrap();
                drop(node);
                if nth == 0 {
                    for block in blocks.iter() {
                        let frames = vec![block.clone()];
                        advance(
                            &churning.source.0,
                            &churning.keys,
                            &churning.members,
                            frames,
                        )
                        .await;
                    }
                }
                Ok(framed)
            }
        })
    }
}

fn put_part(body: &[u8]) -> Step {
    Step::Op(HostOp::BlobPutAlone {
        hash: abi::HashKind::Sha256,
        kind: "part".into(),
        body: body.to_vec(),
    })
}

struct Installing<'a> {
    node: &'a mut Node<Ctx>,
    catching_up: Option<Arc<Source>>,
    installed: Vec<BlobId>,
}

impl statesync::Install for Installing<'_> {
    async fn install(&mut self, id: BlobId, framed: Vec<u8>) -> statesync::Result<()> {
        if let Some(source) = &self.catching_up {
            caught_up(self.node, source).await;
        }
        let written = self.node.host().blobs().write(&id, &framed);
        written.map_err(host::Error::from)?;
        self.installed.push(id);
        Ok(())
    }
}

async fn caught_up(node: &mut Node<Ctx>, source: &Source) {
    let tip = node.tip().unwrap().height;
    let unapplied: Vec<Block> = source
        .blocks
        .lock()
        .unwrap()
        .iter()
        .filter(|block| block.height > tip)
        .cloned()
        .collect();
    for block in unapplied {
        node.apply(&block).await.unwrap();
    }
}

fn released(round: usize, asked: &[BlobId]) -> Vec<Vec<Step>> {
    if round > 0 {
        return Vec::new();
    }
    let released = asked
        .iter()
        .map(|id| Step::Op(HostOp::BlobRelease(*id)))
        .collect();
    vec![released]
}

#[test]
fn a_fill_whose_blobs_are_released_while_it_streams_goes_past_them_and_keeps_no_unnamed_file() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let parts = vec![put_part(b"a"), put_part(b"b"), put_part(b"c")];
        network.advance(vec![frame(&key(11), parts)]).await;
        let dir = fixture_wasm::home();
        let mut joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.exchange(),
        )
        .await
        .unwrap();
        let missing = joined.node.host().missing_blobs().unwrap();
        assert_eq!(missing.len(), 3, "the join fetched only the programs' code");

        let churning = Churning {
            source: network.exchange(),
            keys: network.keys.clone(),
            members: network.members.clone(),
            churn: released,
            asked: Arc::new(Mutex::new(Vec::new())),
        };
        let mut filling = Installing {
            node: &mut joined.node,
            catching_up: Some(network.source.clone()),
            installed: Vec::new(),
        };
        let unserved = statesync::fill(
            context.child("fill"),
            PAUSE,
            churning.clone(),
            missing.clone(),
            &mut filling,
        )
        .await
        .unwrap();
        let landed: std::collections::BTreeSet<BlobId> =
            filling.installed.iter().copied().collect();
        assert_eq!(churning.asked.lock().unwrap().len(), 1);
        assert_eq!(
            landed.len(),
            1,
            "only the blob read before the release lands"
        );
        assert_eq!(unserved.len(), missing.len() - 1);

        let now = joined.node.now();
        let host = joined.node.host();
        for id in &landed {
            let named = host.readable(id, now).await.unwrap();
            assert!(!named, "{id:?} landed after its node released it");
        }
        host.mark_unnamed(&landed, now).await.unwrap();
        host.blobs().retention().swept();
        for id in &missing {
            assert!(!host.blobs().has(id).unwrap(), "{id:?} stays unnamed");
        }
    });
}

const PAUSE: Duration = Duration::from_secs(1);

const ASKED_WHILE_DOWN: usize = 3;

#[derive(Debug, thiserror::Error)]
#[error("the source is down")]
struct Outage(Failure);

impl Fault for Outage {
    fn failure(&self) -> Failure {
        self.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Serving,
    Down,
    Restored,
}

#[derive(Clone)]
struct Cut {
    source: Loopback,
    cuts: fn(Asked<'_>) -> bool,
    failure: Failure,
    phase: Arc<Mutex<Phase>>,
    failed: UnboundedSender<()>,
    heads: Arc<AtomicUsize>,
    served: Arc<AtomicUsize>,
    streams: Arc<AtomicUsize>,
}

impl Cut {
    fn restore(&self) {
        *self.phase.lock().unwrap() = Phase::Restored;
    }

    fn down(&self, asked: Asked<'_>) -> bool {
        let mut phase = self.phase.lock().unwrap();
        let cut_here = *phase == Phase::Serving && (self.cuts)(asked);
        if cut_here {
            *phase = Phase::Down;
        }
        let down = *phase == Phase::Down;
        if down {
            self.failed.unbounded_send(()).unwrap();
        }
        down
    }
}

impl Exchange for Cut {
    type Error = Outage;

    async fn exchange(&self, request: Request) -> Result<Response, Outage> {
        if self.down(Asked::Request(&request)) {
            return Err(Outage(self.failure));
        }
        if matches!(request, Request::Head) {
            self.heads.fetch_add(1, Ordering::SeqCst);
        }
        self.served.fetch_add(1, Ordering::SeqCst);
        let Ok(response) = self.source.exchange(request).await;
        Ok(response)
    }

    async fn trusted(&self) -> Result<Followed, Outage> {
        let Ok(followed) = self.source.trusted().await;
        Ok(followed)
    }

    async fn hold(&self, _: Option<u64>) -> Result<statesync::Held, Outage> {
        Ok(statesync::Held::unheld(self.exchange(Request::Head).await?))
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Outage>> + Send {
        self.streams.fetch_add(1, Ordering::SeqCst);
        let cut = self.clone();
        self.source
            .stream_blobs(ids)
            .enumerate()
            .map(move |(nth, read)| {
                let Ok(framed) = read;
                if cut.down(Asked::Blob(nth)) {
                    return Err(Outage(cut.failure));
                }
                cut.served.fetch_add(1, Ordering::SeqCst);
                Ok(framed)
            })
    }
}

fn cut(
    network: &Network,
    cuts: fn(Asked<'_>) -> bool,
    failure: Failure,
) -> (Cut, UnboundedReceiver<()>) {
    let (failed, told) = unbounded();
    let cut = Cut {
        source: network.exchange(),
        cuts,
        failure,
        phase: Arc::new(Mutex::new(Phase::Serving)),
        failed,
        heads: Arc::new(AtomicUsize::new(0)),
        served: Arc::new(AtomicUsize::new(0)),
        streams: Arc::new(AtomicUsize::new(0)),
    };
    (cut, told)
}

/// Serves as `X` does, and does not say how far it is: a join stands at the head it holds.
#[derive(Clone)]
struct Silent<X>(X);

impl<X: Exchange<Error = Infallible>> Exchange for Silent<X> {
    type Error = Outage;

    async fn exchange(&self, request: Request) -> Result<Response, Outage> {
        if matches!(request, Request::Head) {
            return Err(Outage(Failure::Transient("silent")));
        }
        let Ok(response) = self.0.exchange(request).await;
        Ok(response)
    }

    async fn hold(&self, past: Option<u64>) -> Result<statesync::Held, Outage> {
        let Ok(held) = self.0.hold(past).await;
        Ok(held)
    }

    async fn trusted(&self) -> Result<Followed, Outage> {
        let Ok(followed) = self.0.trusted().await;
        Ok(followed)
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Outage>> + Send {
        self.0.stream_blobs(ids).map(|answer| {
            let Ok(framed) = answer;
            Ok(framed)
        })
    }
}

fn never(_: Asked<'_>) -> bool {
    false
}

async fn join_through(
    context: &Ctx,
    name: &'static str,
    dir: &Path,
    cut: &Cut,
    mut told: UnboundedReceiver<()>,
    asks: usize,
) -> statesync::Result<statesync::Joined<Ctx>> {
    let joining = join(
        context.child(name),
        name,
        dir,
        NETWORK.to_vec(),
        PAUSE,
        cut.clone(),
    );
    let restoring = async {
        for _ in 0..asks {
            told.next().await.unwrap();
        }
        cut.restore();
    };
    let (joined, ()) = futures::join!(joining, restoring);
    joined
}

fn goes_on_after_an_outage(cuts: fn(Asked<'_>) -> bool, heads: usize) {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let tip = network
            .advance(vec![frame(&key(11), vec![set(b"a", b"1")])])
            .await;
        let transient = Failure::Transient("source_down");
        let (unbroken, told) = cut(&network, never, transient);
        let elsewhere = fixture_wasm::home();
        join_through(&context, "unbroken", elsewhere.path(), &unbroken, told, 0)
            .await
            .unwrap();
        assert_eq!(unbroken.streams.load(Ordering::SeqCst), 1);

        let (broken, told) = cut(&network, cuts, transient);
        let dir = fixture_wasm::home();
        let joined = join_through(
            &context,
            "joiner",
            dir.path(),
            &broken,
            told,
            ASKED_WHILE_DOWN,
        )
        .await
        .unwrap();
        assert_eq!(joined.node.tip().unwrap(), tip);
        assert_eq!(joined.node.host().root().unwrap(), network.root().await);
        assert!(joined.node.host().missing_blobs().unwrap().is_empty());
        assert_eq!(broken.heads.load(Ordering::SeqCst), heads);
    });
}

#[test]
fn a_join_whose_source_drops_mid_sync_asks_again_and_goes_on() {
    goes_on_after_an_outage(probe_sync, 3);
}

#[test]
fn a_join_whose_source_drops_while_it_fetches_blobs_asks_again_and_goes_on() {
    goes_on_after_an_outage(blobs, 2);
}

#[test]
fn a_join_whose_blob_stream_is_cut_mid_way_asks_for_the_blobs_it_lacks_and_goes_on() {
    goes_on_after_an_outage(past_the_first_blob, 2);
}

/// Two members a joining node holds a link to. One of them never answers what `broken` names.
#[derive(Clone)]
struct Two {
    good: Loopback,
    broken: fn(Asked<'_>) -> bool,
    turns: Arc<AtomicUsize>,
}

impl Two {
    fn answers(&self, asked: Asked<'_>) -> Result<(), Outage> {
        let good = self.turns.load(Ordering::SeqCst) % 2 == 1;
        match good || !(self.broken)(asked) {
            true => Ok(()),
            false => Err(Outage(Failure::Transient("source_failed"))),
        }
    }
}

impl Exchange for Two {
    type Error = Outage;

    async fn exchange(&self, request: Request) -> Result<Response, Outage> {
        self.answers(Asked::Request(&request))?;
        let Ok(response) = self.good.exchange(request).await;
        Ok(response)
    }

    async fn hold(&self, _: Option<u64>) -> Result<statesync::Held, Outage> {
        Ok(statesync::Held::unheld(self.exchange(Request::Head).await?))
    }

    async fn trusted(&self) -> Result<Followed, Outage> {
        let Ok(followed) = self.good.trusted().await;
        Ok(followed)
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Outage>> + Send {
        let asked = self.clone();
        self.good
            .stream_blobs(ids)
            .enumerate()
            .map(move |(nth, read)| {
                asked.answers(Asked::Blob(nth))?;
                let Ok(framed) = read;
                Ok(framed)
            })
    }

    async fn turn(&self) {
        self.turns.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn a_join_leaves_a_member_that_never_answers_for_the_one_beside_it() {
    let every = |_: Asked<'_>| true;
    let syncs = |asked: Asked<'_>| matches!(asked, Asked::Request(Request::Sync { .. }));
    let broken: [fn(Asked<'_>) -> bool; 4] = [every, syncs, blobs, past_the_first_blob];
    for broken in broken {
        deterministic::Runner::timed(std::time::Duration::from_secs(60)).start(
            |context| async move {
                let mut network = found(&context).await;
                let tip = network
                    .advance(vec![frame(&key(11), vec![set(b"a", b"1")])])
                    .await;
                let two = Two {
                    good: network.exchange(),
                    broken,
                    turns: Arc::default(),
                };
                let dir = fixture_wasm::home();
                let joined = join(
                    context.child("joiner"),
                    "joiner",
                    dir.path(),
                    NETWORK.to_vec(),
                    PAUSE,
                    two.clone(),
                );
                assert_eq!(joined.await.unwrap().node.tip().unwrap(), tip);
                assert_eq!(two.turns.load(Ordering::SeqCst), 1);
            },
        );
    }
}

#[test]
fn a_definite_failure_ends_the_join_at_once() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network
            .advance(vec![frame(&key(11), vec![set(b"a", b"1")])])
            .await;
        let (broken, told) = cut(&network, probe_sync, Failure::Definite);
        let dir = fixture_wasm::home();
        let error = join_through(&context, "joiner", dir.path(), &broken, told, 1)
            .await
            .err()
            .expect("a definite failure ends the join");
        assert!(matches!(error, Error::Exchange(_)), "{error}");
    });
}

/// Serves from the source, and notes how much its joiner had compiled as it took each code.
#[derive(Clone)]
struct Compiled {
    source: Loopback,
    images: std::path::PathBuf,
    files: Arc<Mutex<Vec<usize>>>,
}

fn files_in(images: &Path) -> usize {
    let Ok(engines) = std::fs::read_dir(images) else {
        return 0;
    };
    engines
        .map(|engine| std::fs::read_dir(engine.unwrap().path()).unwrap().count())
        .sum()
}

impl Exchange for Compiled {
    type Error = Infallible;

    async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
        self.source.exchange(request).await
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        self.source.trusted().await
    }

    async fn hold(&self, past: Option<u64>) -> Result<statesync::Held, Infallible> {
        self.source.hold(past).await
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        let (images, files) = (self.images.clone(), self.files.clone());
        let every = self.source.stream_blobs(ids).collect::<Vec<_>>();
        futures::stream::once(every)
            .flat_map(futures::stream::iter)
            .inspect(move |_| files.lock().unwrap().push(files_in(&images)))
    }
}

#[test]
fn a_join_takes_the_next_code_while_it_compiles_the_last_and_ends_with_every_one_compiled() {
    deterministic::Runner::default().start(|context| async move {
        let network = found(&context).await;
        let programs = network.source.node.lock().await.host().programs().unwrap();
        let codes: std::collections::BTreeSet<BlobId> = programs.into_values().collect();
        let nothing_compiled_yet = tempfile::tempdir().unwrap();
        let dir = nothing_compiled_yet.path();
        let source = Compiled {
            source: network.exchange(),
            images: dir.join("images"),
            files: Arc::default(),
        };
        let (id, exchange) = (NETWORK.to_vec(), source.clone());
        let joining = join(context.child("joiner"), "joiner", dir, id, PAUSE, exchange);
        let joined = joining.await.unwrap();
        let files = source.files.lock().unwrap().clone();
        assert_eq!(files.len(), codes.len());
        assert_eq!(
            files[..2],
            [0, 0],
            "the second came before the first was compiled"
        );
        let compiled = files_in(&source.images);
        let root = joined.node.host().root().unwrap();
        assert_eq!(root, network.root().await);
        assert_eq!(joined.node.host().unmade().unwrap(), None);
        drop(joined);
        let opened = Node::open(context.child("opened"), "joiner", dir, TIME).await;
        assert_eq!(opened.unwrap().host().unmade().unwrap(), None);
        assert_eq!(
            files_in(&source.images),
            compiled,
            "a start compiles nothing"
        );
    });
}

struct Kept(Vec<BlobId>);

impl statesync::Install for Kept {
    async fn install(&mut self, id: BlobId, _: Vec<u8>) -> statesync::Result<()> {
        self.0.push(id);
        Ok(())
    }
}

#[test]
fn a_fill_cut_mid_way_asks_for_what_it_lacks_and_installs_each_blob_once() {
    deterministic::Runner::default().start(|context| async move {
        let network = found(&context).await;
        let programs = network.source.node.lock().await.host().programs().unwrap();
        let code: std::collections::BTreeSet<BlobId> = programs.into_values().collect();
        let ids: Vec<BlobId> = code.into_iter().collect();
        assert!(ids.len() > 1, "the network names {} blobs", ids.len());
        let transient = Failure::Transient("source_down");
        let (broken, mut told) = cut(&network, past_the_first_blob, transient);
        let mut kept = Kept(Vec::new());
        let filling = statesync::fill(
            context.child("fill"),
            PAUSE,
            broken.clone(),
            ids.clone(),
            &mut kept,
        );
        let restoring = async {
            for _ in 0..ASKED_WHILE_DOWN {
                told.next().await.unwrap();
            }
            broken.restore();
        };
        let (filled, ()) = futures::join!(filling, restoring);
        assert_eq!(filled.unwrap(), Vec::<BlobId>::new());
        assert_eq!(kept.0, ids);
    });
}

#[test]
fn a_join_holding_its_head_adopts_it_while_the_source_prunes_past_it() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let first = network.advance(churn(CHURN_ROUNDS)).await;
        let holding = pruning_source(&network, Hold::Held, Vec::new());

        let dir = fixture_wasm::home();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            Silent(holding.clone()),
        )
        .await
        .unwrap();

        assert_eq!(holding.stale.load(Ordering::SeqCst), 0);
        assert_eq!(holding.heads.load(Ordering::SeqCst), 1);
        assert_eq!(joined.node.tip().unwrap(), first);
        let (start, floor, kept) = holding.passed.lock().unwrap().unwrap();
        assert!(
            floor > start,
            "probe's floor {floor} reached past the held {start}"
        );
        assert!(
            kept > start,
            "probe pruned to {kept}, past the held {start}, and the hold still served it"
        );

        network.advance(churn(CHURN_ROUNDS + 1)).await;
        let section = state::Tuning::default().items_per_section.get();
        assert!(
            floor > start + section,
            "the floor {floor} is a section past {start}"
        );
        let released = holding.probe_start().await;
        assert!(
            released > start,
            "probe prunes to {released} once the hold is gone"
        );
    });
}

#[test]
fn a_join_that_passes_again_holds_each_head_it_syncs_while_the_source_prunes_past_it() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let first = network.advance(churn(CHURN_ROUNDS)).await;
        let holding = pruning_source(&network, Hold::Held, Vec::new());

        let dir = fixture_wasm::home();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            holding.clone(),
        );
        let mut node = joined.await.unwrap().node;
        assert_eq!(holding.stale.load(Ordering::SeqCst), 0);
        assert!(node.tip().unwrap().height > first.height);

        caught_up(&mut node, &network.source).await;
        assert_eq!(node.host().root().unwrap(), network.root().await);
    });
}

#[test]
fn a_join_whose_source_restarts_mid_sync_holds_the_new_head_and_finishes() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let first = network.advance(churn(CHURN_ROUNDS)).await;
        let restarting = pruning_source(&network, Hold::Restarted, Vec::new());

        let dir = fixture_wasm::home();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            restarting.clone(),
        )
        .await
        .unwrap();

        assert_eq!(restarting.stale.load(Ordering::SeqCst), 1);
        assert_eq!(restarting.heads.load(Ordering::SeqCst), 3);
        let source = network.source.node.lock().await;
        let tip = source.tip().unwrap();
        assert!(tip.height > first.height);
        assert_eq!(joined.node.tip().unwrap(), tip);
        assert_eq!(
            joined.node.host().root().unwrap(),
            source.host().root().unwrap()
        );
    });
}

const ENDED_HOLDS: usize = 3;

#[derive(Clone)]
struct Unholding {
    source: Loopback,
    ending: usize,
    holds: Arc<AtomicUsize>,
    syncs: Arc<AtomicUsize>,
    ends: Arc<Mutex<Option<futures::channel::oneshot::Sender<()>>>>,
}

fn unholding(network: &Network, ending: usize) -> Unholding {
    Unholding {
        source: network.exchange(),
        ending,
        holds: Arc::new(AtomicUsize::new(0)),
        syncs: Arc::new(AtomicUsize::new(0)),
        ends: Arc::new(Mutex::new(None)),
    }
}

impl Exchange for Unholding {
    type Error = Infallible;

    async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
        if matches!(request, Request::Sync { .. }) {
            self.syncs.fetch_add(1, Ordering::SeqCst);
            let end = self.ends.lock().unwrap().take();
            if let Some(end) = end {
                end.send(()).unwrap();
                futures::future::pending::<()>().await;
            }
        }
        self.source.exchange(request).await
    }

    async fn hold(&self, past: Option<u64>) -> Result<statesync::Held, Infallible> {
        let held = self.source.hold(past).await?;
        let ends = self.holds.fetch_add(1, Ordering::SeqCst) < self.ending;
        if !ends {
            return Ok(held);
        }
        let (end, ended) = futures::channel::oneshot::channel();
        *self.ends.lock().unwrap() = Some(end);
        let holding = held.ending;
        let ending: statesync::Ending = Box::pin(async move {
            let _held = holding;
            let _ = ended.await;
        });
        Ok(statesync::Held { ending, ..held })
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        self.source.trusted().await
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        self.source.stream_blobs(ids)
    }
}

#[test]
fn a_join_whose_hold_ends_while_a_request_waits_asks_again_under_a_new_hold_and_finishes() {
    deterministic::Runner::default().start(|context| async move {
        let network = found(&context).await;
        let unholding = unholding(&network, 1);

        let dir = fixture_wasm::home();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            unholding.clone(),
        )
        .await
        .unwrap();

        assert_eq!(unholding.holds.load(Ordering::SeqCst), 2);
        assert!(unholding.syncs.load(Ordering::SeqCst) > 1);
        let source = network.source.node.lock().await;
        assert_eq!(joined.node.tip().unwrap(), source.tip().unwrap());
        assert_eq!(
            joined.node.host().root().unwrap(),
            source.host().root().unwrap()
        );
    });
}

#[test]
fn a_join_whose_holds_keep_ending_reads_the_head_once_a_pause() {
    deterministic::Runner::default().start(|context| async move {
        let network = found(&context).await;
        let unholding = unholding(&network, ENDED_HOLDS);

        let dir = fixture_wasm::home();
        let started = context.current();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            unholding.clone(),
        )
        .await
        .unwrap();
        let took = context.current().duration_since(started).unwrap();

        assert_eq!(unholding.holds.load(Ordering::SeqCst), ENDED_HOLDS + 1);
        let pauses = took.as_nanos() / PAUSE.as_nanos();
        assert!(
            pauses >= ENDED_HOLDS as u128,
            "the join read {} heads in {took:?}: one pause after each ended hold",
            ENDED_HOLDS + 1
        );
        let source = network.source.node.lock().await;
        assert_eq!(joined.node.tip().unwrap(), source.tip().unwrap());
    });
}

/// Serves from the source. Once the join releases probe, it churns probe's
/// floor past where probe's first sync started, asks that first request
/// again and sends the answer on `asked_again`.
#[derive(Clone)]
struct Releasing {
    source: Loopback,
    keys: Vec<ed25519::PrivateKey>,
    members: Vec<validators::Member>,
    first_probe_sync: Arc<Mutex<Option<Request>>>,
    asked_again: Arc<Mutex<Option<futures::channel::oneshot::Sender<Response>>>>,
}

impl Releasing {
    async fn probe_floor(&self) -> u64 {
        let node = self.source.0.node.lock().await;
        let commitment = node.host().store().commitment("probe").unwrap();
        commitment.floor().unwrap()
    }

    async fn ask_probe_again_past_its_floor(&self) {
        let first = self.first_probe_sync.lock().unwrap().clone().unwrap();
        let start = sync_start(&first).unwrap();
        let section = state::Tuning::default().items_per_section.get();
        for round in 0..CHURN_ROUNDS {
            let floor_passed = self.probe_floor().await > start + section;
            if floor_passed {
                break;
            }
            advance(&self.source.0, &self.keys, &self.members, churn(round)).await;
        }
        let Ok(answered) = self.source.exchange(first).await;
        let asked_again = self.asked_again.lock().unwrap().take();
        if let Some(asked_again) = asked_again {
            asked_again.send(answered).unwrap();
        }
    }
}

impl Exchange for Releasing {
    type Error = Infallible;

    async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
        let first_probe =
            probe_sync(Asked::Request(&request)) && self.first_probe_sync.lock().unwrap().is_none();
        if first_probe {
            *self.first_probe_sync.lock().unwrap() = Some(request.clone());
        }
        let releases_probe =
            matches!(&request, Request::Release { program, .. } if program == "probe");
        let response = self.source.exchange(request).await?;
        if releases_probe {
            self.ask_probe_again_past_its_floor().await;
        }
        Ok(response)
    }

    async fn hold(&self, past: Option<u64>) -> Result<statesync::Held, Infallible> {
        self.source.hold(past).await
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        self.source.trusted().await
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        self.source.stream_blobs(ids)
    }
}

#[test]
fn a_join_lets_go_of_each_program_it_synced_and_holds_the_rest() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let first = network.advance(churn(CHURN_ROUNDS)).await;
        let (asked_again, answered) = futures::channel::oneshot::channel();
        let releasing = Releasing {
            source: network.exchange(),
            keys: network.keys.clone(),
            members: network.members.clone(),
            first_probe_sync: Arc::default(),
            asked_again: Arc::new(Mutex::new(Some(asked_again))),
        };

        let dir = fixture_wasm::home();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            Silent(releasing.clone()),
        )
        .await
        .unwrap();

        drop(releasing);
        assert_eq!(joined.node.tip().unwrap(), first);
        let asked_again = answered.await.ok();
        let pruned = matches!(
            &asked_again,
            Some(Response::Refused(refusal)) if refusal.reason == abi::reason::STALE
        );
        assert!(
            pruned,
            "probe, synced and let go, is no longer held below the source's floor: {asked_again:?}"
        );
    });
}

/// How a source from before releases answers them.
#[derive(Clone, Copy)]
enum Unknown {
    /// It names no hold, so the join sends no release.
    NamesNoHold,
    /// It names a hold and refuses a release as a request it cannot read.
    Refuses,
    /// It names a hold and fails a release, as an old node's HTTP 400 does.
    Fails,
    /// It names a hold and never answers a release.
    Hangs,
}

/// A source from before releases; it tells `released` of each release it is sent.
#[derive(Clone)]
struct Unreleasing {
    source: Loopback,
    unknown: Unknown,
    released: UnboundedSender<()>,
}

impl Exchange for Unreleasing {
    type Error = Outage;

    async fn exchange(&self, request: Request) -> Result<Response, Outage> {
        let release = matches!(request, Request::Release { .. });
        if !release {
            let Ok(response) = self.source.exchange(request).await;
            return Ok(response);
        }
        let _ = self.released.unbounded_send(());
        match self.unknown {
            Unknown::NamesNoHold | Unknown::Refuses => Ok(Response::Refused(abi::Refusal::new(
                abi::reason::PROTOCOL,
                "a request this source cannot read",
            ))),
            Unknown::Fails => Err(Outage(Failure::Definite)),
            Unknown::Hangs => futures::future::pending().await,
        }
    }

    async fn hold(&self, past: Option<u64>) -> Result<statesync::Held, Outage> {
        let Ok(held) = self.source.hold(past).await;
        let names_its_hold = !matches!(self.unknown, Unknown::NamesNoHold);
        let hold = held.hold.filter(|_| names_its_hold);
        Ok(statesync::Held { hold, ..held })
    }

    async fn trusted(&self) -> Result<Followed, Outage> {
        let Ok(followed) = self.source.trusted().await;
        Ok(followed)
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Outage>> + Send {
        self.source
            .stream_blobs(ids)
            .map(|read| -> Result<Option<Vec<u8>>, Outage> {
                let Ok(framed) = read;
                Ok(framed)
            })
    }
}

async fn joined_from_unreleasing(context: &Ctx, unknown: Unknown) -> UnboundedReceiver<()> {
    let network = found(context).await;
    let (released, heard) = unbounded();
    let unreleasing = Unreleasing {
        source: network.exchange(),
        unknown,
        released,
    };
    let dir = fixture_wasm::home();
    let joined = join(
        context.child("joiner"),
        "joiner",
        dir.path(),
        NETWORK.to_vec(),
        PAUSE,
        unreleasing.clone(),
    )
    .await
    .unwrap();
    let source = network.source.node.lock().await;
    assert_eq!(joined.node.tip().unwrap(), source.tip().unwrap());
    assert_eq!(
        joined.node.host().root().unwrap(),
        source.host().root().unwrap()
    );
    drop(unreleasing);
    heard
}

#[test]
fn a_join_from_a_source_that_names_no_hold_sends_no_release_and_adopts_its_head() {
    deterministic::Runner::default().start(|context| async move {
        let mut heard = joined_from_unreleasing(&context, Unknown::NamesNoHold).await;
        assert_eq!(heard.next().await, None, "the join sent no release");
    });
}

#[test]
fn a_join_from_a_source_that_refuses_its_releases_goes_on_and_adopts_its_head() {
    deterministic::Runner::default().start(|context| async move {
        let mut heard = joined_from_unreleasing(&context, Unknown::Refuses).await;
        let asked = heard.next().await;
        assert_eq!(asked, Some(()), "the join asked to release what it synced");
    });
}

#[test]
fn a_join_from_a_source_that_never_answers_its_releases_goes_on_and_adopts_its_head() {
    deterministic::Runner::default().start(|context| async move {
        let mut heard = joined_from_unreleasing(&context, Unknown::Hangs).await;
        let asked = heard.next().await;
        assert_eq!(asked, Some(()), "the join asked to release what it synced");
    });
}

#[test]
fn a_join_from_a_source_that_fails_its_releases_goes_on_and_adopts_its_head() {
    deterministic::Runner::default().start(|context| async move {
        let mut heard = joined_from_unreleasing(&context, Unknown::Fails).await;
        let asked = heard.next().await;
        assert_eq!(asked, Some(()), "the join asked to release what it synced");
    });
}

fn part(body: &[u8]) -> BlobId {
    blob::id_of(abi::HashKind::Sha256, &blob::frame("part", body).unwrap()).unwrap()
}

#[test]
fn a_release_that_lands_while_a_join_holds_its_head_leaves_the_join_on_that_head() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let parts = vec![put_part(b"released"), put_part(b"kept")];
        network.advance(vec![frame(&key(11), parts)]).await;
        let first = network.advance(churn(CHURN_ROUNDS)).await;
        let release = vec![Step::Op(HostOp::BlobRelease(part(b"released")))];
        let holding = pruning_source(&network, Hold::Held, vec![frame(&key(11), release)]);

        let dir = fixture_wasm::home();
        let mut joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            Silent(holding.clone()),
        )
        .await
        .unwrap();

        assert_eq!(holding.stale.load(Ordering::SeqCst), 0);
        assert_eq!(holding.heads.load(Ordering::SeqCst), 1);
        assert_eq!(joined.node.tip().unwrap(), first);
        let now = joined.node.now();
        let named = joined
            .node
            .host()
            .readable(&part(b"released"), now)
            .await
            .unwrap();
        assert!(named, "the held head names the part released after it");
        let mut missing = joined.node.host().missing_blobs().unwrap();
        missing.sort();
        let mut parts = vec![part(b"released"), part(b"kept")];
        parts.sort();
        assert_eq!(missing, parts, "the join fetched only the programs' code");

        let mut filling = Installing {
            node: &mut joined.node,
            catching_up: None,
            installed: Vec::new(),
        };
        let unserved = statesync::fill(
            context.child("fill"),
            PAUSE,
            network.exchange(),
            missing,
            &mut filling,
        )
        .await
        .unwrap();
        assert_eq!(unserved, vec![part(b"released")]);
        assert_eq!(filling.installed, vec![part(b"kept")]);
        assert!(!joined.node.host().blobs().has(&part(b"released")).unwrap());
    });
}

async fn answered(network: &Network, answers: statesync::AnswerBounds) -> (Vec<state::Op>, u64) {
    let node = network.source.node.lock().await;
    let published = statesync::Published::of(&node, None).unwrap();
    drop(node);
    let target = published.serving("probe").unwrap().target.clone();
    let start = target.range.start();
    let size = target.range.end();
    let wanted = *size - *start;
    let max_ops = std::num::NonZeroU64::new(wanted).unwrap();
    let request = state::SyncRequest::Operations {
        size,
        start,
        max_ops,
    };
    let request = Request::Sync {
        program: "probe".to_string(),
        request: request.encode().to_vec(),
    };
    let served = serve(&published, &network.source.holds, request, answers).await;
    let statesync::Served::Answered(Response::Sync(bytes)) = served else {
        panic!("a sync of probe is answered");
    };
    let max_ops = max_ops.get() as usize;
    let response = state::SyncResponse::decode_cfg(bytes, &max_ops).unwrap();
    let state::SyncResponse::Operations { operations, .. } = response else {
        panic!("a request for operations is answered with operations");
    };
    (operations, wanted)
}

fn bounded_steps() -> Vec<Step> {
    (0..8)
        .map(|i| set(format!("bounded-{i}").as_bytes(), b"1"))
        .collect()
}

#[test]
fn a_sync_answer_ends_with_the_operation_that_reaches_its_byte_bound_and_holds_one_at_least() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let alice = key(11);
        network.advance(vec![frame(&alice, bounded_steps())]).await;

        let (whole, wanted) = answered(&network, statesync::AnswerBounds::default()).await;
        assert!(wanted > 1, "probe has {wanted} operations to sync");
        assert_eq!(whole.len() as u64, wanted);

        let one = whole[0].encode_size();
        let one_operation = statesync::AnswerBounds { bytes: one };
        assert_eq!(answered(&network, one_operation).await.0, whole[..1]);
        let crossed_by_the_second = statesync::AnswerBounds { bytes: one + 1 };
        assert_eq!(
            answered(&network, crossed_by_the_second).await.0,
            whole[..2]
        );
        let no_bytes = statesync::AnswerBounds { bytes: 0 };
        assert_eq!(answered(&network, no_bytes).await.0, whole[..1]);
    });
}

/// Keeps the sync answers its source gives and hands each on as `handed_on` leaves it.
#[derive(Clone)]
struct Noting {
    source: Loopback,
    answers: Arc<Mutex<Vec<Response>>>,
    handed_on: fn(Response) -> Response,
}

impl Noting {
    fn of(source: Loopback, handed_on: fn(Response) -> Response) -> Noting {
        Noting {
            source,
            answers: Arc::default(),
            handed_on,
        }
    }

    async fn joined(&self, context: &Ctx, name: &'static str) -> statesync::Result<abi::Root> {
        let dir = fixture_wasm::home();
        let (network, exchange) = (NETWORK.to_vec(), self.clone());
        let context = context.child(name);
        let joined = join(context, name, dir.path(), network, PAUSE, exchange).await?;
        Ok(joined.node.host().root().unwrap())
    }
}

impl Exchange for Noting {
    type Error = Infallible;

    async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
        let response = self.source.exchange(request).await?;
        if let Response::Sync(_) | Response::SyncZstd(_) = &response {
            self.answers.lock().unwrap().push(response.clone());
            return Ok((self.handed_on)(response));
        }
        Ok(response)
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        self.source.trusted().await
    }

    async fn hold(&self, past: Option<u64>) -> Result<statesync::Held, Infallible> {
        self.source.hold(past).await
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        self.source.stream_blobs(ids)
    }
}

#[test]
fn a_join_adopts_one_state_from_a_source_that_packs_its_answers_and_from_one_built_before_that() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network.advance(churn(0)).await;
        let root = network.root().await;
        let packing = Noting::of(network.exchange(), std::convert::identity);
        let older = Noting::of(network.exchange_in(Form::Plain), std::convert::identity);
        assert_eq!(packing.joined(&context, "packed").await.unwrap(), root);
        assert_eq!(older.joined(&context, "plain").await.unwrap(), root);

        let bytes = |answers: &[Response], packed: bool| {
            let of = |answer: &Response| match answer {
                Response::SyncZstd(frame) if packed => frame.len(),
                Response::Sync(plain) if !packed => plain.len(),
                other => panic!("answered {other:?}"),
            };
            answers.iter().map(of).sum::<usize>()
        };
        let packed = bytes(&packing.answers.lock().unwrap(), true);
        let plain = bytes(&older.answers.lock().unwrap(), false);
        assert!(packed < plain, "{packed} bytes packed and {plain} plain");
    });
}

#[test]
fn a_packed_answer_that_does_not_unpack_ends_the_join() {
    deterministic::Runner::default().start(|context| async move {
        let network = found(&context).await;
        let cut_short = Noting::of(network.exchange(), |answer| match answer {
            Response::SyncZstd(frame) => Response::SyncZstd(frame[..frame.len() / 2].to_vec()),
            other => panic!("answered {other:?}"),
        });
        let ended = cut_short.joined(&context, "joiner").await.unwrap_err();
        assert!(matches!(ended, Error::Unpacked(_)), "{ended:?}");
    });
}

async fn rules_page(network: &Network, at: u64, bound: usize) -> (Vec<u8>, Option<u64>) {
    let node = network.source.node.lock().await;
    let published = statesync::Published::of(&node, None).unwrap();
    drop(node);
    let bounds = statesync::AnswerBounds { bytes: bound };
    let served = serve(
        &published,
        &network.source.holds,
        Request::Rules { at },
        bounds,
    )
    .await;
    let statesync::Served::Answered(Response::Rules { bytes, next, .. }) = served else {
        panic!("a rules ask is answered with the protocol record");
    };
    (bytes, next)
}

#[test]
fn a_rules_answer_holds_one_byte_at_least_and_names_where_the_rest_begins() {
    deterministic::Runner::default().start(|context| async move {
        let network = found(&context).await;
        let (whole, end) = rules_page(&network, 0, usize::MAX).await;
        assert!(whole.len() > 1, "the record has {} bytes", whole.len());
        assert_eq!(end, None);
        assert_eq!(
            rules_page(&network, 0, 0).await,
            (whole[..1].to_vec(), Some(1))
        );
        let last = whole.len() as u64 - 1;
        assert_eq!(
            rules_page(&network, last, 0).await,
            (whole[whole.len() - 1..].to_vec(), None)
        );
    });
}

#[test]
fn a_join_from_a_source_answering_one_operation_at_a_time_asks_again_from_where_each_ended_and_adopts_its_state()
 {
    deterministic::Runner::default().start(|context| async move {
        let one_at_a_time = statesync::AnswerBounds { bytes: 0 };
        let mut network = found_answering_as(&context, "source", one_at_a_time).await;
        let alice = key(11);
        let tip = network.advance(vec![frame(&alice, bounded_steps())]).await;
        let asked = Arc::new(AtomicUsize::new(0));
        let dir = fixture_wasm::home();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.counting(&asked, usize::MAX),
        )
        .await
        .unwrap();
        assert_eq!(joined.node.tip().unwrap(), tip);
        assert_eq!(joined.node.host().root().unwrap(), network.root().await);
        let (_, wanted) = answered(&network, statesync::AnswerBounds::default()).await;
        let asked = asked.load(Ordering::SeqCst) as u64;
        assert_eq!(asked, wanted, "probe is asked once for each operation");
    });
}

#[test]
fn a_joiner_keeps_the_protocol_record_its_source_runs_on() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network
            .advance(vec![frame(&key(11), vec![set(b"a", b"1")])])
            .await;
        let dir = fixture_wasm::home();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.exchange(),
        )
        .await
        .unwrap();
        let source = network.source.node.lock().await;
        assert_eq!(joined.node.recovery(), source.recovery());
        assert_eq!(
            &host::protocol::Recovery::read(dir.path()).unwrap(),
            source.recovery()
        );
    });
}

#[test]
fn a_joiner_whose_directory_keeps_another_ledgers_protocol_record_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network
            .advance(vec![frame(&key(11), vec![set(b"a", b"1")])])
            .await;
        let mut other = genesis(&network.members);
        other.time += 1;
        let block = Block::founded(&other.network, other.time, &other.beginning());
        let dir = fixture_wasm::home();
        host::protocol::Recovery::founding(&other, block.digest().0)
            .unwrap()
            .install(dir.path())
            .unwrap();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.exchange(),
        )
        .await;
        assert!(joined.is_err(), "another ledger's record opened this one");
    });
}

#[test]
fn the_protocol_record_pages_by_cursor_to_the_bytes_its_hash_names() {
    deterministic::Runner::default().start(|context| async move {
        let network = found(&context).await;
        let node = network.source.node.lock().await;
        let published = statesync::Published::of(&node, None).unwrap();
        let holds = statesync::Holds::default();
        let bounds = statesync::AnswerBounds { bytes: 16 };
        let mut read = Vec::new();
        let mut hashes = std::collections::BTreeSet::new();
        let mut at = Some(0);
        while let Some(cursor) = at {
            let served = serve(&published, &holds, Request::Rules { at: cursor }, bounds).await;
            let statesync::Served::Answered(Response::Rules { hash, bytes, next }) = served else {
                panic!("the source answered no protocol record");
            };
            assert!(bytes.len() <= 16);
            read.extend_from_slice(&bytes);
            hashes.insert(hash);
            at = next;
        }
        assert_eq!(read, abi::encode(node.recovery()));
        assert_eq!(hashes.len(), 1);
    });
}

struct Read {
    dir: fixture_wasm::Home,
    node: Node<Ctx>,
    before: statesync::Published<Ctx>,
}

impl Read {
    async fn joined(context: &Ctx, network: &mut Network) -> Read {
        network
            .advance(vec![frame(&key(11), vec![set(b"moving", b"0")])])
            .await;
        let dir = fixture_wasm::home();
        let joining = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            network.exchange(),
        );
        let node = joining.await.unwrap().node;
        let before = statesync::Published::of(&node, None).unwrap();
        for value in 1..4u8 {
            let step = set(b"moving", &[value]);
            network.advance(vec![frame(&key(11), vec![step])]).await;
        }
        Read { dir, node, before }
    }

    async fn first_ops(&self) -> BTreeMap<String, Vec<state::Op>> {
        let node = self.node.host().store();
        let mut read = BTreeMap::new();
        for program in node.programs() {
            let serving = self.before.serving(program).unwrap();
            let start = *serving.target.range.start();
            let ops = serving.ops(start, std::num::NonZeroU64::MAX).await.unwrap();
            read.insert(program.clone(), ops);
        }
        read
    }

    async fn readopts(mut self, context: &Ctx, network: &Network, exchange: impl Exchange) {
        let read = self.first_ops().await;
        self.readopt(context, exchange).await;
        self.stands_where_the_source_does(context, network, read)
            .await;
    }

    async fn readopt(&mut self, context: &Ctx, exchange: impl Exchange) {
        let past = self.node.tip().unwrap().height;
        let ahead = statesync::ahead(context.child("ahead"), PAUSE, exchange.clone(), past);
        let ahead = ahead.await.unwrap();
        self.readopt_at(context, exchange, ahead).await;
    }

    async fn readopt_at(&mut self, context: &Ctx, exchange: impl Exchange, ahead: Ahead) {
        let recovery = self.node.recovery().clone();
        let (parts, adoption) = self.node.release().await.unwrap();
        let readopting = statesync::readopt(
            context.child("readopted"),
            "joiner",
            parts,
            adoption,
            NETWORK.to_vec(),
            PAUSE,
            exchange,
            ahead,
            recovery,
        );
        self.node = readopting.await.unwrap().node;
    }

    async fn stands_where_the_source_does(
        self,
        context: &Ctx,
        network: &Network,
        read: BTreeMap<String, Vec<state::Op>>,
    ) {
        let source = network.source.node.lock().await;
        let root = source.host().root().unwrap();
        assert_eq!(self.node.tip().unwrap(), source.tip().unwrap());
        assert_eq!(self.node.host().root().unwrap(), root);
        assert_eq!(self.first_ops().await, read);
        let Read { dir, node, before } = self;
        drop((node, before));
        let reopened = Node::open(context.child("reopened"), "joiner", dir.path(), TIME);
        assert_eq!(reopened.await.unwrap().host().root().unwrap(), root);
    }
}

#[test]
fn a_node_readopts_the_state_while_a_reader_holds_what_it_published_before() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let read = Read::joined(&context, &mut network).await;
        let exchange = network.exchange();
        read.readopts(&context, &network, exchange).await;
    });
}

#[test]
fn a_node_takes_the_very_head_that_was_held_for_it_though_the_source_went_on() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let mut read = Read::joined(&context, &mut network).await;
        let past = read.node.tip().unwrap().height;
        let exchange = network.exchange();
        let ahead = statesync::ahead(context.child("ahead"), PAUSE, exchange.clone(), past);
        let ahead = ahead.await.unwrap();
        let held = ahead.height();
        let since = vec![set(b"moving", b"since")];
        network.advance(vec![frame(&key(11), since)]).await;
        read.readopt_at(&context, exchange, ahead).await;
        assert_eq!(read.node.tip().unwrap().height, held);
    });
}

#[test]
fn a_view_of_the_state_before_a_readopted_one_never_lists_what_the_new_one_lacks() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let mut read = Read::joined(&context, &mut network).await;
        let put = vec![put_part(b"put since")];
        network.advance(vec![frame(&key(11), put)]).await;
        let before = read.node.host().snapshot().unwrap();
        read.readopt(&context, network.exchange()).await;

        let asked = before.source().missing_blobs();
        let replaced = matches!(&asked, Err(host::Error::Blobs(blob::Error::Replaced)));
        assert!(replaced, "{asked:?}");
        let missing = read.node.host().missing_blobs().unwrap();
        assert_eq!(missing, [part(b"put since")]);
    });
}

#[test]
fn a_read_node_readopts_the_state_again_when_the_sources_hold_ends() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let read = Read::joined(&context, &mut network).await;
        let unholding = unholding(&network, 2);
        let exchange = unholding.clone();
        read.readopts(&context, &network, exchange).await;
        assert_eq!(unholding.holds.load(Ordering::SeqCst), 3);
    });
}

/// A source that holds nothing for whoever asks, and counts the operations it answered.
#[derive(Clone)]
struct Unheld {
    source: Loopback,
    answered: Arc<AtomicUsize>,
}

impl Exchange for Unheld {
    type Error = Infallible;

    async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
        let response = self.source.exchange(request).await?;
        if let Response::Sync(bytes) = &response {
            let answer = state::SyncResponse::decode_cfg(bytes.clone(), &usize::MAX).unwrap();
            if let state::SyncResponse::Operations { operations, .. } = answer {
                self.answered.fetch_add(operations.len(), Ordering::SeqCst);
            }
        }
        Ok(response)
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        self.source.trusted().await
    }

    async fn hold(&self, _: Option<u64>) -> Result<statesync::Held, Infallible> {
        Ok(statesync::Held::unheld(self.exchange(Request::Head).await?))
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        self.source.stream_blobs(ids)
    }
}

#[test]
fn a_node_its_source_holds_nothing_for_takes_over_only_what_changed_since_until_it_follows() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network.advance(churn(0)).await;
        let unheld = Unheld {
            source: network.exchange_in(Form::Plain),
            answered: Arc::default(),
        };
        let dir = fixture_wasm::home();
        let joining = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            unheld.clone(),
        );
        let mut node = joining.await.unwrap().node;
        let whole = unheld.answered.swap(0, Ordering::SeqCst);
        for value in 1..4u8 {
            let past = node.tip().unwrap().height;
            let step = set(b"moving", &[value]);
            network.advance(vec![frame(&key(11), vec![step])]).await;
            let ahead = statesync::ahead(context.child("ahead"), PAUSE, unheld.clone(), past);
            let ahead = ahead.await.unwrap();
            let recovery = node.recovery().clone();
            let (parts, adoption) = node.release().await.unwrap();
            let readopting = statesync::readopt(
                context.child("readopted"),
                "joiner",
                parts,
                adoption,
                NETWORK.to_vec(),
                PAUSE,
                unheld.clone(),
                ahead,
                recovery,
            );
            node = readopting.await.unwrap().node;
            let changed = unheld.answered.swap(0, Ordering::SeqCst);
            assert!(
                changed < whole,
                "a takeover was answered {changed} operations and the join {whole}"
            );
        }
        let step = set(b"moving", b"followed");
        network.advance(vec![frame(&key(11), vec![step])]).await;
        caught_up(&mut node, &network.source).await;
        assert_eq!(node.host().root().unwrap(), network.root().await);
    });
}

#[test]
fn a_read_node_readopts_the_state_at_a_later_head_when_the_source_prunes_past_the_first() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let read = Read::joined(&context, &mut network).await;
        let pruning = pruning_source(&network, Hold::Unheld, Vec::new());
        read.readopts(&context, &network, pruning.clone()).await;
        assert!(pruning.stale.load(Ordering::SeqCst) >= 1);
    });
}
