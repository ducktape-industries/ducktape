use abi::carrier::{self, halo};
use abi::reason;
use abi::role::halo::{Grants, Slot};

use super::placed;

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
