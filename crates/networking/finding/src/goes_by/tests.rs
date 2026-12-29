use super::*;
use crate::testkit::{FIRST, SECOND, Set, THIRD, computer, founded_by, seated, signed, step};

fn found(epoch: u64, set: Set, since: Trust, steps: Vec<Header>) -> Found {
    Found {
        card: signed(&founded_by(FIRST), epoch, set, 1),
        since,
        steps,
    }
}

fn goes_by(set: Set) -> GoesBy {
    GoesBy {
        genesis: founded_by(FIRST).genesis(),
        set: seated(0, set).set(),
    }
}

#[test]
fn a_set_goes_by_one_digest_at_every_epoch_and_in_every_order() {
    let mut turned = seated(9, FIRST);
    turned.validators.reverse();
    assert_eq!(turned.set(), seated(0, FIRST).set());
    assert_ne!(seated(0, SECOND).set(), seated(0, FIRST).set());
}

#[test]
fn a_card_of_the_set_a_device_goes_by_opens_the_network() {
    let found = found(1, FIRST, seated(1, FIRST), Vec::new());
    let known = found.known_by(&goes_by(FIRST)).unwrap();
    assert_eq!(known.goes_by(), goes_by(FIRST));
}

#[test]
fn a_card_whose_set_follows_on_from_an_earlier_one_opens_the_network() {
    let steps = vec![step(1, SECOND), step(2, THIRD)];
    let found = found(3, THIRD, seated(0, FIRST), steps);
    for set in [FIRST, SECOND, THIRD] {
        let known = found.known_by(&goes_by(set)).unwrap();
        assert_eq!(known.goes_by(), goes_by(THIRD));
    }
}

#[test]
fn a_look_alike_with_the_same_first_block_and_computers_of_its_own_is_strange() {
    let look_alike: Set = &[11, 12, 13, 14];
    let steps = vec![step(1, look_alike)];
    for (since, steps) in [
        (seated(1, look_alike), Vec::new()),
        (seated(0, FIRST), Vec::new()),
        (seated(0, FIRST), steps),
    ] {
        let mut found = found(1, FIRST, since, steps);
        found.card = signed(&founded_by(FIRST), 1, look_alike, 11);
        assert_eq!(found.known_by(&goes_by(FIRST)), Err(Strange::Unfollowed));
    }
}

#[test]
fn a_card_of_another_first_block_is_strange() {
    let mut found = found(1, FIRST, seated(1, FIRST), Vec::new());
    let mut founding = founded_by(FIRST);
    founding.time += 1;
    found.card = signed(&founding, 1, FIRST, 1);
    assert_eq!(found.known_by(&goes_by(FIRST)), Err(Strange::Another));
    let id = founded_by(FIRST).id().unwrap();
    assert_eq!(found.taken_on_its_word(&id), Err(Strange::Another));
}

#[test]
fn a_device_with_the_id_alone_takes_the_set_it_is_told() {
    let found = found(1, SECOND, seated(1, SECOND), Vec::new());
    let id = founded_by(FIRST).id().unwrap();
    let known = found.taken_on_its_word(&id).unwrap();
    assert_eq!(known.goes_by(), goes_by(SECOND));
    let elsewhere = ChainId {
        label: "elsewhere".into(),
        ..id
    };
    assert_eq!(found.taken_on_its_word(&elsewhere), Err(Strange::Another));
}

#[test]
fn a_link_finds_its_network_by_what_it_brings_and_a_bare_one_by_the_id() {
    let found = found(1, SECOND, seated(0, FIRST), vec![step(1, SECOND)]);
    let network = founded_by(FIRST).id().unwrap();
    let GoesBy { genesis, set } = goes_by(FIRST);
    let bare = NetworkLink {
        network: network.clone(),
        brings: None,
    };
    let own = ducklink::Brings {
        lets: ducklink::Lets::OwnDevice,
        genesis,
        set,
        introducers: Vec::new(),
        computers: Vec::new(),
    };
    let shown = NetworkLink {
        network: network.clone(),
        brings: Some(own),
    };
    let asked = |link: &NetworkLink| match Sought::from(link).ask() {
        Ask::Find { network, since } => (network, since),
        other => panic!("{other:?}"),
    };
    let ChainId { label, salt } = network;
    assert_eq!(asked(&bare), (Named::Id { label, salt }, None));
    assert_eq!(asked(&shown), (Named::Whole(genesis), Some(set)));
    for link in [&bare, &shown] {
        let known = Sought::from(link).opened(&found).unwrap();
        assert_eq!(known.goes_by(), goes_by(SECOND));
    }
}

#[test]
fn a_computer_that_gives_another_ones_card_runs_no_network() {
    let found = found(1, FIRST, seated(1, FIRST), Vec::new());
    let sought = Sought::Known(goes_by(FIRST));
    assert!(sought.opened_by(&found, &computer(1)).is_ok());
    for other in [2, 11] {
        let passed_on = sought.opened_by(&found, &computer(other));
        assert_eq!(passed_on, Err(Strange::PassedOn));
    }
}
