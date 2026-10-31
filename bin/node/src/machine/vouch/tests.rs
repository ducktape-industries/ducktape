use light::StateProof;

use super::*;

const VALUE: &[u8] = &[18, 0, 0, 0, 0, 0, 0, 0];

fn written(value: &[u8]) -> Found {
    Found::Written {
        value: value.to_vec(),
        proof: StateProof {
            location: 3,
            proof: Vec::new(),
        },
    }
}

#[test]
fn the_value_the_node_named_holds_whenever_the_close_was() {
    assert_eq!(judged(Some(&written(VALUE)), VALUE, false), Verdict::Held);
    assert_eq!(judged(Some(&written(VALUE)), VALUE, true), Verdict::Held);
}

#[test]
fn a_spent_page_goes_on_where_it_stopped() {
    assert_eq!(
        judged(Some(&Found::Before(9)), VALUE, true),
        Verdict::Before(9)
    );
}

#[test]
fn a_close_before_the_call_that_holds_no_such_write_waits_for_the_next() {
    for found in [
        None,
        Some(Found::Absent),
        Some(Found::Unheld),
        Some(written(b"other")),
    ] {
        assert_eq!(judged(found.as_ref(), VALUE, false), Verdict::Early);
    }
}

#[test]
fn a_close_after_the_call_that_holds_no_such_write_is_forged() {
    for found in [None, Some(Found::Absent), Some(written(b"other"))] {
        assert_eq!(judged(found.as_ref(), VALUE, true), Verdict::Forged);
    }
}

#[test]
fn a_close_holds_the_call_from_the_block_egress_made_it_in() {
    assert!(!holds_the_call(1165310, 1165311));
    assert!(holds_the_call(1165311, 1165311));
    assert!(holds_the_call(1165312, 1165311));
}

#[test]
fn a_close_the_node_does_not_hold_waits_for_the_next_and_is_never_forged() {
    assert_eq!(judged(Some(&Found::Unheld), VALUE, true), Verdict::Early);
    assert_eq!(judged(Some(&Found::Unheld), VALUE, false), Verdict::Early);
}

#[test]
fn a_refusal_names_what_the_node_answered() {
    assert_eq!(answered(None), "no row");
    assert_eq!(answered(Some(&Found::Absent)), "absent");
    assert_eq!(answered(Some(&Found::Unheld)), "unheld");
    assert_eq!(answered(Some(&Found::Before(9))), "before 9");
    assert_eq!(answered(Some(&written(&[0x26, 0]))), "the value 2600");
}

fn trust(network: &str, epoch_length: u64, epoch: u64) -> Trust {
    Trust {
        network: network.to_owned(),
        epoch_length,
        epoch,
        validators: vec![vec![7; 32]],
    }
}

#[test]
fn a_page_goes_on_only_under_the_close_it_began_on() {
    assert!(paged_on(None, 1173823));
    assert!(paged_on(Some((1173759, 40)), 1173759));
    assert!(!paged_on(Some((1173759, 40)), 1173823));
}

#[test]
fn a_page_goes_on_only_when_it_goes_back() {
    assert!(goes_back(None, 40));
    assert!(goes_back(Some(40), 12));
    assert!(!goes_back(Some(40), 40));
    assert!(!goes_back(Some(40), 41));
}

#[test]
fn a_later_kept_trust_of_the_same_network_outlives_the_configured_one() {
    let configured = trust("duckpond", 64, 5);
    let later = trust("duckpond", 64, 9);
    assert_eq!(kept_trust(configured.clone(), Some(later.clone())), later);
    for kept in [
        None,
        Some(trust("duckpond", 64, 5)),
        Some(trust("duckpond", 64, 4)),
        Some(trust("other", 64, 9)),
        Some(trust("duckpond", 32, 9)),
    ] {
        assert_eq!(kept_trust(configured.clone(), kept), configured);
    }
}

#[test]
fn a_moved_trust_is_kept_for_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let kept = dir.path().join("light.trust");
    let settings = LightSettings {
        network: "duckpond".to_owned(),
        epoch_length: 64,
        epoch: 5,
        validators: vec![hex::encode([7; 32])],
    };
    let vouching = Vouching::of(&settings, kept.clone()).unwrap();
    assert_eq!(vouching.trusted().unwrap(), trust("duckpond", 64, 5));
    vouching.moved(trust("duckpond", 64, 9)).unwrap();
    vouching.moved(trust("duckpond", 64, 7)).unwrap();
    let restarted = Vouching::of(&settings, kept).unwrap();
    assert_eq!(restarted.trusted().unwrap(), trust("duckpond", 64, 9));
}
