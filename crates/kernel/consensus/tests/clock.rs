//! A clock that is wrong on one computer, before a correction or on a hostile validator, neither
//! stops the blocks nor writes a time far ahead of the other validators' clocks.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use chain_frame::block::{Block, Digest, Form, Settled};
use chain_frame::finalized::Anchor;
use clock::Steady;
use commonware_consensus::Application as _;
use commonware_consensus::marshal::ancestry;
use commonware_consensus::simplex::types::Context as Proposal;
use commonware_consensus::types::{Epoch, Round, View};
use commonware_cryptography::{Digested, Digestible as _, Signer as _, ed25519};
use commonware_p2p::{Receiver as _, simulated};
use commonware_runtime::{Clock as _, Quota, Runner as _, Supervisor as _, deterministic};
use commonware_utils::acknowledgement::{Acknowledgement as _, Exact};
use commonware_utils::vec::NonEmptyVec;
use commonware_utils::{NZU32, NZUsize, probability};
use consensus::{
    Ancestry, App, Arrived, Cadence, Chain, EngineMux, Marshal, Membership, Network, Opening, Pace,
    Roster, SimMesh, Stores, Timeouts, Transport,
};
use futures::StreamExt as _;
use futures::channel::mpsc;
use futures::future::join_all;

type Ctx = deterministic::Context;
type Seated = Membership<
    Steady<Ctx>,
    simulated::Sender<ed25519::PublicKey, Ctx>,
    simulated::Receiver<ed25519::PublicKey>,
    simulated::Control<ed25519::PublicKey, Ctx>,
    Dating,
>;

type Oracle = simulated::Oracle<ed25519::PublicKey, Ctx>;

const NETWORK: &[u8] = b"clock";
const BLOCK_TIME: u64 = 1_000;
const DAY: u64 = 24 * 60 * 60 * 1_000;
/// How long a view can last, and so how far ahead of a clock a block may be dated.
const VIEW: u64 = 31 * BLOCK_TIME;
/// Longer than every wait a view or a fetch has, and far short of a day.
const ON_TIME: Duration = Duration::from_millis(120 * BLOCK_TIME);

#[derive(Clone)]
struct Dating {
    delivered: mpsc::UnboundedSender<Arc<Block>>,
    form: Form,
}

impl Chain for Dating {
    async fn form(&self, _: u64) -> Option<Form> {
        Some(self.form)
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
        let _ = self.delivered.unbounded_send(block);
    }
}

fn dating() -> (Dating, mpsc::UnboundedReceiver<Arc<Block>>) {
    let (delivered, deliveries) = mpsc::unbounded();
    let form = Form::Whole;
    (Dating { delivered, form }, deliveries)
}

/// What a node measures its waits on: its steady clock, or the computer's own, as commonware's
/// runtime does.
#[derive(Clone, Copy)]
enum Waits {
    Steady,
    Computers,
}

/// A computer's clock, by how far ahead of the runtime's it is set.
#[derive(Clone)]
struct Clock {
    ahead: Arc<AtomicU64>,
    waits: Waits,
}

impl Clock {
    fn ahead(ahead: u64, waits: Waits) -> Clock {
        let ahead = Arc::new(AtomicU64::new(ahead));
        Clock { ahead, waits }
    }

    fn on_time() -> Clock {
        Clock::ahead(0, Waits::Steady)
    }

    fn correct(&self) {
        self.ahead.store(0, Ordering::Relaxed);
    }

    fn drive(&self, context: Ctx) -> Steady<Ctx> {
        let started = context.current();
        let (ticking, telling) = (context.child("ticking"), context.child("telling"));
        let (set, told) = (self.ahead.clone(), self.ahead.clone());
        let elapsed = move || ticking.current().duration_since(started).unwrap();
        let ahead = move |by: &AtomicU64| Duration::from_millis(by.load(Ordering::Relaxed));
        let wall = move || telling.current() + ahead(&told);
        match self.waits {
            Waits::Steady => Steady::over(context, elapsed, wall),
            Waits::Computers => {
                let by = self.ahead.swap(0, Ordering::Relaxed);
                let clock = Steady::over(context, move || elapsed() + ahead(&set), wall);
                self.ahead.store(by, Ordering::Relaxed);
                clock
            }
        }
    }
}

fn cadence() -> Cadence {
    Cadence::new(Duration::from_millis(BLOCK_TIME), Timeouts::default()).unwrap()
}

fn app(validators: usize) -> App<Ctx, Dating> {
    let unsettled = Opening {
        first: 0,
        settled: None,
    };
    opened(dating().0, validators, unsettled)
}

/// A validator of the epoch whose first block is at `first`, once its chain asks for a form: of the
/// one its network is founded in, which holds the genesis block, or of one that opens after it.
fn asked_for(form: Form, first: u64) -> App<Ctx, Dating> {
    let (mut chain, _) = dating();
    chain.form = form;
    let settled = first.checked_sub(1).map(|height| Settled {
        height,
        root: [7; 32],
    });
    opened(chain, 4, Opening { first, settled })
}

fn opened(chain: Dating, validators: usize, opening: Opening) -> App<Ctx, Dating> {
    App::new(
        chain,
        Pace::new(cadence()).among(validators),
        opening,
        consensus::Votes::default(),
    )
}

fn read(context: &Ctx) -> u64 {
    let since = context.current().duration_since(UNIX_EPOCH).unwrap();
    since.as_millis() as u64
}

fn round(parent: &Block) -> Proposal<Digest, ed25519::PublicKey> {
    Proposal {
        round: Round::new(Epoch::new(0), View::new(1)),
        leader: ed25519::PrivateKey::from_seed(1).public_key(),
        parent: (View::new(0), parent.digest()),
    }
}

fn digested(block: Block) -> Digested<Block> {
    let digest = block.digest();
    Digested::precomputed(block, digest)
}

async fn proposed(context: &Ctx, parent: &Block) -> Block {
    proposed_by(app(4), context, parent).await
}

async fn proposed_by(mut app: App<Ctx, Dating>, context: &Ctx, parent: &Block) -> Block {
    let ancestry = ancestry::from_iter([digested(parent.clone())]);
    let block = app
        .propose((context.child("propose"), round(parent)), ancestry, ())
        .await
        .unwrap();
    block.inner().clone()
}

async fn votes(context: &Ctx, validators: usize, parent: &Block, time: u64) -> bool {
    let block = Block::next(parent.tip(), time, Vec::new());
    votes_of(app(validators), context, parent, &block).await
}

async fn votes_of(mut app: App<Ctx, Dating>, context: &Ctx, parent: &Block, block: &Block) -> bool {
    let ancestry = ancestry::from_iter([digested(block.clone()), digested(parent.clone())]);
    app.verify((context.child("verify"), round(parent)), ancestry)
        .await
}

struct Seat {
    marshal: Marshal,
    membership: Seated,
}

impl Seat {
    async fn stop(self) {
        self.membership.stop().await;
        self.marshal.stop().await;
    }
}

fn network() -> Network {
    Network {
        epoch_length: 1_000,
    }
}

async fn linked(context: &Ctx, peers: &[ed25519::PublicKey]) -> Oracle {
    let (simulated, oracle) = simulated::Network::new_with_peers(
        context.child("network"),
        simulated::Config {
            max_size: 1 << 20,
            disconnect_on_block: true,
            max_peers_per_set: NZUsize!(16),
            tracked_peer_sets: NZUsize!(1),
        },
        peers.to_vec(),
    )
    .await;
    simulated.start();
    for from in peers {
        for to in peers.iter().filter(|to| *to != from) {
            let link = simulated::Link {
                latency: Duration::from_millis(10),
                jitter: Duration::ZERO,
                success_rate: probability!(1.0),
            };
            oracle
                .add_link(from.clone(), to.clone(), link)
                .await
                .unwrap();
        }
    }
    oracle
}

fn mesh(oracle: &Oracle, key: &ed25519::PrivateKey) -> SimMesh<Ctx> {
    let quota = Quota::per_second(NZU32!(1024));
    SimMesh::new(oracle.clone(), key.public_key(), quota)
}

fn roster(key: &ed25519::PrivateKey) -> Roster {
    Roster::new(NETWORK.to_vec(), Some(key.clone()), |_| None)
}

async fn marshal(
    context: &Steady<Ctx>,
    mesh: &SimMesh<Ctx>,
    roster: Roster,
    genesis: &Block,
    chain: Dating,
) -> Marshal {
    let transport = Transport {
        me: mesh.me().clone(),
        provider: mesh.provider(),
        blocker: mesh.blocker(),
        lanes: mesh.marshal_lanes().await,
        arrived: Arrived::default(),
    };
    Marshal::start(
        context.child("marshal"),
        Stores::alone(&mesh.me().to_string(), 0),
        &network(),
        roster,
        Anchor::Genesis(genesis.clone()),
        transport,
        chain,
    )
    .await
    .unwrap()
}

async fn seat(
    context: Steady<Ctx>,
    mesh: SimMesh<Ctx>,
    roster: Roster,
    validators: &[Vec<u8>],
    genesis: &Block,
    chain: Dating,
) -> Seat {
    let marshal = marshal(&context, &mesh, roster.clone(), genesis, chain.clone()).await;
    let mux = EngineMux::start(
        context.child("lanes"),
        mesh.engine_channels().await,
        mesh.blocker(),
    );
    let mut membership = Membership::new(
        context.child("membership"),
        mesh.me().to_string(),
        network(),
        roster,
        mux,
        &marshal,
        chain,
    );
    membership
        .seat(genesis.tip(), abi::Root([0; 32]), validators, cadence())
        .await
        .unwrap();
    Seat {
        marshal,
        membership,
    }
}

/// A validator per clock, in the order they lead: the second leads the first view.
async fn found(
    context: &Ctx,
    genesis: &Block,
    clocks: &[Clock],
) -> (Vec<Seat>, Vec<mpsc::UnboundedReceiver<Arc<Block>>>) {
    let mut keys: Vec<_> = (1..=clocks.len() as u64)
        .map(ed25519::PrivateKey::from_seed)
        .collect();
    keys.sort_by_key(|key| key.public_key());
    let peers: Vec<_> = keys.iter().map(|key| key.public_key()).collect();
    let validators: Vec<_> = peers.iter().map(|key| key.as_ref().to_vec()).collect();
    let oracle = linked(context, &peers).await;
    let mut seating = Vec::new();
    let mut deliveries = Vec::new();
    for (index, (key, clock)) in keys.iter().zip(clocks).enumerate() {
        let (chain, delivered) = dating();
        let context = context.child("node").with_attribute("index", index);
        let (mesh, roster) = (mesh(&oracle, key), roster(key));
        let context = clock.drive(context);
        seating.push(seat(context, mesh, roster, &validators, genesis, chain));
        deliveries.push(delivered);
    }
    (join_all(seating).await, deliveries)
}

#[test]
fn a_parent_dated_a_day_ahead_delays_the_next_proposal_by_no_more_than_a_block_time() {
    deterministic::Runner::default().start(|context| async move {
        let parent = Block::genesis(NETWORK, DAY);
        let block = proposed(&context, &parent).await;
        assert!(read(&context) < 2 * BLOCK_TIME, "{}", read(&context));
        assert_eq!(block.time, DAY, "a block is never dated before its parent");
    });
}

#[test]
fn a_parent_dated_at_the_end_of_time_still_has_a_next_block() {
    deterministic::Runner::default().start(|context| async move {
        let parent = Block::genesis(NETWORK, u64::MAX);
        let block = proposed(&context, &parent).await;
        assert_eq!(block.time, u64::MAX);
    });
}

#[test]
fn the_first_block_voted_for_has_the_form_asked_for_and_every_later_one_the_form_of_its_parent() {
    deterministic::Runner::default().start(|context| async move {
        let genesis = Block::genesis(NETWORK, 0);
        let forms = [(Form::Whole, Form::Headed), (Form::Headed, Form::Whole)];
        for (opens, (form, other)) in [0, 1].into_iter().flat_map(|at| forms.map(|of| (at, of))) {
            let asked_for = |form| asked_for(form, opens);
            let first = proposed_by(asked_for(form), &context, &genesis).await;
            assert_eq!((first.height, first.form), (1, form));
            assert!(votes_of(asked_for(form), &context, &genesis, &first).await);
            assert!(!votes_of(asked_for(other), &context, &genesis, &first).await);

            let mut second = proposed_by(asked_for(other), &context, &first).await;
            assert_eq!(second.form, form);
            assert!(votes_of(asked_for(other), &context, &first, &second).await);
            second.form = other;
            assert!(!votes_of(asked_for(other), &context, &first, &second).await);
        }
    });
}

#[test]
fn a_proposal_dated_a_little_ahead_is_voted_for_once_the_clock_reaches_it() {
    deterministic::Runner::default().start(|context| async move {
        let parent = Block::genesis(NETWORK, 0);
        assert!(votes(&context, 4, &parent, BLOCK_TIME).await);
        assert!(read(&context) >= BLOCK_TIME);
    });
}

#[test]
fn a_proposal_the_clock_reaches_within_the_view_is_voted_for_at_once() {
    deterministic::Runner::default().start(|context| async move {
        let parent = Block::genesis(NETWORK, 0);
        assert!(votes(&context, 4, &parent, VIEW).await);
        assert!(read(&context) < BLOCK_TIME);
    });
}

#[test]
fn a_proposal_the_clock_does_not_reach_within_the_view_gets_no_vote_and_holds_nothing_up() {
    deterministic::Runner::default().start(|context| async move {
        let parent = Block::genesis(NETWORK, 0);
        for time in [VIEW + BLOCK_TIME, DAY, u64::MAX] {
            for validators in [2, 4] {
                assert!(!votes(&context, validators, &parent, time).await);
            }
        }
        let ahead = Block::genesis(NETWORK, DAY);
        assert!(!votes(&context, 4, &ahead, DAY + BLOCK_TIME).await);
        assert!(read(&context) < BLOCK_TIME);
    });
}

#[test]
fn a_proposal_that_keeps_a_parents_time_ahead_of_the_clock_is_voted_for_at_once() {
    deterministic::Runner::default().start(|context| async move {
        assert!(votes(&context, 4, &Block::genesis(NETWORK, DAY), DAY).await);
        assert!(read(&context) < BLOCK_TIME);
    });
}

/// When each block reached the last validator, and the time it carries, in a network founded at
/// `genesis` whose validators' clocks stand `ahead` of the runtime's.
fn made(seed: u64, genesis: u64, ahead: &[u64], blocks: usize) -> Vec<(u64, u64)> {
    let config = deterministic::Config::default()
        .with_seed(seed)
        .with_timeout(Some(Duration::from_secs(3_600)));
    deterministic::Runner::new(config).start(|context| async move {
        let genesis = Block::genesis(NETWORK, genesis);
        let clock = |ahead: &u64| Clock::ahead(*ahead, Waits::Steady);
        let clocks: Vec<_> = ahead.iter().map(clock).collect();
        let (seats, mut deliveries) = found(&context, &genesis, &clocks).await;
        let mut delivered = deliveries.pop().unwrap();
        let mut made = Vec::new();
        while made.len() < blocks {
            let block = delivered.next().await.unwrap();
            made.push((read(&context), block.time));
        }
        for seat in seats {
            seat.stop().await;
        }
        made
    })
}

fn gaps(made: &[(u64, u64)]) -> Vec<u64> {
    made.windows(2).map(|pair| pair[1].0 - pair[0].0).collect()
}

/// A network one of whose clocks is wrong keeps its pace once each other validator has lost a view
/// at most, and writes no time a right clock does not reach within a view.
fn goes_on(genesis: u64, wrong: u64, right: u64) {
    for validators in [2, 3, 4] {
        let mut ahead = vec![right; validators];
        ahead[0] = wrong;
        let made = made(1, genesis, &ahead, 18);
        let case = format!("{validators} from {genesis}, {wrong} and {right}: {made:?}");
        let views = if validators == 4 {
            0
        } else {
            validators as u64 - 1
        };
        let gaps = gaps(&made);
        let lost = gaps
            .iter()
            .filter(|gap| **gap >= 3 * BLOCK_TIME)
            .sum::<u64>();
        assert!(lost <= views * (VIEW + 3 * BLOCK_TIME), "{case}");
        let after = &gaps[8..];
        assert!(after.iter().all(|gap| *gap < 3 * BLOCK_TIME), "{case}");
        let took = after.iter().sum::<u64>();
        assert!((8 * BLOCK_TIME..15 * BLOCK_TIME).contains(&took), "{case}");
        let bound = |at: u64| genesis.max(right) + at + VIEW;
        assert!(made.iter().all(|(at, time)| *time <= bound(*at)), "{case}");
    }
}

#[test]
fn a_network_founded_a_day_ahead_makes_its_blocks_at_their_pace() {
    for validators in [1, 2, 3, 4] {
        for seed in 0..3 {
            let made = made(seed, DAY, &vec![0; validators], 10);
            let gaps = gaps(&made);
            assert!(made.iter().all(|(_, time)| *time == DAY), "{made:?}");
            let steady = gaps.iter().all(|gap| *gap < 2 * BLOCK_TIME);
            let rested = gaps.iter().sum::<u64>() >= 8 * BLOCK_TIME;
            assert!(steady && rested, "{validators} {seed}: {gaps:?}");
        }
    }
}

#[test]
fn a_clock_a_little_off_holds_nothing_up() {
    for off in [15, 1_500, 20_000] {
        goes_on(0, off, 0);
        goes_on(0, 0, off);
    }
}

#[test]
fn a_clock_far_ahead_costs_a_small_network_one_view_and_no_wrong_time() {
    for off in [60_000, DAY] {
        goes_on(0, off, 0);
    }
}

#[test]
fn a_clock_far_behind_costs_a_small_network_one_view_for_each_other_validator() {
    for off in [60_000, DAY] {
        for genesis in [0, off] {
            goes_on(genesis, 0, off);
        }
    }
}

#[test]
fn a_clock_still_a_day_ahead_that_founded_the_network_holds_nothing_up() {
    goes_on(DAY, DAY, 0);
}

fn blocks_go_on(waits: Waits, corrected: u64) -> bool {
    deterministic::Runner::timed(Duration::from_secs(600)).start(|context| async move {
        let genesis = Block::genesis(NETWORK, 0);
        let clock = Clock::ahead(DAY, waits);
        let mut clocks = vec![Clock::on_time(); 4];
        for set_back in [0, 3] {
            clocks[set_back] = clock.clone();
        }
        let (mut seats, mut deliveries) = found(&context, &genesis, &clocks).await;
        let mut delivered = deliveries.remove(0);
        let corrected = UNIX_EPOCH + Duration::from_millis(corrected);
        context.sleep_until(corrected).await;
        clock.correct();
        seats.remove(2).stop().await;
        let more = async move { while delivered.next().await.unwrap().height < 3 {} };
        let went_on = context.timeout(ON_TIME, more).await.is_ok();
        for seat in seats {
            seat.stop().await;
        }
        went_on
    })
}

/// Whether a fetch a silent peer leaves unanswered is asked again on time once the clock is set
/// back a day, and the fetcher hears of it once more, which has it arm its wait anew.
fn asks_again(waits: Waits) -> bool {
    deterministic::Runner::timed(Duration::from_secs(600)).start(|context| async move {
        let genesis = Block::genesis(NETWORK, 0);
        let clock = Clock::ahead(DAY, waits);
        let [asking, silent] = [1, 2].map(ed25519::PrivateKey::from_seed);
        let oracle = linked(&context, &[asking.public_key(), silent.public_key()]).await;
        let (_, mut asked) = mesh(&oracle, &silent).marshal_lanes().await.backfill;
        let marshal = marshal(
            &clock.drive(context.child("node")),
            &mesh(&oracle, &asking),
            roster(&asking),
            &genesis,
            dating().0,
        )
        .await;
        let ask = || marshal.hint(5, NonEmptyVec::new(silent.public_key()));
        ask();
        asked.recv().await.unwrap();
        clock.correct();
        ask();
        let again = async move { asked.recv().await.unwrap() };
        let asked_again = context.timeout(ON_TIME, again).await.is_ok();
        marshal.stop().await;
        asked_again
    })
}

#[test]
fn a_clock_set_back_as_the_leader_stops_still_skips_its_view_on_time() {
    let corrected = (BLOCK_TIME..BLOCK_TIME + 100)
        .step_by(5)
        .find(|corrected| !blocks_go_on(Waits::Computers, *corrected))
        .expect("a clock set back as the stopped leader's view begins stops the blocks");
    assert!(blocks_go_on(Waits::Steady, corrected), "{corrected}");
}

#[test]
fn a_clock_set_back_while_a_peer_leaves_a_fetch_unanswered_still_asks_again_on_time() {
    assert!(asks_again(Waits::Steady));
    assert!(!asks_again(Waits::Computers), "no wait was set back");
}
