//! Whom a validator takes for silent: one listened to all along without hearing, never one yet to hear.
//! When it knows them all: not while one it makes blocks with has no link to it. And that nobody waits
//! out a view, or for ever for one: too many voted to skip it, or a validator is late to its epoch.

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use chain_frame::block::{Block, Form};
use chain_frame::finalized::Anchor;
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

const NETWORK: &[u8] = b"heard";
const BLOCK_TIME: u64 = 1_000;
const PAST_THE_FIRST_PROPOSAL: Duration = Duration::from_millis(BLOCK_TIME + BLOCK_TIME / 2);
const SLOW: Duration = Duration::from_millis(100);
const OUTAGE: Duration = Duration::from_millis(2 * BLOCK_TIME);
const OUTAGE_PAST_THE_SKIP_TIMEOUT: Duration = Duration::from_millis(60 * BLOCK_TIME);

/// The first height that asks for a headed block, so a network here goes from one form to the other
/// at its next epoch.
const HEADED: u64 = 3;

fn form_of(height: u64) -> Form {
    match height < HEADED {
        true => Form::Whole,
        false => Form::Headed,
    }
}

#[derive(Clone)]
struct Applying(mpsc::UnboundedSender<Arc<Block>>);

impl Chain for Applying {
    async fn form(&self, height: u64) -> Option<Form> {
        Some(form_of(height))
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

fn cadence() -> Cadence {
    Cadence::new(Duration::from_millis(BLOCK_TIME), Timeouts::default()).unwrap()
}

/// A block a validator applied.
struct Reached {
    height: u64,
    at: u64,
    knows_the_others: bool,
}

type Member = (
    SimMesh<Ctx>,
    ed25519::PrivateKey,
    mpsc::UnboundedSender<Reached>,
);

async fn validate(
    context: Ctx,
    (mesh, key, telling): Member,
    validators: Vec<Vec<u8>>,
    network: Network,
    enters_late_by: Duration,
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
        network.clone(),
        roster,
        mux,
        &marshal,
        chain,
    );
    let root = abi::Root([0; 32]);
    membership
        .seat(genesis.tip(), root, &validators, cadence())
        .await
        .unwrap();
    while let Some(block) = blocks.next().await {
        let opens = network.first(block.height / network.epoch_length);
        let first_voted_for = opens.max(1).min(block.height);
        assert_eq!(block.form, form_of(first_voted_for));
        if network.closes_an_epoch(block.height) {
            context.sleep(enters_late_by).await;
            membership
                .seat(block.tip(), root, &validators, cadence())
                .await
                .unwrap();
        }
        let knows_the_others = membership.votes().knows_the_others(context.current());
        let _ = telling.unbounded_send(Reached {
            height: block.height,
            at: now(&context),
            knows_the_others,
        });
    }
}

/// The links of the validators, each named by its place in the order they lead.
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
        self.link_at(those, |from, to| self.latency(from, to)).await;
    }

    async fn link_at(
        &self,
        those: impl Fn(usize, usize) -> bool,
        latency: impl Fn(usize, usize) -> Duration,
    ) {
        for (from, to) in self.pairs(those) {
            let link = simulated::Link {
                latency: latency(from, to),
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

struct Setting {
    validators: u64,
    epoch_length: u64,
    half_hear_late: Option<usize>,
    never_starts: Option<usize>,
    enters_late: Option<usize>,
}

impl Setting {
    fn of(epoch_length: u64) -> Setting {
        Setting {
            validators: 4,
            epoch_length,
            half_hear_late: None,
            never_starts: None,
            enters_late: None,
        }
    }
}

struct Running {
    mesh: Mesh,
    nodes: Vec<Handle<()>>,
    reached: Vec<mpsc::UnboundedReceiver<Reached>>,
}

impl Running {
    async fn start(context: &Ctx, setting: Setting) -> Running {
        let Setting {
            validators,
            epoch_length,
            half_hear_late,
            never_starts,
            enters_late,
        } = setting;
        let mut keys: Vec<_> = (1..=validators)
            .map(ed25519::PrivateKey::from_seed)
            .collect();
        keys.sort_by_key(|key| key.public_key());
        let peers: Vec<_> = keys.iter().map(|key| key.public_key()).collect();
        let validators: Vec<_> = peers.iter().map(|key| key.as_ref().to_vec()).collect();
        let mesh = Mesh::start(context, peers, half_hear_late).await;
        let (mut nodes, mut reached) = (Vec::new(), Vec::new());
        for (index, key) in keys.into_iter().enumerate() {
            let (telling, told) = mpsc::unbounded();
            reached.push(told);
            if never_starts == Some(index) {
                continue;
            }
            let quota = Quota::per_second(NZU32!(1024));
            let lanes = SimMesh::new(mesh.oracle.clone(), key.public_key(), quota);
            let (validators, network) = (validators.clone(), Network { epoch_length });
            let enters_late_by = match enters_late == Some(index) {
                true => PAST_THE_FIRST_PROPOSAL,
                false => Duration::ZERO,
            };
            let context = context.child("node").with_attribute("index", index);
            nodes.push(context.spawn(move |context| {
                let member = (lanes, key, telling);
                validate(context, member, validators, network, enters_late_by)
            }));
        }
        Running {
            mesh,
            nodes,
            reached,
        }
    }

    async fn gaps(&mut self, blocks: usize) -> Vec<u64> {
        let mut last = self.reached[0].next().await.unwrap().at;
        let mut gaps = Vec::new();
        while gaps.len() < blocks {
            let at = self.reached[0].next().await.unwrap().at;
            gaps.push(at - last);
            last = at;
        }
        gaps
    }

    fn newest(&mut self, validator: usize) -> Option<u64> {
        let told = std::iter::from_fn(|| self.reached[validator].try_recv().ok());
        told.last().map(|reached| reached.height)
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
            let half_hear_late = Some(late);
            let setting = Setting {
                half_hear_late,
                ..Setting::of(4)
            };
            let mut running = Running::start(&context, setting).await;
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
        let never_starts = Some(2);
        let setting = Setting {
            never_starts,
            ..Setting::of(epoch)
        };
        let mut running = Running::start(&context, setting).await;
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
            let mut running = Running::start(&context, Setting::of(1_000)).await;
            running.gaps(4).await;
            running.mesh.cut(halves).await;
            context.sleep(OUTAGE_PAST_THE_SKIP_TIMEOUT).await;
            while let Ok(Reached { at, .. }) = running.reached[0].try_recv() {
                assert!(
                    at + 2 * BLOCK_TIME < now(&context),
                    "the halves went on alone"
                );
            }
            running.mesh.half_hear_late = Some(late);
            running.mesh.link(halves).await;
            let healed = now(&context);
            let first = running.reached[0].next().await.unwrap().at - healed;
            let mut gaps = running.gaps(8).await;
            gaps.insert(0, first);
            running.stop();
            gaps
        });
        let steady = gaps.iter().all(|gap| *gap < 5 * BLOCK_TIME);
        assert!(steady, "{late}: {gaps:?}");
    }
}

#[test]
fn a_view_too_many_voted_to_skip_is_left_without_waiting_for_the_certification_timeout() {
    for unheard in 0..4 {
        let by_half = move |from, to| from == unheard && are_in_two_halves(unheard, from, to);
        let gaps = runner().start(|context| async move {
            let mut running = Running::start(&context, Setting::of(1_000)).await;
            running.gaps(4).await;
            running.mesh.cut(by_half).await;
            let gaps = running.gaps(8).await;
            running.stop();
            gaps
        });
        let skipped = gaps.iter().any(|gap| *gap > 2 * BLOCK_TIME);
        let at_once = gaps.iter().all(|gap| *gap < 5 * BLOCK_TIME);
        assert!(skipped && at_once, "{unheard}: {gaps:?}");
    }
}

#[test]
fn a_validator_late_to_an_epoch_costs_no_view_while_another_is_off() {
    let gaps = runner().start(|context| async move {
        let (never_starts, enters_late) = (Some(2), Some(3));
        let setting = Setting {
            never_starts,
            enters_late,
            ..Setting::of(8)
        };
        let mut running = Running::start(&context, setting).await;
        let gaps = running.gaps(48).await;
        running.stop();
        gaps
    });
    let went_on = gaps.iter().all(|gap| *gap < 5 * BLOCK_TIME);
    assert!(went_on, "{gaps:?}");
}

#[test]
fn a_validator_that_signs_with_a_quorum_does_not_know_the_others_before_it_is_linked_to_each() {
    runner().start(|context| async move {
        let mut running = Running::start(&context, Setting::of(1_000)).await;
        let first_and_last = |from, to| usize::abs_diff(from, to) == 3;
        running.mesh.cut(first_and_last).await;
        for block in 0..8 {
            let reached = running.reached[0].next().await.unwrap();
            assert!(!reached.knows_the_others, "{block} at {}", reached.at);
        }
        running.mesh.link(first_and_last).await;
        for _ in 0..4 {
            running.reached[0].next().await.unwrap();
        }
        assert!(running.reached[0].next().await.unwrap().knows_the_others);
        running.stop();
    });
}

#[test]
fn a_validator_cut_off_as_an_epoch_ends_joins_the_next_one_the_others_need_it_for() {
    let network = Network { epoch_length: 8 };
    let last = (1..)
        .find(|height| network.closes_an_epoch(*height))
        .unwrap();
    let moments = (800..1_040).step_by(30).map(Duration::from_millis);
    let cases = moments.flat_map(|moment| [(1, moment), (2, moment)]);
    let missed_the_last: Vec<_> = cases
        .map(|(cut_off, moment)| {
            runner().start(|context| async move {
                let setting = Setting {
                    validators: 3,
                    ..Setting::of(8)
                };
                let mut running = Running::start(&context, setting).await;
                let from_it = move |from: usize, _: usize| from == cut_off;
                running.mesh.cut(from_it).await;
                running.mesh.link_at(from_it, |_, _| SLOW).await;
                while running.reached[0].next().await.unwrap().height + 1 < last {}
                context.sleep(moment).await;
                let its_links = move |from: usize, to: usize| from == cut_off || to == cut_off;
                running.mesh.cut(its_links).await;
                context.sleep(OUTAGE).await;
                let entered_the_next = running.newest(0) == Some(last);
                let stayed_behind = running.newest(cut_off) == Some(last - 1);
                running.mesh.link(its_links).await;
                running.gaps(2).await;
                running.stop();
                entered_the_next && stayed_behind
            })
        })
        .collect();
    assert!(missed_the_last.contains(&true), "{missed_the_last:?}");
}
