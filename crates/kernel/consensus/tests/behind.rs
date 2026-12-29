//! A node whose state went back to an earlier block than its marshal and its votes had reached. The
//! marshal hands it every block after its own once more, and the node votes in no epoch before it is
//! past what it had finalized and what it had voted on. A node that took over a later state is handed
//! that state's block next, and none between. A node whose power was cut keeps every block it took,
//! and makes the next one on them. A validator alone in its network goes on with its blocks at once,
//! whatever moment it was stopped at.
use std::sync::Arc;
use std::time::Duration;

use chain_frame::block::{Block, Form, Settled};
use chain_frame::finalized::{Anchor, Certificate, OwnBlocks as _, Vouched};
use commonware_cryptography::{Signer as _, ed25519};
use commonware_p2p::simulated;
use commonware_runtime::{Clock as _, Quota, Runner as _, Supervisor as _, deterministic};
use commonware_utils::acknowledgement::{Acknowledgement as _, Exact};
use commonware_utils::ordered::Set;
use commonware_utils::{NZU32, NZUsize};
use consensus::{
    Ancestry, Arrived, Cadence, Chain, EngineMux, Finalized, Marshal, Membership, Network, Roster,
    SimMesh, Standing, Stores, Timeouts, Transport,
};
use futures::StreamExt as _;
use futures::channel::mpsc;

const NETWORK: &[u8] = b"behind";
const NAME: &str = "behind";
const EPOCH_LENGTH: u64 = 4;

type Ctx = deterministic::Context;

/// Tells a test of each height proposed, of each block handed on and of each height the network
/// finalized.
#[derive(Clone)]
struct Taking {
    proposed: mpsc::UnboundedSender<u64>,
    blocks: mpsc::UnboundedSender<Handed>,
    heights: mpsc::UnboundedSender<u64>,
}

impl Chain for Taking {
    async fn form(&self, _: u64) -> Option<Form> {
        Some(Form::Headed)
    }

    async fn propose(
        &mut self,
        parent: Arc<Block>,
        _: impl Ancestry<Block>,
        time: u64,
    ) -> Option<Block> {
        let block = Block::next(parent.tip(), time, Vec::new());
        let _ = self.proposed.unbounded_send(block.height);
        Some(block)
    }

    fn deliver(&mut self, block: Arc<Block>, ack: Exact) {
        let _ = self.blocks.unbounded_send((block, ack));
    }

    fn finalized(&mut self, height: u64) {
        let _ = self.heights.unbounded_send(height);
    }
}

fn key() -> ed25519::PrivateKey {
    ed25519::PrivateKey::from_seed(1)
}

fn genesis() -> Block {
    Block::genesis(NETWORK, 0)
}

fn network() -> Network {
    Network {
        epoch_length: EPOCH_LENGTH,
    }
}

fn cadence() -> Cadence {
    Cadence::new(Duration::from_millis(1_000), Timeouts::default()).unwrap()
}

struct Ran {
    first: Standing,
    seated: Vec<(u64, Standing)>,
    blocks: Vec<Block>,
    opened: Option<Certificate>,
    processed: Option<u64>,
}

type Peer = ed25519::PublicKey;

type Seats = Membership<
    Ctx,
    simulated::Sender<Peer, Ctx>,
    simulated::Receiver<Peer>,
    simulated::Control<Peer, Ctx>,
    Taking,
>;

type Handed = (Arc<Block>, Exact);

struct Running {
    marshal: Marshal,
    membership: Seats,
    proposals: mpsc::UnboundedReceiver<u64>,
    taken: mpsc::UnboundedReceiver<Handed>,
    finalized: mpsc::UnboundedReceiver<u64>,
}

async fn running(context: &Ctx, stores: Stores, anchor: Anchor, reached: u64) -> Running {
    let (simulated, oracle) = simulated::Network::new_with_peers(
        context.child("network"),
        simulated::Config {
            max_size: 1 << 20,
            disconnect_on_block: true,
            max_peers_per_set: NZUsize!(16),
            tracked_peer_sets: NZUsize!(1),
        },
        vec![key().public_key()],
    )
    .await;
    simulated.start();
    let mesh = SimMesh::new(oracle, key().public_key(), Quota::per_second(NZU32!(1024)));
    let roster = Roster::new(NETWORK.to_vec(), Some(key()), move |epoch| {
        let recorded = epoch <= reached;
        recorded.then(|| Set::try_from(vec![key().public_key()]).unwrap())
    });
    let (proposed, proposals) = mpsc::unbounded();
    let (blocks, taken) = mpsc::unbounded();
    let (heights, finalized) = mpsc::unbounded();
    let taking = Taking {
        proposed,
        blocks,
        heights,
    };
    let marshal = Marshal::start(
        context.child("marshal"),
        stores,
        &network(),
        roster.clone(),
        anchor,
        Transport {
            me: key().public_key(),
            provider: mesh.provider(),
            blocker: mesh.blocker(),
            lanes: mesh.marshal_lanes().await,
            arrived: Arrived::default(),
        },
        taking.clone(),
    )
    .await
    .unwrap();
    let mux = EngineMux::start(
        context.child("lanes"),
        mesh.engine_channels().await,
        mesh.blocker(),
    );
    let membership = Membership::new(
        context.child("membership"),
        NAME.to_owned(),
        network(),
        roster,
        mux,
        &marshal,
        taking,
    );
    Running {
        marshal,
        membership,
        proposals,
        taken,
        finalized,
    }
}

async fn seated(membership: &mut Seats, tip: &Block) -> Standing {
    let validators = [key().public_key().as_ref().to_vec()];
    let root = abi::Root([0; 32]);
    let seating = membership.seat(tip.tip(), root, &validators, cadence());
    seating.await.unwrap()
}

async fn ran(context: Ctx, stores: Stores, anchor: Anchor, tip: &Block, until: u64) -> Ran {
    let network = network();
    let reached = network.epoch_after(tip.height);
    let Running {
        marshal,
        mut membership,
        mut taken,
        ..
    } = running(&context, stores, anchor, reached).await;
    let first = seated(&mut membership, tip).await;
    let mut ran = Ran {
        first,
        seated: Vec::new(),
        blocks: Vec::new(),
        opened: None,
        processed: marshal.processed().await,
    };
    let mut at = tip.height;
    while at < until {
        let (block, ack) = taken.next().await.expect("the marshal hands on blocks");
        let founding = block.height == 0;
        if founding {
            ack.acknowledge();
            continue;
        }
        assert_eq!(block.height, at + 1);
        at = block.height;
        let seats = network.closes_an_epoch(at) || membership.caught_up(at);
        if seats {
            ran.seated.push((at, seated(&mut membership, &block).await));
        }
        if network.opens_an_epoch(at) {
            ran.opened = marshal.reader().certificate(at).await;
        }
        ran.blocks.push(Block::clone(&block));
        ack.acknowledge();
    }
    membership.stop().await;
    marshal.stop().await;
    ran
}

#[test]
fn a_state_at_an_earlier_block_takes_the_blocks_after_it_before_the_node_votes() {
    deterministic::Runner::default().start(|context| async move {
        let anchor = Anchor::Genesis(genesis());
        let stores = Stores::alone(NAME, 0);
        let founded = genesis();
        let first = context.child("first");
        let whole = ran(first, stores, anchor.clone(), &founded, 7).await;
        assert_eq!(whole.first, Standing::Validator);

        let stores = Stores::alone(NAME, 2);
        let tip = &whole.blocks[1];
        let again = ran(context.child("second"), stores, anchor, tip, 12).await;
        assert_eq!(again.first, Standing::CatchingUp);
        assert_eq!(again.blocks[..5], whole.blocks[2..]);
        let voted = again
            .seated
            .iter()
            .find(|(_, standing)| *standing == Standing::Validator);
        let (from, _) = voted.expect("the node votes again");
        assert!(*from >= 7, "the node votes from block {from}");
        let waited = again.seated.iter().filter(|(at, _)| at < from);
        assert!(waited.clone().count() > 0);
        assert!(
            waited
                .into_iter()
                .all(|(_, standing)| *standing == Standing::CatchingUp)
        );
    });
}

#[test]
fn a_marshal_that_lost_its_stores_goes_on_from_a_state_before_the_epoch_it_was_anchored_in() {
    deterministic::Runner::default().start(|context| async move {
        let stores = Stores::alone(NAME, 0);
        let anchor = Anchor::Genesis(genesis());
        let whole = ran(context.child("first"), stores, anchor, &genesis(), 13).await;
        let anchor = Anchor::Finalized(whole.opened.expect("the block that opened epoch 3"));

        let stores = Stores::alone("emptied", 2);
        let tip = &whole.blocks[1];
        let emptied = ran(context.child("second"), stores, anchor, tip, 2).await;
        assert_eq!(
            emptied.first,
            Standing::CatchingUp,
            "the votes of epoch 0 are gone"
        );
        assert_eq!(emptied.processed, Some(2));
    });
}

#[test]
fn a_node_whose_power_was_cut_keeps_every_block_it_took_and_goes_on_from_the_newest() {
    let took = 2 * EPOCH_LENGTH - 2;
    let runner = deterministic::Runner::default();
    let (blocks, left) = runner.start_and_recover(|context| async move {
        let stores = Stores::alone(NAME, 0);
        let Running {
            marshal,
            mut membership,
            mut taken,
            ..
        } = running(&context, stores, Anchor::Genesis(genesis()), 0).await;
        seated(&mut membership, &genesis()).await;
        let mut blocks = vec![genesis()];
        while blocks.len() as u64 <= took {
            let (block, ack) = taken.next().await.unwrap();
            if network().closes_an_epoch(block.height) {
                seated(&mut membership, &block).await;
            }
            if block.height > 0 {
                blocks.push(Block::clone(&block));
            }
            ack.acknowledge();
        }
        drop(marshal);
        blocks
    });
    deterministic::Runner::from(left).start(|context| async move {
        let tip = &blocks[took as usize];
        let stores = Stores::alone(NAME, tip.height);
        let Running {
            marshal,
            mut membership,
            mut taken,
            ..
        } = running(&context, stores, Anchor::Genesis(genesis()), 1).await;
        assert_eq!(seated(&mut membership, tip).await, Standing::Validator);
        let settled = marshal.processed().await;
        assert_eq!(settled, Some(EPOCH_LENGTH - 1), "the epoch's close");
        for height in EPOCH_LENGTH..=tip.height {
            let (block, ack) = taken.next().await.unwrap();
            assert_eq!(*block, blocks[height as usize]);
            ack.acknowledge();
        }
        let (next, _ack) = taken.next().await.unwrap();
        assert!(next.links_to(tip.tip()));
        membership.stop().await;
        marshal.stop().await;
    });
}

#[test]
fn a_marshal_told_of_a_later_state_the_node_took_over_hands_on_that_states_block_next() {
    deterministic::Runner::default().start(|context| async move {
        let stores = Stores::alone(NAME, 0);
        let Running {
            marshal,
            mut membership,
            mut taken,
            finalized,
            ..
        } = running(&context, stores, Anchor::Genesis(genesis()), 0).await;
        assert_eq!(
            seated(&mut membership, &genesis()).await,
            Standing::Validator
        );
        let (mut stands_at, mut unacknowledged) = taken.next().await.unwrap();
        if stands_at.height == 0 {
            unacknowledged.acknowledge();
            (stands_at, unacknowledged) = taken.next().await.unwrap();
        }
        assert_eq!(stands_at.height, 1);

        let later = EPOCH_LENGTH - 1;
        let went_on = finalized
            .any(|height| std::future::ready(height == later))
            .await;
        assert!(went_on, "the network finalizes past where the node stands");
        let taken_over = marshal.reader().certificate(later).await.unwrap();
        membership.goes_on_from(taken_over);
        let (next, ack) = taken.next().await.unwrap();
        assert_eq!(next.height, later);
        drop(unacknowledged);
        assert!(marshal.reader().block(1).await.is_some());
        let held = marshal.held();
        assert!(held.whole_from(later) <= 1, "what it held before stays");

        seated(&mut membership, &next).await;
        ack.acknowledge();
        let (after, _last) = taken.next().await.unwrap();
        assert_eq!(after.height, later + 1);
        membership.stop().await;
        marshal.stop().await;
    });
}

#[test]
fn a_nodes_own_blocks_vouch_for_a_state_whose_block_they_hold_and_whose_root_they_carry() {
    deterministic::Runner::default().start(|context| async move {
        let first = Block::next(genesis().tip(), 1, Vec::new());
        let second = Block::next(first.tip(), 2, Vec::new());
        let mut third = Block::next(second.tip(), 3, Vec::new());
        let root = abi::Root([7; 32]);
        third.settle(Settled {
            height: first.height,
            root: root.0,
        });
        third.form = Form::Headed;
        let runtime = std::path::Path::new("no mark");
        let own = Finalized::open(&context, NAME, runtime).await.unwrap();
        let own = own.keep(&[first.clone(), second.clone(), third]).await;
        assert!(own.holds(1, 3));
        assert!(!own.holds(1, 4));

        let elsewhere = Block::next(genesis().tip(), 9, Vec::new());
        let said = [
            (first.tip(), root, Vouched::Held),
            (
                first.tip(),
                abi::Root([8; 32]),
                Vouched::Apart { expected: root },
            ),
            (second.tip(), abi::Root([8; 32]), Vouched::Held),
            (elsewhere.tip(), root, Vouched::Unheld),
            (genesis().tip(), root, Vouched::Unheld),
        ];
        for (tip, root, vouched) in said {
            assert_eq!(own.vouched(tip, root).await, vouched);
        }
        own.close().await;
    });
}

/// The next block after `tip`, taken as the node's state takes it.
async fn next(running: &mut Running, tip: &Block) -> Block {
    loop {
        let (block, ack) = running.taken.next().await.unwrap();
        let height = block.height;
        let held = height <= tip.height;
        let seats = network().closes_an_epoch(height) || running.membership.caught_up(height);
        if seats && !held {
            seated(&mut running.membership, &block).await;
        }
        ack.acknowledge();
        if !held {
            return Block::clone(&block);
        }
    }
}

/// A validator alone in its network whose state took every block up to the one at `height`, which it
/// answers.
async fn alone(context: &Ctx, height: u64) -> (Running, Block) {
    let stores = Stores::alone(NAME, 0);
    let mut running = running(context, stores, Anchor::Genesis(genesis()), 0).await;
    let mut tip = genesis();
    seated(&mut running.membership, &tip).await;
    while tip.height < height {
        tip = next(&mut running, &tip).await;
    }
    (running, tip)
}

/// Lets the validator go on until `moment` after it proposed the block at `height`.
async fn proposed(context: &Ctx, running: &mut Running, height: u64, moment: Duration) {
    while running.proposals.next().await != Some(height) {}
    context.sleep(moment).await;
}

async fn stopped(running: Running) {
    running.membership.stop().await;
    running.marshal.stop().await;
}

/// How long the validator takes from its start at `tip` to its second block above it.
async fn goes_on(context: &Ctx, tip: &Block) -> Duration {
    let started = context.current();
    let stores = Stores::alone(NAME, tip.height);
    let reached = network().epoch_after(tip.height);
    let mut running = running(context, stores, Anchor::Genesis(genesis()), reached).await;
    seated(&mut running.membership, tip).await;
    let first = next(&mut running, tip).await;
    next(&mut running, &first).await;
    let waited = context.current().duration_since(started).unwrap();
    stopped(running).await;
    waited
}

/// Stops a validator alone in its network at each step, a millisecond each, after it proposed the
/// block above `height`, for one inside an epoch and for the one that closes it. `again` answers how
/// long the validator then takes to go on, and whether that was the last step.
fn goes_on_from_every_step(again: impl Fn(u64, Duration) -> (Duration, bool)) {
    let two_blocks = Duration::from_secs(3);
    for height in [EPOCH_LENGTH + 1, 2 * EPOCH_LENGTH - 2] {
        for step in 0.. {
            let (waited, last) = again(height, Duration::from_millis(step));
            assert!(
                waited <= two_blocks,
                "above block {height}, stopped after {step} steps: {waited:?}"
            );
            if last {
                break;
            }
        }
    }
}

#[test]
fn a_validator_alone_goes_on_at_once_whatever_step_it_stopped_at() {
    goes_on_from_every_step(|height, step| {
        deterministic::Runner::default().start(|context| async move {
            let first = context.child("first");
            let (mut running, tip) = alone(&first, height).await;
            proposed(&first, &mut running, height + 1, step).await;
            let handed = running.taken.try_recv().is_ok();
            stopped(running).await;
            let waited = goes_on(&context.child("second"), &tip).await;
            (waited, handed)
        })
    });
}

#[test]
fn a_validator_alone_goes_on_at_once_whatever_step_its_power_was_cut_at() {
    goes_on_from_every_step(|height, step| {
        let runner = deterministic::Runner::default();
        let ((tip, handed), left) = runner.start_and_recover(|context| async move {
            let (mut running, tip) = alone(&context, height).await;
            proposed(&context, &mut running, height + 1, step).await;
            (tip, running.taken.try_recv().is_ok())
        });
        let runner = deterministic::Runner::from(left);
        let waited = runner.start(|context| async move { goes_on(&context, &tip).await });
        (waited, handed)
    });
}

/// A writer that ends while it applies a block lets the block go, and the node votes on until its
/// stop reaches the engine.
#[test]
fn a_validator_alone_goes_on_at_once_whose_state_ended_a_block_before_it_stopped() {
    goes_on_from_every_step(|height, step| {
        deterministic::Runner::timed(Duration::from_secs(120)).start(|context| async move {
            let first = context.child("first");
            let (mut running, tip) = alone(&first, height - 1).await;
            drop(running.taken.next().await);
            proposed(&first, &mut running, height + 1, step).await;
            let mut finalized = std::iter::from_fn(|| running.finalized.try_recv().ok());
            let kept = finalized.any(|newest| newest > height);
            stopped(running).await;
            let waited = goes_on(&context.child("second"), &tip).await;
            (waited, kept)
        })
    });
}

/// A marshal cut off before the validator's vote for a block leaves the vote and not the block, as
/// a killed node may.
#[test]
fn a_validator_alone_goes_on_at_once_without_a_block_it_voted_for_and_lost() {
    let voted_and_notarized = Duration::from_millis(10);
    goes_on_from_every_step(|height, step| {
        deterministic::Runner::timed(Duration::from_secs(120)).start(|context| async move {
            let first = context.child("first");
            let (mut running, tip) = alone(&first, height).await;
            proposed(&first, &mut running, height + 1, Duration::ZERO).await;
            drop(running.marshal);
            first.sleep(step).await;
            running.membership.stop().await;
            let waited = goes_on(&context.child("second"), &tip).await;
            (waited, step == voted_and_notarized)
        })
    });
}

#[test]
fn a_marshal_keeps_what_its_engine_finalizes_past_a_block_the_state_let_go_of() {
    deterministic::Runner::timed(Duration::from_secs(120)).start(|context| async move {
        let (mut running, _) = alone(&context, EPOCH_LENGTH).await;
        drop(running.taken.next().await);
        let later = 2 * EPOCH_LENGTH - 1;
        let mut finalized = running.finalized;
        while finalized.next().await != Some(later) {}
        assert!(running.marshal.reader().block(later).await.is_some());
        running.membership.stop().await;
        running.marshal.stop().await;
    });
}
