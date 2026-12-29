use abi::open::Open;

use super::*;
use crate::testkit::{FIRST, founded_by, signed};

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
    ];
    for ask in asks {
        let told = Open::of(&ask);
        assert_eq!(told.read(), Some(ask));
    }
    assert_eq!(Open::<Ask>::carried(vec![250, 1, 2]).read(), None);
}
