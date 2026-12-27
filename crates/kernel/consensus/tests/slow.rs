//! Validators whose lines are too slow for what waits: they go on making blocks, each as large as its
//! maker's line carries to the others in time, and larger ones once the lines are faster.

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use bytes::Bytes;
use chain_frame::block::{Block, Filling, Load};
use chain_frame::finalized::Anchor;
use commonware_codec::EncodeSize as _;
use commonware_cryptography::{Signer as _, ed25519};
use commonware_p2p::simulated;
use commonware_runtime::{
    Clock as _, Handle, Quota, Runner as _, Spawner as _, Supervisor as _, deterministic,
};
use commonware_utils::acknowledgement::{Acknowledgement as _, Exact};
use commonware_utils::{NZU32, NZUsize, probability};
use consensus::{
    Ancestry, Arrived, Cadence, Chain, EngineMux, Marshal, Membership, Network, Roster, SimMesh,
    Stores, Timeouts, Transport,
};
use futures::StreamExt as _;
use futures::channel::mpsc;

type Ctx = deterministic::Context;
type Oracle = simulated::Oracle<ed25519::PublicKey, Ctx>;

const NETWORK: &[u8] = b"slow";
const VALIDATORS: u64 = 4;
const BLOCK_TIME: u64 = 1_000;
const VIEW: u64 = 31 * BLOCK_TIME;
const FRAME: usize = 8 << 10;
/// Bytes a second: three copies of a whole block take more than four minutes.
const SLOW: usize = 200_000;
/// Three copies of a megabyte arrive within a second.
const FASTER: usize = 4_000_000;

/// A chain for which more small frames wait than any block holds, behind one of `large` bytes that
/// goes first wherever it may.
#[derive(Clone)]
struct Crowded {
    large: Option<Bytes>,
    applied: mpsc::UnboundedSender<Arc<Block>>,
}

impl Chain for Crowded {
    async fn supports(&self, _: u64) -> bool {
        true
    }

    async fn propose(
        &mut self,
        parent: Arc<Block>,
        _: impl Ancestry<Block>,
        time: u64,
        load: Load,
    ) -> Option<Block> {
        let mut block = Block::next(parent.tip(), time, Vec::new());
        let mut filling = Filling::of(&block, load);
        let large = self.large.clone().filter(|large| filling.takes(large));
        let small = Bytes::from(vec![7; FRAME]);
        let small = std::iter::repeat(small).take_while(|small| filling.takes(small));
        block.frames.extend(large.into_iter().chain(small));
        Some(block)
    }

    fn deliver(&mut self, block: Arc<Block>, ack: Exact) {
        ack.acknowledge();
        let _ = self.applied.unbounded_send(block);
    }
}

fn cadence() -> Cadence {
    Cadence::new(Duration::from_millis(BLOCK_TIME), Timeouts::default()).unwrap()
}

struct Applied {
    at: u64,
    bytes: usize,
}

async fn validate(
    context: Ctx,
    mesh: SimMesh<Ctx>,
    key: ed25519::PrivateKey,
    validators: Vec<Vec<u8>>,
    large: Option<Bytes>,
    telling: mpsc::UnboundedSender<Applied>,
) {
    let genesis = Block::genesis(NETWORK, 0);
    let network = Network {
        epoch_length: 1_000,
    };
    let (applied, mut blocks) = mpsc::unbounded();
    let chain = Crowded { large, applied };
    let roster = Roster::new(NETWORK.to_vec(), Some(key), |_| None);
    let name = mesh.me().to_string();
    let transport = Transport {
        me: mesh.me().clone(),
        provider: mesh.provider(),
        blocker: mesh.blocker(),
        lanes: mesh.marshal_lanes().await,
        arrived: Arrived::default(),
    };
    let marshal = Marshal::start(
        context.child("marshal"),
        Stores::alone(&name, 0),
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
        network,
        roster,
        mux,
        &marshal,
        chain,
    );
    let root = abi::Root([0; 32]);
    let seating = membership.seat(genesis.tip(), root, &validators, cadence());
    seating.await.unwrap();
    while let Some(block) = blocks.next().await {
        let since = context.current().duration_since(UNIX_EPOCH).unwrap();
        let _ = telling.unbounded_send(Applied {
            at: since.as_millis() as u64,
            bytes: block.encode_size(),
        });
    }
}

struct Running {
    oracle: Oracle,
    peers: Vec<ed25519::PublicKey>,
    nodes: Vec<Handle<()>>,
    applied: mpsc::UnboundedReceiver<Applied>,
}

impl Running {
    async fn start(context: &Ctx, large: Option<Bytes>) -> Running {
        let mut keys: Vec<_> = (1..=VALIDATORS)
            .map(ed25519::PrivateKey::from_seed)
            .collect();
        keys.sort_by_key(|key| key.public_key());
        let peers: Vec<_> = keys.iter().map(|key| key.public_key()).collect();
        let validators: Vec<_> = peers.iter().map(|key| key.as_ref().to_vec()).collect();
        let (simulated, oracle) = simulated::Network::new_with_peers(
            context.child("network"),
            simulated::Config {
                max_size: 1 << 25,
                disconnect_on_block: true,
                max_peers_per_set: NZUsize!(16),
                tracked_peer_sets: NZUsize!(1),
            },
            peers.clone(),
        )
        .await;
        simulated.start();
        for from in &peers {
            for to in peers.iter().filter(|to| *to != from) {
                let link = simulated::Link {
                    latency: Duration::from_millis(20),
                    jitter: Duration::ZERO,
                    success_rate: probability!(1.0),
                };
                let added = oracle.add_link(from.clone(), to.clone(), link);
                added.await.unwrap();
            }
        }
        let (telling, applied) = mpsc::unbounded();
        let mut running = Running {
            oracle,
            peers,
            nodes: Vec::new(),
            applied,
        };
        running.lines(SLOW).await;
        for (index, key) in keys.into_iter().enumerate() {
            let quota = Quota::per_second(NZU32!(1024));
            let mesh = SimMesh::new(running.oracle.clone(), key.public_key(), quota);
            let (validators, large) = (validators.clone(), large.clone());
            let telling = match index {
                0 => telling.clone(),
                _ => mpsc::unbounded().0,
            };
            let context = context.child("node").with_attribute("index", index);
            running
                .nodes
                .push(context.spawn(move |context| {
                    validate(context, mesh, key, validators, large, telling)
                }));
        }
        running
    }

    /// Has every validator's line carry `bytes` a second, each way.
    async fn lines(&self, bytes: usize) {
        for peer in &self.peers {
            let limited = (self.oracle).limit_bandwidth(peer.clone(), Some(bytes), Some(bytes));
            limited.await.unwrap();
        }
    }

    /// The size of each of the next `count` blocks, and how long after the one before it came.
    async fn blocks(&mut self, count: usize) -> Vec<(usize, u64)> {
        let mut last = self.applied.next().await.unwrap().at;
        let mut blocks = Vec::new();
        while blocks.len() < count {
            let Applied { at, bytes } = self.applied.next().await.unwrap();
            blocks.push((bytes, at - last));
            last = at;
        }
        blocks
    }

    fn stop(self) {
        for node in self.nodes {
            node.abort();
        }
    }
}

fn runner() -> deterministic::Runner {
    deterministic::Runner::timed(Duration::from_secs(3_600))
}

#[test]
fn blocks_go_on_over_slow_lines_as_large_as_arrives_in_time_and_grow_as_the_lines_do() {
    let (slow, faster) = runner().start(|context| async move {
        let mut running = Running::start(&context, None).await;
        let slow = running.blocks(40).await;
        running.lines(FASTER).await;
        let faster = running.blocks(16).await;
        running.stop();
        (slow, faster)
    });
    assert!(
        slow.iter().all(|(_, after)| *after < 4 * BLOCK_TIME),
        "{slow:?}"
    );
    let settled = &slow[slow.len() - VALIDATORS as usize..];
    assert!(
        settled.iter().all(|(bytes, _)| *bytes > 80 << 10),
        "{slow:?}"
    );
    let grown = &faster[faster.len() - VALIDATORS as usize..];
    assert!(
        grown.iter().all(|(bytes, _)| *bytes > 1 << 20),
        "{faster:?}"
    );
    assert!(faster.iter().all(|(_, after)| *after < 4 * BLOCK_TIME));
}

#[test]
fn a_frame_too_large_for_slow_lines_costs_a_view_and_the_blocks_go_on() {
    let blocks = runner().start(|context| async move {
        let large = Bytes::from(vec![9; 5 << 20]);
        let mut running = Running::start(&context, Some(large)).await;
        let blocks = running.blocks(60).await;
        running.stop();
        blocks
    });
    let waited = blocks.iter().filter(|(_, after)| *after >= VIEW).count();
    assert!(waited <= 1, "{blocks:?}");
    let took: u64 = blocks.iter().map(|(_, after)| after).sum();
    assert!(took < 60 * 4 * BLOCK_TIME, "{blocks:?}");
}
