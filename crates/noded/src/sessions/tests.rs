use std::collections::BTreeSet;

use abi::Root;
use abi::session::{Declared, Row, Session, Tip};

use super::decide::{Reading, Step, place, steps};

const COMMIT_EVERY: u64 = 10;

fn session(room: &str) -> Session {
    Session {
        program: "town".into(),
        room: room.into(),
    }
}

fn row(leader: Option<&[u8]>, since: u64) -> Row {
    Row {
        declared: Declared {
            tick_micros: 1000,
            commit_every: COMMIT_EVERY,
        },
        leader: leader.map(<[u8]>::to_vec),
        since,
        commits: 0,
        tip: Tip {
            next: 0,
            root: Root([0; 32]),
            present: Vec::new(),
        },
        redo: Vec::new(),
        ended: false,
    }
}

fn members() -> Vec<Vec<u8>> {
    vec![vec![1; 32], vec![2; 32], vec![3; 32]]
}

fn reading(height: u64, sessions: Vec<(Session, Row)>) -> Reading {
    Reading {
        height,
        members: members(),
        sessions,
    }
}

fn ranked(session: &Session) -> Vec<Vec<u8>> {
    let mut order = members();
    order.sort_by_key(|key| place(session, key));
    order
}

#[test]
fn the_named_leader_leads_then_follows_then_stops() {
    let room = session("square");
    let me = vec![2; 32];
    let mine = row(Some(&me), 5);
    let none = BTreeSet::new();
    let led = BTreeSet::from([room.clone()]);
    let named = reading(6, vec![(room.clone(), mine.clone())]);
    assert_eq!(
        steps(&named, &me, &none),
        [Step::Lead(room.clone(), mine.clone())]
    );
    assert_eq!(steps(&named, &me, &led), [Step::Follow(room.clone(), mine)]);
    let other = reading(7, vec![(room.clone(), row(Some(&[1; 32]), 7))]);
    assert_eq!(steps(&other, &me, &led), [Step::Stop(room.clone())]);
    let ended = reading(8, Vec::new());
    assert_eq!(steps(&ended, &me, &led), [Step::Stop(room)]);
}

#[test]
fn a_reading_names_the_leader_of_each_session_that_has_one() {
    let (led, open) = (session("square"), session("field"));
    let rows = vec![(led.clone(), row(Some(&[2; 32]), 5)), (open, row(None, 5))];
    let leaders = reading(6, rows).leaders();
    assert_eq!(leaders, [(led, vec![2; 32])].into());
}

#[test]
fn an_open_session_is_claimed_first_by_the_first_ranked_member_then_by_the_next() {
    let room = session("square");
    let order = ranked(&room);
    let none = BTreeSet::new();
    let open = reading(3, vec![(room.clone(), row(None, 3))]);
    assert_eq!(steps(&open, &order[0], &none), [Step::Claim(room.clone())]);
    assert!(steps(&open, &order[1], &none).is_empty());
    let a_period_on = reading(3 + COMMIT_EVERY, vec![(room.clone(), row(None, 3))]);
    assert_eq!(
        steps(&a_period_on, &order[1], &none),
        [Step::Claim(room.clone())]
    );
    assert!(steps(&a_period_on, &order[2], &none).is_empty());
}

#[test]
fn a_led_session_is_claimed_only_once_its_leader_lapsed() {
    let room = session("square");
    let order = ranked(&room);
    let leader = order[1].clone();
    let none = BTreeSet::new();
    let led = |height| reading(height, vec![(room.clone(), row(Some(&leader), 0))]);
    assert!(steps(&led(2 * COMMIT_EVERY), &order[0], &none).is_empty());
    assert_eq!(
        steps(&led(2 * COMMIT_EVERY + 1), &order[0], &none),
        [Step::Claim(room.clone())]
    );
}

#[test]
fn a_key_outside_the_members_never_claims() {
    let room = session("square");
    let open = reading(100, vec![(room, row(None, 0))]);
    assert!(steps(&open, &[9; 32], &BTreeSet::new()).is_empty());
}

#[test]
fn an_ended_session_is_never_claimed() {
    let room = session("square");
    let order = ranked(&room);
    let ended = Row {
        ended: true,
        ..row(None, 3)
    };
    let open = reading(3, vec![(room, ended)]);
    assert!(steps(&open, &order[0], &BTreeSet::new()).is_empty());
}
