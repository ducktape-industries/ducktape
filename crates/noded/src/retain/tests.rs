use std::collections::VecDeque;
use std::sync::Mutex;

use abi::carrier::{self, halo};
use abi::role::halo::{Grants, Slot};
use abi::{Outcome, reason};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use fixture_halo::Op;
use futures::StreamExt as _;
use node_client::wire::Status;
use node_client::{BlobsHeld, Error, HoldSource, Holder, Holding};
use tokio::sync::{mpsc, watch};

use super::{placed, placed_on};
use crate::turns::tests::stranger;
use crate::view::tests::{Hosted, hosted_without_access};

fn slots(slots: Vec<halo::Granted>) -> Vec<u8> {
    abi::encode(&carrier::Answer::Halo(halo::Answer::Slots {
        slots,
        next: None,
    }))
}

#[test]
fn a_node_the_halo_role_places_a_slot_on_holds() {
    let slot = Slot {
        id: 1,
        node: vec![7; 32],
        program: "compute".to_owned(),
        folder: None,
        by: 21,
        since: 4,
    };
    let granted = halo::Granted {
        slot,
        grants: Grants::default(),
    };
    assert!(matches!(placed(&slots(vec![granted])), Ok(true)));
}

async fn holds(hosted: &Hosted, node: &[u8]) -> bool {
    let state = hosted.host.snapshot().unwrap();
    let holding = placed_on(&stranger(), state, 0, node.to_vec()).await;
    holding.unwrap().unwrap()
}

fn all_applied(block: &host::Applied) {
    for receipt in &block.submissions {
        assert!(
            matches!(receipt.outcome, Outcome::Applied { .. }),
            "{receipt:?}"
        );
    }
}

#[test]
fn a_strangers_node_holds_once_any_account_claimed_it_and_placed_a_program_on_it() {
    hosted_without_access(|mut hosted| async move {
        let stranger = vec![7; 32];
        let owner = 1;
        let register = carrier::Act::Halo(halo::Act::Register { owner });
        let registers = vec![(carrier::PROGRAM, abi::encode(&register))];
        all_applied(&hosted.apply_signed(stranger.clone(), 1, registers).await);
        assert!(!holds(&hosted, &stranger).await);

        let claim = Op::Claim {
            node: stranger.clone(),
        };
        let place = Op::PlaceOn {
            node: stranger.clone(),
            program: "compute".to_owned(),
        };
        let takes = vec![("halo", abi::encode(&claim)), ("halo", abi::encode(&place))];
        all_applied(&hosted.apply(2, takes).await);
        assert!(holds(&hosted, &stranger).await);
    });
}

#[test]
fn a_node_the_halo_role_places_no_slot_on_does_not_hold() {
    assert!(matches!(placed(&slots(Vec::new())), Ok(false)));
}

#[test]
fn another_answer_to_slots_is_refused_as_unchecked() {
    let lanes = abi::encode(&carrier::Answer::Halo(halo::Answer::Lanes(Vec::new())));
    let Err(refusal) = placed(&lanes) else {
        panic!("an answer that is not Slots decides nothing");
    };
    assert_eq!(refusal.reason, reason::WRONG_STATE);
}

const TIP: u64 = 10;

struct Answers(Mutex<VecDeque<node_client::Result<BlobsHeld>>>);

impl HoldSource for Answers {
    async fn status(&self) -> node_client::Result<Status> {
        Ok(Status {
            network: "n".to_owned(),
            time: 0,
            block_time_ms: 1000,
            epoch_length: 64,
            height: TIP,
            tip: [TIP as u8; 32],
            root: abi::Root([0; 32]),
            epoch: 0,
            identity: Vec::new(),
            contract: 0,
            genesis: [0; 32],
            roles: abi::Roles::default(),
        })
    }

    async fn hold_blobs(&self, _: &node::Frame) -> node_client::Result<BlobsHeld> {
        let next = self.0.lock().unwrap().pop_front();
        next.expect("the test scripted an answer for every hold asked")
    }
}

/// A node whose source did not answer its hold, and answers the one it asks for after `wakes`.
async fn asks_again_after(wakes: impl FnOnce(&watch::Sender<u64>, &watch::Sender<u64>)) {
    let heights = futures::stream::pending().boxed();
    let held = BlobsHeld {
        reaches: None,
        heights,
    };
    let source = Answers(Mutex::new([Err(Error::Short), Ok(held)].into()));
    let key = PrivateKey::from_seed(7);
    let holder = Holder {
        source: &source,
        key: &key,
        network: b"n",
    };
    let (_stands, tips) = watch::channel(TIP);
    let (goes_on, finalized) = watch::channel(TIP);
    let (links, moves) = watch::channel(0);
    let (tell, mut told) = mpsc::unbounded_channel();
    let tell = |holding: Holding<'_>| {
        let said = match holding {
            Holding::Held { from, .. } => Some(from),
            Holding::Unheld { .. } => None,
        };
        tell.send(said).unwrap();
    };
    let script = async {
        assert_eq!(told.recv().await, Some(None), "the source did not answer");
        wakes(&goes_on, &links);
        assert_eq!(told.recv().await, Some(Some(TIP)));
    };
    tokio::select! {
        () = super::held_from(holder, tips, finalized, moves, tell) => panic!("the network went on"),
        () = script => {}
    }
}

#[tokio::test]
async fn a_node_that_stands_still_asks_again_for_a_hold_it_lost_as_its_network_goes_on() {
    asks_again_after(|goes_on, _| goes_on.send(TIP + 1).unwrap()).await;
}

#[tokio::test]
async fn a_node_that_hears_of_no_block_asks_again_for_a_hold_it_lost_as_a_members_link_moves() {
    asks_again_after(|_, links| links.send(1).unwrap()).await;
}
