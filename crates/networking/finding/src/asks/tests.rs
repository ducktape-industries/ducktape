use abi::open::Open;

use super::*;
use crate::browser::Offer;
use crate::testkit::{FIRST, founded_by, signed};

fn offered() -> Offered {
    let offer = Offer {
        network: "home-1234abcd".into(),
        sdp: "v=0".into(),
    };
    Offered {
        scheme: abi::Scheme::Ed25519,
        key: vec![7; 32],
        offer: Open::of(&offer),
        signature: vec![9; 64],
    }
}

#[test]
fn an_ask_reads_back_and_one_of_a_later_kind_reads_as_none() {
    let asks = [
        Ask::Register {
            card: signed(&founded_by(FIRST), 1, FIRST, 1),
            steps: Vec::new(),
        },
        Ask::Find {
            network: Named::Whole([7; 32]),
            since: None,
        },
        Ask::Carry {
            network: [7; 32],
            computer: vec![1; 32],
        },
        Ask::Carried,
        Ask::Forget {
            network: [7; 32],
            steps: Vec::new(),
        },
        Ask::Meet {
            network: [7; 32],
            computer: vec![1; 32],
            offered: offered(),
        },
        Ask::Offered(offered()),
        Ask::Seen {
            at: "203.0.113.7:5000".parse().unwrap(),
        },
    ];
    for ask in asks {
        let told = Open::of(&ask);
        assert_eq!(told.read(), Some(ask));
    }
    assert_eq!(Open::<Ask>::carried(vec![250, 1, 2]).read(), None);
}

#[test]
fn a_registration_of_a_network_that_did_not_choose_to_be_found_does_not_read() {
    let card = signed(&founded_by(FIRST), 1, FIRST, 1);
    let mut unchosen = vec![0];
    unchosen.extend(abi::encode(&(card, Vec::<Header>::new())));
    assert_eq!(Open::<Ask>::carried(unchosen).read(), None);
}
