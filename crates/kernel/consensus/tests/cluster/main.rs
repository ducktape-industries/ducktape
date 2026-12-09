use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use abi::{HostOp, Root, kernel::validators, role};

use commonware_cryptography::{Digestible as _, Signer as _, ed25519};
use commonware_p2p::simulated::{self, Link, Oracle};
use commonware_runtime::{
    Handle, Quota, Runner as _, Spawner as _, Supervisor as _, deterministic,
};
use commonware_utils::Acknowledgement as _;
use commonware_utils::acknowledgement::Exact;
use commonware_utils::vec::NonEmptyVec;
use commonware_utils::{NZU32, NZUsize};
use consensus::{
    Ancestry, Anchor, Chain, EngineMux, Marshal, Membership, Network, Roster, SimMesh, Standing,
    Transport,
};
use fixture_probe::Step;
use fixture_wasm::{ACCESS, AWAITS, BLOBS, HALO, IDENTITY, PROBE, PROGRAMS, RELAY, VALSET};
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use halo_contract as halo;
use host::{Founding, Genesis, Layer, Limits, Tip};
use node::{
    BLOCK_BYTES, Block, Frame, MESSAGE_BYTES, Mempool, Node, Preconfirm, Sequenced, Settled, Source,
};

mod epochs;
mod restart;

const NETWORK: &[u8] = b"cluster";
const TIME: u64 = 0;
const BLOCK_TIME_MS: u64 = 1_000;

const LABELS: [&str; 5] = ["v0", "v1", "v2", "v3", "v4"];

type Ctx = deterministic::Context;
type Shared = Arc<futures::lock::Mutex<Node<Ctx>>>;
type Pool = Arc<futures::lock::Mutex<Mempool<Ctx>>>;
type Roots = Arc<Mutex<BTreeMap<u64, Root>>>;
type Skewed = Arc<AtomicBool>;
type Carried = Arc<Mutex<BTreeMap<u64, Vec<Vec<u8>>>>>;
type Stalls = Arc<Mutex<Option<Stall>>>;
type Tampering = Arc<Mutex<Option<Tamper>>>;
type Delivery = (Arc<Block>, Exact);
type Seating = Membership<
    Ctx,
    simulated::Sender<ed25519::PublicKey, Ctx>,
    simulated::Receiver<ed25519::PublicKey>,
    simulated::Control<ed25519::PublicKey, Ctx>,
    Participant,
>;

fn network(epoch_length: u64) -> Network {
    Network {
        epoch_length,
        cadence: consensus::Cadence::new(
            Duration::from_millis(BLOCK_TIME_MS),
            consensus::Timeouts::default(),
        )
        .unwrap(),
    }
}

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

fn valset(key: &ed25519::PrivateKey, op: &fixture_valset::Op) -> Vec<u8> {
    Frame::sign(key, NETWORK, origin(), None, "valset", abi::encode(op)).encode()
}

fn enroll(key: &ed25519::PrivateKey) -> Vec<u8> {
    let enroll = fixture_valset::Op::Enroll {
        address: member(key).address,
        halo: member(key).halo,
        invite: None,
    };
    valset(key, &enroll)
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

fn genesis(members: &[validators::Member], epoch_length: u64) -> Genesis {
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
                params: abi::encode(&halo::Genesis {
                    lanes: Vec::new(),
                    codes: Vec::new(),
                }),
            },
            Founding {
                program: "access".into(),
                roles: roles_of("access"),
                code: ACCESS.to_vec(),
                params: Vec::new(),
            },
        ],
        views: Vec::new(),
        hooks: Vec::new(),
        limits: Limits::default(),
        epoch_length,
        time: TIME,
        member_cap: 16,
        namespaces: Vec::new(),
        queries: abi::kernel::validators::QueryPolicy::Signed,
    }
}

fn set(key: &[u8], value: &[u8]) -> Step {
    Step::Op(HostOp::Set {
        key: key.to_vec(),
        value: value.to_vec(),
    })
}

fn origin() -> Tip {
    Block::genesis(NETWORK, TIME).tip()
}

fn frame(key: &ed25519::PrivateKey, steps: Vec<Step>) -> Vec<u8> {
    Frame::sign(key, NETWORK, origin(), None, "probe", abi::encode(&steps)).encode()
}

fn link() -> Link {
    Link {
        latency: Duration::from_millis(10),
        jitter: Duration::from_millis(1),
        success_rate: commonware_utils::probability!(1.0),
    }
}

async fn mesh(context: &Ctx, keys: &[ed25519::PrivateKey]) -> Oracle<ed25519::PublicKey, Ctx> {
    mesh_over(context, keys, link()).await
}

async fn mesh_over(
    context: &Ctx,
    keys: &[ed25519::PrivateKey],
    link: Link,
) -> Oracle<ed25519::PublicKey, Ctx> {
    mesh_carrying(context, keys, link, 1 << 20).await
}

async fn mesh_carrying(
    context: &Ctx,
    keys: &[ed25519::PrivateKey],
    link: Link,
    max_size: u32,
) -> Oracle<ed25519::PublicKey, Ctx> {
    let peers: Vec<ed25519::PublicKey> = keys.iter().map(|k| k.public_key()).collect();
    let (network, oracle) = simulated::Network::new_with_peers(
        context.child("network"),
        simulated::Config {
            max_size,
            disconnect_on_block: true,
            max_peers_per_set: NZUsize!(16),
            tracked_peer_sets: NZUsize!(1),
        },
        peers.clone(),
    )
    .await;
    network.start();
    for a in &peers {
        for b in &peers {
            if a != b {
                oracle
                    .add_link(a.clone(), b.clone(), link.clone())
                    .await
                    .unwrap();
            }
        }
    }
    oracle
}

async fn sever(
    oracle: &Oracle<ed25519::PublicKey, Ctx>,
    isolated: &ed25519::PublicKey,
    others: &[ed25519::PublicKey],
) {
    for other in others {
        if other == isolated {
            continue;
        }
        oracle
            .remove_link(isolated.clone(), other.clone())
            .await
            .unwrap();
        oracle
            .remove_link(other.clone(), isolated.clone())
            .await
            .unwrap();
    }
}

async fn heal(
    oracle: &Oracle<ed25519::PublicKey, Ctx>,
    isolated: &ed25519::PublicKey,
    others: &[ed25519::PublicKey],
) {
    for other in others {
        if other == isolated {
            continue;
        }
        oracle
            .add_link(isolated.clone(), other.clone(), link())
            .await
            .unwrap();
        oracle
            .add_link(other.clone(), isolated.clone(), link())
            .await
            .unwrap();
    }
}

#[derive(Clone)]
struct Participant {
    pool: Pool,
    inbox: mpsc::UnboundedSender<Delivery>,
    proposed: mpsc::UnboundedSender<u64>,
    tamper: Tampering,
    tampered: mpsc::UnboundedSender<u64>,
}

impl Chain for Participant {
    async fn propose(
        &mut self,
        parent: Arc<Block>,
        ancestors: impl Ancestry<Block>,
        time: u64,
    ) -> Option<Block> {
        let applied = self.pool.lock().await.applied().height;
        let unapplied = consensus::unapplied(parent.clone(), ancestors, applied).await;
        let mut block =
            self.pool
                .lock()
                .await
                .build(parent.tip(), unapplied.iter().map(AsRef::as_ref), time);
        let tamper = *self.tamper.lock().unwrap();
        if let Some(tamper) = tamper
            && tamper.apply(&mut block, &parent)
        {
            let _ = self.tampered.unbounded_send(block.height);
        }
        let _ = self.proposed.unbounded_send(block.height);
        Some(block)
    }

    fn deliver(&mut self, block: Arc<Block>, ack: Exact) {
        let _ = self.inbox.unbounded_send((block, ack));
    }

    fn seal(&mut self, block: &mut Block, settled: Settled) {
        let tamper = *self.tamper.lock().unwrap();
        let unsealed = tamper.is_some_and(|tamper| tamper.unseals(block.height));
        if unsealed {
            let _ = self.tampered.unbounded_send(block.height);
            return;
        }
        block.settle(settled);
    }
}

#[derive(Clone, Copy)]
enum Tamper {
    Backdate,
    Oversize,
    Unseal { from: u64 },
}

impl Tamper {
    fn apply(self, block: &mut Block, parent: &Block) -> bool {
        match self {
            Tamper::Backdate if parent.time > 0 => block.time = parent.time - 1,
            Tamper::Backdate => return false,
            Tamper::Oversize => block.frames.push(vec![0; BLOCK_BYTES].into()),
            Tamper::Unseal { .. } => return false,
        }
        true
    }

    fn unseals(self, height: u64) -> bool {
        match self {
            Tamper::Unseal { from } => height >= from,
            Tamper::Backdate | Tamper::Oversize => false,
        }
    }
}

struct Stall {
    height: u64,
    holding: oneshot::Sender<()>,
    release: oneshot::Receiver<()>,
}

impl Stall {
    async fn hold(self) -> bool {
        let _ = self.holding.send(());
        self.release.await.is_ok()
    }
}

struct Peer {
    key: ed25519::PrivateKey,
    node: Shared,
    pool: Pool,
    roster: Roster,
    marshal: Marshal,
    heights: mpsc::UnboundedReceiver<u64>,
    proposed: mpsc::UnboundedReceiver<u64>,
    stalls: Stalls,
    tamper: Tampering,
    tampered: mpsc::UnboundedReceiver<u64>,
    roots: Roots,
    skewed: Skewed,
    carried: Carried,
    pump: Handle<()>,
    _dir: tempfile::TempDir,
}

impl Peer {
    async fn spawn(
        context: Ctx,
        name: &'static str,
        oracle: &Oracle<ed25519::PublicKey, Ctx>,
        key: ed25519::PrivateKey,
        members: &[validators::Member],
        network: Network,
    ) -> Peer {
        let dir = tempfile::tempdir().unwrap();
        let (node, genesis_block, _) = Node::found(
            context.child("node"),
            name,
            dir.path(),
            genesis(members, network.epoch_length),
        )
        .await
        .unwrap();
        let seated = node.epoch_validators(0).unwrap().unwrap();
        let founded = node.host().root().unwrap();
        let mempool = Mempool::new(
            context.child("pool"),
            node.verified(),
            node.snapshot().unwrap(),
        )
        .unwrap();
        let pool: Pool = Arc::new(futures::lock::Mutex::new(mempool));
        let node: Shared = Arc::new(futures::lock::Mutex::new(node));
        let roster = Roster::new(NETWORK.to_vec(), Some(key.clone()));
        let mesh = SimMesh::new(
            oracle.clone(),
            key.public_key(),
            Quota::per_second(NZU32!(1024)),
        );
        let (inbox, deliveries) = mpsc::unbounded();
        let (applied, heights) = mpsc::unbounded();
        let (proposals, proposed) = mpsc::unbounded();
        let (tampering, tampered) = mpsc::unbounded();
        let stalls: Stalls = Arc::default();
        let tamper: Tampering = Arc::default();
        let roots: Roots = Arc::default();
        let skewed: Skewed = Arc::default();
        let carried: Carried = Arc::default();
        let chain = Participant {
            pool: pool.clone(),
            inbox,
            proposed: proposals,
            tamper: tamper.clone(),
            tampered: tampering,
        };
        let marshal = Marshal::start(
            context.child("marshal"),
            name,
            &network,
            roster.clone(),
            Anchor::Genesis(genesis_block.clone()),
            Transport {
                me: key.public_key(),
                provider: mesh.provider(),
                blocker: mesh.blocker(),
                lanes: mesh.marshal_lanes().await,
            },
            chain.clone(),
        )
        .await
        .unwrap();
        let mux = EngineMux::start(
            context.child("lanes"),
            mesh.engine_channels().await,
            mesh.blocker(),
        );
        let mut membership = Membership::new(
            context.child("membership"),
            name.to_owned(),
            network.clone(),
            roster.clone(),
            mux,
            &marshal,
            chain,
        );
        let standing = membership
            .seat(genesis_block.tip(), founded, &seated)
            .await
            .unwrap();
        assert_eq!(standing == Standing::Validator, roster.participates(0));
        let pump = context.child("pump").spawn({
            let pump = Pump {
                node: node.clone(),
                pool: pool.clone(),
                applied,
                stalls: stalls.clone(),
                roots: roots.clone(),
                skewed: skewed.clone(),
                carried: carried.clone(),
                network: network.clone(),
            };
            move |_| pump.run(membership, deliveries)
        });
        Peer {
            key,
            node,
            pool,
            roster,
            marshal,
            heights,
            proposed,
            stalls,
            tamper,
            tampered,
            roots,
            skewed,
            carried,
            pump,
            _dir: dir,
        }
    }

    fn stall_at(&self, height: u64) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (holding, held) = oneshot::channel();
        let (release, released) = oneshot::channel();
        let stall = Stall {
            height,
            holding,
            release: released,
        };
        *self.stalls.lock().unwrap() = Some(stall);
        (held, release)
    }

    async fn proposes_at_least(&mut self, target: u64) {
        loop {
            let height = self.proposed.next().await.expect("consensus lives");
            if height >= target {
                return;
            }
        }
    }

    fn me(&self) -> ed25519::PublicKey {
        self.key.public_key()
    }

    fn skew_root(&self) {
        self.skewed.store(true, Ordering::Relaxed);
    }

    async fn proposes_an_opening(&mut self, network: &Network) -> u64 {
        loop {
            let height = self.proposed.next().await.expect("consensus lives");
            let opens = height % network.epoch_length == 0;
            if opens {
                return height;
            }
        }
    }

    fn tamper(&self, tamper: Tamper) {
        *self.tamper.lock().unwrap() = Some(tamper);
    }

    async fn tampered(&mut self) -> u64 {
        self.tampered.next().await.expect("consensus lives")
    }

    async fn reached(&mut self, target: u64) -> u64 {
        loop {
            let height = self.heights.next().await.expect("the pump lives");
            if height >= target {
                return height;
            }
        }
    }

    fn root_at(&self, height: u64) -> Root {
        self.roots.lock().unwrap()[&height]
    }

    fn carried(&self) -> Vec<Vec<u8>> {
        self.carried
            .lock()
            .unwrap()
            .values()
            .flatten()
            .cloned()
            .collect()
    }

    async fn submit(&self, frame: Vec<u8>) {
        let taken = self
            .pool
            .lock()
            .await
            .submit(frame, Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap();
        let receipt = taken
            .prediction()
            .expect("a preconfirmed frame is predicted");
        assert!(
            matches!(receipt.outcome, abi::Outcome::Applied { .. }),
            "{receipt:?}"
        );
    }

    async fn confirmed(&self, program: &str, key: &[u8]) -> Option<Vec<u8>> {
        self.node
            .lock()
            .await
            .view(Layer::Confirmed)
            .get(program, key)
            .unwrap()
    }
}

struct Pump {
    node: Shared,
    pool: Pool,
    applied: mpsc::UnboundedSender<u64>,
    stalls: Stalls,
    roots: Roots,
    skewed: Skewed,
    carried: Carried,
    network: Network,
}

impl Pump {
    fn skew(&self, root: Root) -> Root {
        let skewed = self.skewed.load(Ordering::Relaxed);
        if !skewed {
            return root;
        }
        let mut bytes = root.0;
        bytes[0] ^= 1;
        Root(bytes)
    }

    async fn run(self, mut membership: Seating, mut deliveries: mpsc::UnboundedReceiver<Delivery>) {
        while let Some((block, ack)) = deliveries.next().await {
            let mut node = self.node.lock().await;
            let stall = self
                .stalls
                .lock()
                .unwrap()
                .take_if(|stall| stall.height == block.height);
            if let Some(stall) = stall {
                let released = stall.hold().await;
                if !released {
                    drop(node);
                    membership.stop().await;
                    return;
                }
            }
            let sequenced = node.apply(&block).await.unwrap();
            let mut pool = self.pool.lock().await;
            pool.rebase(node.snapshot().unwrap()).unwrap();
            while pool.replaying() {
                pool.replay().await.unwrap();
            }
            drop(pool);
            let replayed = matches!(sequenced, Sequenced::Replayed);
            if let Sequenced::Applied {
                applied: outcome, ..
            } = sequenced
            {
                self.roots
                    .lock()
                    .unwrap()
                    .insert(block.height, outcome.root);
                self.carried.lock().unwrap().insert(
                    block.height,
                    block.frames.iter().map(|frame| frame.to_vec()).collect(),
                );
            }
            let opens_an_epoch = !replayed && self.network.closes_an_epoch(block.height);
            let seating = if opens_an_epoch {
                let epoch = self.network.epoch_after(block.height);
                let validators = node
                    .epoch_validators(epoch)
                    .unwrap()
                    .expect("the boundary records the epoch");
                let root = self.skew(node.host().root().unwrap());
                Some((epoch, validators, root))
            } else {
                None
            };
            drop(node);
            if let Some((_, validators, root)) = seating {
                membership
                    .seat(block.tip(), root, &validators)
                    .await
                    .unwrap();
            }
            ack.acknowledge();
            let _ = self.applied.unbounded_send(block.height);
        }
    }
}

fn runner() -> deterministic::Runner {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
    deterministic::Runner::timed(Duration::from_secs(600))
}

async fn validators(
    context: &Ctx,
    oracle: &Oracle<ed25519::PublicKey, Ctx>,
    keys: &[ed25519::PrivateKey],
    members: &[validators::Member],
    network: &Network,
) -> Vec<Peer> {
    let mut peers = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        peers.push(
            Peer::spawn(
                context.child(LABELS[i]),
                LABELS[i],
                oracle,
                key.clone(),
                members,
                network.clone(),
            )
            .await,
        );
    }
    peers
}

async fn every_block_follows_its_parent(peer: &Peer, tip: u64) {
    let mut parent = Block::genesis(NETWORK, TIME);
    for height in 1..=tip {
        let block = peer.marshal.block(height).await.unwrap();
        assert!(
            block.follows(&parent),
            "block {height} breaks from its parent"
        );
        parent = block;
    }
}

#[test]
fn three_validators_agree_on_a_chain_of_frames() {
    runner().start(|context| async move {
        let keys: Vec<_> = (1..=3).map(key).collect();
        let members: Vec<_> = keys.iter().map(member).collect();
        let oracle = mesh(&context, &keys).await;
        let network = network(1_000);
        let mut peers = validators(&context, &oracle, &keys, &members, &network).await;

        let alice = key(11);
        let bob = key(12);
        peers[0].submit(frame(&alice, vec![set(b"a", b"1")])).await;
        peers[0].submit(frame(&alice, vec![set(b"b", b"2")])).await;
        peers[1].submit(frame(&bob, vec![set(b"c", b"3")])).await;

        let mut tips = Vec::new();
        for peer in &mut peers {
            tips.push(peer.reached(6).await);
        }
        let common = *tips.iter().min().unwrap();
        let root = peers[0].root_at(common);
        for peer in &peers {
            assert_eq!(peer.root_at(common), root);
            assert_eq!(peer.confirmed("probe", b"a").await, Some(b"1".to_vec()));
            assert_eq!(peer.confirmed("probe", b"b").await, Some(b"2".to_vec()));
            assert_eq!(peer.confirmed("probe", b"c").await, Some(b"3".to_vec()));
        }
        let genesis = Block::genesis(NETWORK, TIME);
        let first = peers[2].marshal.block(1).await.unwrap();
        assert_eq!(first.parent, genesis.digest());
        assert!(first.time >= TIME + BLOCK_TIME_MS);
    });
}

#[test]
fn a_frame_every_validator_holds_lands_once_when_leaders_build_ahead_of_finality() {
    runner().start(|context| async move {
        let keys: Vec<_> = (1..=3).map(key).collect();
        let members: Vec<_> = keys.iter().map(member).collect();
        let slow = Link {
            latency: Duration::from_millis(BLOCK_TIME_MS * 7 / 10),
            jitter: Duration::from_millis(1),
            success_rate: commonware_utils::probability!(1.0),
        };
        let oracle = mesh_over(&context, &keys, slow).await;
        let network = network(1_000);
        let mut peers = validators(&context, &oracle, &keys, &members, &network).await;

        let alice = key(11);
        let frames: Vec<Vec<u8>> = (0..4u8)
            .map(|n| frame(&alice, vec![set(&[n], b"held by all")]))
            .collect();
        for frame in &frames {
            for peer in &peers {
                peer.submit(frame.clone()).await;
            }
        }

        for peer in &mut peers {
            peer.reached(6).await;
        }
        for peer in &peers {
            let carried: Vec<Option<usize>> = peer
                .carried()
                .iter()
                .map(|carried| frames.iter().position(|frame| frame == carried))
                .collect();
            assert_eq!(
                carried,
                [0, 1, 2, 3].map(Some),
                "each frame rides one block"
            );
            assert_eq!(peer.pool.lock().await.len(), 0);
        }
    });
}

#[test]
fn validators_keep_proposing_while_every_apply_is_stalled() {
    runner().start(|context| async move {
        let keys: Vec<_> = (1..=3).map(key).collect();
        let members: Vec<_> = keys.iter().map(member).collect();
        let oracle = mesh(&context, &keys).await;
        let network = network(1_000);
        let mut peers = validators(&context, &oracle, &keys, &members, &network).await;

        let stalled = 3;
        let (holding, releases): (Vec<_>, Vec<_>) =
            peers.iter().map(|peer| peer.stall_at(stalled)).unzip();
        for held in holding {
            held.await.unwrap();
        }
        for peer in &mut peers {
            peer.proposes_at_least(stalled + 3).await;
        }

        for release in releases {
            release.send(()).unwrap();
        }
        let mut tips = Vec::new();
        for peer in &mut peers {
            tips.push(peer.reached(stalled + 3).await);
        }
        let common = *tips.iter().min().unwrap();
        let root = peers[0].root_at(common);
        for peer in &peers {
            assert_eq!(peer.root_at(common), root);
        }
    });
}

#[test]
fn a_partitioned_validator_catches_up_when_the_link_heals() {
    runner().start(|context| async move {
        let keys: Vec<_> = (1..=4).map(key).collect();
        let members: Vec<_> = keys.iter().map(member).collect();
        let public: Vec<_> = keys.iter().map(|k| k.public_key()).collect();
        let oracle = mesh(&context, &keys).await;
        let network = network(1_000);
        let mut peers = validators(&context, &oracle, &keys, &members, &network).await;
        for peer in &mut peers {
            peer.reached(3).await;
        }

        let isolated = peers[3].me();
        sever(&oracle, &isolated, &public).await;
        let alice = key(11);
        peers[0]
            .submit(frame(&alice, vec![set(b"during", b"partition")]))
            .await;
        let ahead = peers[0].reached(12).await;
        heal(&oracle, &isolated, &public).await;

        let caught_up = peers[3].reached(ahead).await;
        assert_eq!(peers[3].root_at(ahead), peers[0].root_at(ahead));
        assert!(caught_up >= ahead);
        assert_eq!(
            peers[3].confirmed("probe", b"during").await,
            Some(b"partition".to_vec())
        );
    });
}

#[test]
fn validators_refuse_a_block_dated_before_its_parent() {
    runner().start(|context| async move {
        let keys: Vec<_> = (1..=4).map(key).collect();
        let members: Vec<_> = keys.iter().map(member).collect();
        let oracle = mesh(&context, &keys).await;
        let network = network(1_000);
        let mut peers = validators(&context, &oracle, &keys, &members, &network).await;
        peers[3].tamper(Tamper::Backdate);

        let tampered = peers[3].tampered().await;
        let tip = peers[0].reached(tampered + 1).await;
        every_block_follows_its_parent(&peers[0], tip).await;
    });
}

#[test]
fn validators_refuse_a_block_larger_than_a_block_carries() {
    runner().start(|context| async move {
        let keys: Vec<_> = (1..=4).map(key).collect();
        let members: Vec<_> = keys.iter().map(member).collect();
        let oracle = mesh_carrying(&context, &keys, link(), MESSAGE_BYTES).await;
        let network = network(1_000);
        let mut peers = validators(&context, &oracle, &keys, &members, &network).await;
        peers[3].tamper(Tamper::Oversize);

        let tampered = peers[3].tampered().await;
        let tip = peers[0].reached(tampered + 1).await;
        every_block_follows_its_parent(&peers[0], tip).await;
    });
}
