use abi::role::halo::Coordinator;
use header_fixture::key;

use super::*;
use crate::testkit::{FIRST, SECOND, card, founded_by, seated, signed};

#[test]
fn a_card_reads_back_as_its_computer_signed_it() {
    let founding = founded_by(FIRST);
    let read = signed(&founding, 1, FIRST, 2).read().unwrap();
    assert_eq!(read, card(&founding, 1, FIRST, 2));
    let first = read.founding.first_seated().map(|seated| seated.set());
    assert_eq!(first, Some(seated(0, FIRST).set()));
}

#[test]
fn a_card_another_computer_signed_is_unfit() {
    let card = card(&founded_by(FIRST), 1, FIRST, 2);
    assert_eq!(card.sign(&key(3)).read(), Err(Unfit::Signature));
}

#[test]
fn a_computer_that_does_not_run_the_network_has_no_card_of_it() {
    let founding = founded_by(FIRST);
    let unseated = signed(&founding, 1, FIRST, 5);
    assert_eq!(unseated.read(), Err(Unfit::Unseated));
}

#[test]
fn a_card_whose_computers_did_not_sign_its_block_is_unfit() {
    let founding = founded_by(FIRST);
    let mut card = card(&founding, 1, FIRST, 2);
    card.seated = seated(1, SECOND);
    let read = card.sign(&key(2)).read();
    assert!(matches!(read, Err(Unfit::Unfinalized(_))), "{read:?}");
}

#[test]
fn a_card_names_its_network_as_its_first_block_does() {
    let mut card = card(&founded_by(FIRST), 1, FIRST, 2);
    card.founding.network = "elsewhere".into();
    assert_eq!(card.sign(&key(2)).read(), Err(Unfit::Renamed));
}

#[test]
fn a_first_block_that_names_no_computers_says_none() {
    let mut founding = founded_by(FIRST);
    let named = founding.genesis();
    let beginning = founding.beginning.as_mut().unwrap();
    beginning.version = abi::version::Version::Stowed as u64;
    assert_eq!(founding.first_seated(), None);
    assert_ne!(founding.genesis(), named);
    founding.beginning = None;
    assert_eq!(founding.first_seated(), None);
}

#[test]
fn a_cards_link_is_known_by_what_the_card_opens() {
    use crate::goes_by::{GoesBy, Sought};
    let founding = founded_by(FIRST);
    let mut card = card(&founding, 3, SECOND, 2);
    let link = card.link(Lets::OwnDevice, Vec::new()).unwrap();
    assert_eq!(Some(link.network.clone()), founding.id());
    let goes_by = GoesBy {
        genesis: founding.genesis(),
        set: seated(0, SECOND).set(),
    };
    assert_eq!(Sought::from(&link), Sought::Known(goes_by));
    card.founding.network = "Dachshund".into();
    assert_eq!(card.link(Lets::OwnDevice, Vec::new()), None);
}

#[test]
fn a_cards_link_names_the_introducers_that_find_it_or_the_computers_it_is_given_and_never_both() {
    let mut card = card(&founded_by(FIRST), 1, FIRST, 1);
    let introducer = Coordinator {
        key: vec![9; 32],
        at: "introducer.example:9100".into(),
    };
    card.coordinators.list = vec![introducer.clone()];
    let named = |computers: Vec<Computer>| {
        let link = card.link(Lets::OwnDevice, computers).unwrap();
        let brings = link.brings.unwrap();
        (brings.introducers, brings.computers)
    };
    assert_eq!(named(Vec::new()), (vec![introducer], Vec::new()));
    let home = Computer {
        key: key(1).public_key().as_ref().to_vec(),
        at: vec!["192.168.0.7:9100".into()],
    };
    assert_eq!(named(vec![home.clone()]), (Vec::new(), vec![home]));
}
