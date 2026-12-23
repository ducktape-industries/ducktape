//! A node whose state went back to an earlier block than its marshal and its votes had reached. The
//! marshal hands it every block after its own once more, and the node votes in no epoch before it is
//! past what it had finalized and what it had voted on.
use std::sync::Arc;
use std::time::Duration;

use commonware_cryptography::{Signer as _, ed25519};
use commonware_p2p::simulated;
use commonware_runtime::{Quota, Runner as _, Supervisor as _, deterministic};
use commonware_utils::acknowledgement::{Acknowledgement as _, Exact};
use commonware_utils::ordered::Set;
use commonware_utils::{NZU32, NZUsize};
use consensus::{
    Ancestry, Anchor, Cadence, Certificate, Chain, EngineMux, Finalized, Marshal, Membership,
    Network, Roster, SimMesh, Standing, Stores, Timeouts, Transport, Vouched,
};
use futures::StreamExt as _;
use futures::channel::mpsc;
use node::{Block, Settled};

const NETWORK: &[u8] = b"behind";
const NAME: &str = "behind";
const EPOCH_LENGTH: u64 = 4;

type Ctx = deterministic::Context;

#[derive(Clone)]
struct Taking(mpsc::UnboundedSender<(Arc<Block>, Exact)>);

impl Chain for Taking {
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
        let _ = self.0.unbounded_send((block, ack));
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

async fn ran(context: Ctx, stores: Stores, anchor: Anchor, tip: &Block, until: u64) -> Ran {
    let network = network();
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
    let reached = network.epoch_after(tip.height);
    let roster = Roster::new(NETWORK.to_vec(), Some(key()), move |epoch| {
        let recorded = epoch <= reached;
        recorded.then(|| Set::try_from(vec![key().public_key()]).unwrap())
    });
    let (taking, mut taken) = mpsc::unbounded();
    let marshal = Marshal::start(
        context.child("marshal"),
        stores,
        &network,
        roster.clone(),
        anchor,
        Transport {
            me: key().public_key(),
            provider: mesh.provider(),
            blocker: mesh.blocker(),
            lanes: mesh.marshal_lanes().await,
        },
        Taking(taking.clone()),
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
        NAME.to_owned(),
        network.clone(),
        roster,
        mux,
        &marshal,
        Taking(taking),
    );
    let validators = vec![key().public_key().as_ref().to_vec()];
    let root = abi::Root([0; 32]);
    let first = membership
        .seat(tip.tip(), root, &validators, cadence())
        .await
        .unwrap();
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
            let standing = membership
                .seat(block.tip(), root, &validators, cadence())
                .await;
            ran.seated.push((at, standing.unwrap()));
        }
        if network.opens_an_epoch(at) {
            ran.opened = marshal.certificate(at).await;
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
