//! Whom a validator takes for silent: not one it has yet to hear, at a network's start, at an
//! epoch's or after an outage, but one it has listened to all along without hearing.

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use commonware_cryptography::{Signer as _, ed25519};
use commonware_p2p::simulated;
use commonware_runtime::{
    Clock as _, Handle, Quota, Runner as _, Spawner as _, Supervisor as _, deterministic,
};
use commonware_utils::acknowledgement::{Acknowledgement as _, Exact};
use commonware_utils::{NZU32, NZUsize, probability};
use consensus::{
    Ancestry, Anchor, Cadence, Chain, EngineMux, Marshal, Membership, Network, Roster, SimMesh,
    Timeouts, Transport,
};
use futures::StreamExt as _;
use futures::channel::mpsc;
use node::Block;

type Ctx = deterministic::Context;

const NETWORK: &[u8] = b"heard";
const BLOCK_TIME: u64 = 1_000;
const OUTAGE_PAST_THE_SKIP_TIMEOUT: Duration = Duration::from_millis(60 * BLOCK_TIME);

#[derive(Clone)]
struct Applying(mpsc::UnboundedSender<Arc<Block>>);

impl Chain for Applying {
    async fn supports(&self, _: u64) -> bool {
        true
    }

    async fn propose(
        &mut self,
        parent: Arc<Block>,
        _: impl Ancestry<Block>,
        time: u64,
    ) -> Option<Block> {
        Some(Block::next(parent.tip(), time, Vec::new()))
    }

    fn deliver(&mut self, block: Arc<Block>, ack: Exact) {
        ack.acknowledge();
        let _ = self.0.unbounded_send(block);
    }
}

fn network(epoch_length: u64) -> Network {
    let block_time = Duration::from_millis(BLOCK_TIME);
    Network {
        epoch_length,
        cadence: Cadence::new(block_time, Timeouts::default()).unwrap(),
    }
}

async fn validate(
    context: Ctx,
    mesh: SimMesh<Ctx>,
    key: ed25519::PrivateKey,
    validators: Vec<Vec<u8>>,
    network: Network,
    telling: Option<mpsc::UnboundedSender<u64>>,
) {
    let genesis = Block::genesis(NETWORK, 0);
    let (applied, mut blocks) = mpsc::unbounded();
    let chain = Applying(applied);
    let roster = Roster::new(NETWORK.to_vec(), Some(key), |_| None);
    let name = mesh.me().to_string();
    let transport = Transport {
        me: mesh.me().clone(),
        provider: mesh.provider(),
        blocker: mesh.blocker(),
        lanes: mesh.marshal_lanes().await,
    };
    let marshal = Marshal::start(
        context.child("marshal"),
        &name,
        &network,
        roster.clone(),
        Anchor::Genesis(genesis.clone()),
        transport,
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
        name,
        network.clone(),
        roster,
        mux,
        &marshal,
        chain,
    );
    let root = abi::Root([0; 32]);
    membership
        .seat(genesis.tip(), root, &validators)
        .await
        .unwrap();
    while let Some(block) = blocks.next().await {
        if network.closes_an_epoch(block.height) {
            membership
                .seat(block.tip(), root, &validators)
                .await
                .unwrap();
        }
        if let Some(telling) = &telling {
            let _ = telling.unbounded_send(now(&context));
        }
    }
}

/// The links of four validators, each named by its place in the order they lead.
struct Mesh {
    oracle: simulated::Oracle<ed25519::PublicKey, Ctx>,
    peers: Vec<ed25519::PublicKey>,
    half_hear_late: Option<usize>,
}

impl Mesh {
    async fn start(
        context: &Ctx,
        peers: Vec<ed25519::PublicKey>,
        half_hear_late: Option<usize>,
    ) -> Mesh {
        let (simulated, oracle) = simulated::Network::new_with_peers(
            context.child("network"),
            simulated::Config {
                max_size: 1 << 20,
                disconnect_on_block: true,
                max_peers_per_set: NZUsize!(16),
                tracked_peer_sets: NZUsize!(1),
            },
            peers.clone(),
        )
        .await;
        simulated.start();
        let mesh = Mesh {
            oracle,
            peers,
            half_hear_late,
        };
        mesh.link(|_, _| true).await;
        mesh
    }

    fn pairs(&self, those: impl Fn(usize, usize) -> bool) -> Vec<(usize, usize)> {
        let every = 0..self.peers.len();
        let pairs = every
            .clone()
            .flat_map(|from| every.clone().map(move |to| (from, to)));
        pairs
            .filter(|(from, to)| from != to && those(*from, *to))
            .collect()
    }

    fn latency(&self, from: usize, to: usize) -> Duration {
        let hears_late = |leader| leader == from && are_in_two_halves(leader, from, to);
        let late = self.half_hear_late.is_some_and(hears_late);
        Duration::from_millis(if late { 200 } else { 10 })
    }

    async fn link(&self, those: impl Fn(usize, usize) -> bool) {
        for (from, to) in self.pairs(those) {
            let link = simulated::Link {
                latency: self.latency(from, to),
                jitter: Duration::ZERO,
                success_rate: probability!(1.0),
            };
            let (from, to) = (self.peers[from].clone(), self.peers[to].clone());
            self.oracle.add_link(from, to, link).await.unwrap();
        }
    }

    async fn cut(&self, those: impl Fn(usize, usize) -> bool) {
        for (from, to) in self.pairs(those) {
            let (from, to) = (self.peers[from].clone(), self.peers[to].clone());
            self.oracle.remove_link(from, to).await.unwrap();
        }
    }
}

fn are_in_two_halves(leader: usize, one: usize, other: usize) -> bool {
    let half = |who: usize| (who + 4 - leader) % 4 / 2;
    half(one) != half(other)
}

struct Running {
    mesh: Mesh,
    nodes: Vec<Handle<()>>,
    reached: mpsc::UnboundedReceiver<u64>,
}

impl Running {
    async fn start(
        context: &Ctx,
        epoch_length: u64,
        half_hear_late: Option<usize>,
        never_starts: Option<usize>,
    ) -> Running {
        let mut keys: Vec<_> = (1..=4).map(ed25519::PrivateKey::from_seed).collect();
        keys.sort_by_key(|key| key.public_key());
        let peers: Vec<_> = keys.iter().map(|key| key.public_key()).collect();
        let validators: Vec<_> = peers.iter().map(|key| key.as_ref().to_vec()).collect();
        let mesh = Mesh::start(context, peers, half_hear_late).await;
        let (telling, reached) = mpsc::unbounded();
        let mut nodes = Vec::new();
        for (index, key) in keys.into_iter().enumerate() {
            if never_starts == Some(index) {
                continue;
            }
            let quota = Quota::per_second(NZU32!(1024));
            let lanes = SimMesh::new(mesh.oracle.clone(), key.public_key(), quota);
            let (validators, network) = (validators.clone(), network(epoch_length));
            let telling = (index == 0).then(|| telling.clone());
            let context = context.child("node").with_attribute("index", index);
            nodes.push(
                context.spawn(move |context| {
                    validate(context, lanes, key, validators, network, telling)
                }),
            );
        }
        Running {
            mesh,
            nodes,
            reached,
        }
    }

    async fn gaps(&mut self, blocks: usize) -> Vec<u64> {
        let mut last = self.reached.next().await.unwrap();
        let mut gaps = Vec::new();
        while gaps.len() < blocks {
            let at = self.reached.next().await.unwrap();
            gaps.push(at - last);
            last = at;
        }
        gaps
    }

    fn stop(self) {
        for node in self.nodes {
            node.abort();
        }
    }
}

fn now(context: &Ctx) -> u64 {
    let since = context.current().duration_since(UNIX_EPOCH).unwrap();
    since.as_millis() as u64
}

fn runner() -> deterministic::Runner {
    deterministic::Runner::timed(Duration::from_secs(3_600))
}

#[test]
fn a_leader_half_the_validators_have_yet_to_hear_costs_no_view_at_the_start_or_in_a_later_epoch() {
    for late in 0..4 {
        let gaps = runner().start(|context| async move {
            let mut running = Running::start(&context, 4, Some(late), None).await;
            let gaps = running.gaps(24).await;
            running.stop();
            gaps
        });
        let steady = gaps.iter().all(|gap| *gap < 2 * BLOCK_TIME);
        assert!(steady, "{late}: {gaps:?}");
    }
}

#[test]
fn a_validator_that_never_started_is_skipped_at_once_in_every_epoch_after_it_was_listened_to() {
    let epoch = 40;
    let gaps = runner().start(|context| async move {
        let mut running = Running::start(&context, epoch, None, Some(2)).await;
        let gaps = running.gaps(3 * epoch as usize).await;
        running.stop();
        gaps
    });
    let (listening, listened) = gaps.split_at(epoch as usize);
    let waited = listening.iter().any(|gap| *gap > 2 * BLOCK_TIME);
    let skipped = listened.iter().all(|gap| *gap < 2 * BLOCK_TIME);
    assert!(waited && skipped, "{gaps:?}");
}

#[test]
fn a_leader_yet_to_be_heard_after_an_outage_costs_no_view() {
    for late in 0..4 {
        let halves = move |from, to| are_in_two_halves(late, from, to);
        let gaps = runner().start(|context| async move {
            let mut running = Running::start(&context, 1_000, None, None).await;
            running.gaps(4).await;
            running.mesh.cut(halves).await;
            context.sleep(OUTAGE_PAST_THE_SKIP_TIMEOUT).await;
            while let Ok(at) = running.reached.try_recv() {
                assert!(
                    at + 2 * BLOCK_TIME < now(&context),
                    "the halves went on alone"
                );
            }
            running.mesh.half_hear_late = Some(late);
            running.mesh.link(halves).await;
            let healed = now(&context);
            let first = running.reached.next().await.unwrap() - healed;
            let mut gaps = running.gaps(8).await;
            gaps.insert(0, first);
            running.stop();
            gaps
        });
        let steady = gaps.iter().all(|gap| *gap < 5 * BLOCK_TIME);
        assert!(steady, "{late}: {gaps:?}");
    }
}
