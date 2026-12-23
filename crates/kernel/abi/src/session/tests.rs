use super::{Event, Floors, Input, Sent, in_turn, take_turn};
use crate::Scheme;

const PLAYER: u64 = 5;

fn runs(floors: &mut Floors, tick: u64, event: Event) {
    let account = PLAYER;
    take_turn(floors, tick, &Input { account, event });
}

fn sent(seq: u64) -> Event {
    Event::Sent(Sent {
        seq,
        body: Vec::new(),
        scheme: Scheme::Ed25519,
        key: Vec::new(),
        proof: Vec::new(),
    })
}

#[test]
fn an_input_runs_once_in_the_stay_it_was_numbered_in() {
    let mut floors = Floors::new();
    assert!(!in_turn(&floors, 10, PLAYER, 10), "not in the room");
    runs(&mut floors, 10, Event::Joined);
    assert!(!in_turn(&floors, 12, PLAYER, 9), "signed before it joined");
    assert!(!in_turn(&floors, 12, PLAYER, 13), "numbered past its tick");
    assert!(in_turn(&floors, 12, PLAYER, 11));
    runs(&mut floors, 12, sent(11));
    assert!(!in_turn(&floors, 13, PLAYER, 11), "ran already");
    assert!(in_turn(&floors, 13, PLAYER, 12));
    runs(&mut floors, 20, Event::Left);
    assert_eq!(floors, Floors::new(), "nothing is kept of who left");
    runs(&mut floors, 30, Event::Joined);
    for of_the_stay_before in 0..30 {
        assert!(!in_turn(&floors, 31, PLAYER, of_the_stay_before));
    }
    assert!(in_turn(&floors, 31, PLAYER, 31));
}
