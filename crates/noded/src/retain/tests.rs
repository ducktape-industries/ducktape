use abi::carrier::{self, halo};
use abi::role::halo::{Grants, Slot};
use abi::{Outcome, reason};
use fixture_halo::Op;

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
