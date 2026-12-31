use std::collections::{BTreeMap, BTreeSet};

use abi::session::{Event, Input, Log, Row, Sent, Session, Tip, Update, Write, state_root};
use abi::{BlobId, Root, Scheme};
use commonware_cryptography::{Signer as _, ed25519};
use live_wire::{MAX_GROUP_BYTES, MAX_STREAM_OBJECT};
use sha2::{Digest as _, Sha256};

use super::{Room, State, TooLarge};
use crate::live::Inbound;

const CODE: BlobId = BlobId::Sha256([3; 32]);

fn root(state: &State) -> Root {
    state_root(state.iter(), &mut |bytes: &[u8]| {
        Sha256::digest(bytes).into()
    })
}

fn room(state: State) -> Room {
    let session = Session {
        program: "tour".into(),
        room: "plaza".into(),
    };
    let tip = Tip {
        next: 0,
        root: root(&state),
        present: Vec::new(),
    };
    Room::new(session, ed25519::PrivateKey::from_seed(7), state, &tip)
}

fn moved(seq: u64, body: usize) -> Vec<Input> {
    vec![Input {
        account: 5,
        event: Event::Sent(Sent {
            seq,
            body: vec![seq as u8; body],
            scheme: Scheme::Ed25519,
            key: vec![5; 32],
            proof: vec![2; 64],
        }),
    }]
}

fn play(
    room: &mut Room,
    seq: u64,
    body: usize,
    writes: Vec<Write>,
) -> Result<Vec<Inbound>, TooLarge> {
    let mut after = room.state.clone();
    for (key, value) in &writes {
        match value {
            Some(value) => after.insert(key.clone(), value.clone()),
            None => after.remove(key),
        };
    }
    room.ran(seq + 1, moved(seq, body), writes, root(&after))
}

#[derive(Default)]
struct Player {
    group: Option<u64>,
    bytes: usize,
    pieces: Vec<u8>,
    state: Option<(State, Root)>,
    receipts: Vec<u64>,
}

impl Player {
    fn hears(&mut self, said: Vec<Inbound>) {
        for said in said {
            let Inbound::Object { header, body, .. } = said else {
                continue;
            };
            if self.group != Some(header.group) {
                self.group = Some(header.group);
                self.bytes = 0;
                self.state = None;
            }
            self.bytes += body.len();
            assert!(
                body.len() <= MAX_STREAM_OBJECT,
                "the relay refuses an object of {} bytes",
                body.len()
            );
            assert!(
                self.bytes <= MAX_GROUP_BYTES,
                "the relay refuses a group of {} bytes",
                self.bytes
            );
            self.takes(abi::decode(&body).expect("an update"));
        }
    }

    fn takes(&mut self, update: Update) {
        match update {
            Update::Keyframe(signed) => {
                let state: State = signed.body.state.into_iter().collect();
                assert_eq!(root(&state), signed.body.root);
                self.state = Some((state, signed.body.root));
            }
            Update::Preconf(signed) => {
                let (state, held) = self.state.as_mut().expect("a keyframe opens the group");
                for (key, value) in signed.body.writes {
                    match value {
                        Some(value) => state.insert(key, value),
                        None => state.remove(&key),
                    };
                }
                *held = root(state);
                assert_eq!(*held, signed.body.root);
                for input in signed.body.inputs {
                    if let Event::Sent(sent) = input.event {
                        self.receipts.push(sent.seq);
                    }
                }
            }
            Update::Part { last, bytes } => {
                self.pieces.extend(bytes);
                if last {
                    let whole = std::mem::take(&mut self.pieces);
                    self.takes(abi::decode(&whole).expect("the pieces join to an update"));
                }
            }
        }
    }
}

#[test]
fn a_room_taken_over_goes_on_with_who_was_in_it_and_runs_any_number_a_player_signed() {
    let session = Session {
        program: "tour".into(),
        room: "plaza".into(),
    };
    let tip = Tip {
        next: 100,
        root: root(&State::new()),
        present: vec![5, 6],
    };
    let key = ed25519::PrivateKey::from_seed(7);
    let mut room = Room::new(session, key, State::new(), &tip);
    assert_eq!(room.gone(&BTreeSet::from([5])), [6]);
    let mut runs = |tick, inputs| {
        room.ran(tick, inputs, Vec::new(), root(&State::new()))
            .expect("nobody watches yet");
    };
    let counted_from_zero = moved(0, 1);
    let numbered_by_the_tick = moved(105, 1);
    runs(104, counted_from_zero.clone());
    runs(106, numbered_by_the_tick.clone());
    let left = vec![Input {
        account: 5,
        event: Event::Left,
    }];
    runs(110, left);
    assert!(!room.holds(5));
    let log = room
        .log(CODE, 100, 109, |_| true)
        .expect("it fits")
        .expect("two ticks ran");
    let ran: Vec<_> = log.ticks.into_iter().map(|tick| tick.inputs).collect();
    assert_eq!(ran, [counted_from_zero, numbered_by_the_tick]);
}

fn wide(bytes: usize) -> State {
    BTreeMap::from([(b"map".to_vec(), vec![9; bytes])])
}

#[test]
fn a_state_longer_than_an_object_reaches_a_player_in_pieces() {
    let mut room = room(wide(3 * MAX_STREAM_OBJECT));
    let mut player = Player::default();
    player.hears(room.published(1).expect("the state fits a group"));
    assert_eq!(
        player.state.as_ref().map(|(state, _)| state),
        Some(&room.state)
    );
    let writes = vec![(b"map".to_vec(), Some(vec![8; 2 * MAX_STREAM_OBJECT]))];
    player.hears(play(&mut room, 0, 1, writes).expect("the tick fits"));
    assert_eq!(
        player.state.as_ref().map(|(state, _)| state),
        Some(&room.state)
    );
    assert_eq!(player.receipts, [0]);
}

#[test]
fn play_past_a_groups_size_goes_on_in_the_next_and_loses_no_receipt() {
    let mut room = room(wide(MAX_STREAM_OBJECT));
    let mut player = Player::default();
    player.hears(room.published(1).expect("the state fits a group"));
    let moves = 2 * MAX_GROUP_BYTES as u64 / 1000;
    for seq in 0..moves {
        let writes = vec![(b"pos/5".to_vec(), Some(seq.to_le_bytes().to_vec()))];
        player.hears(play(&mut room, seq, 1000, writes).expect("the tick fits"));
    }
    assert_eq!(player.receipts, (0..moves).collect::<Vec<_>>());
    assert_eq!(
        player.state.as_ref().map(|(state, _)| state),
        Some(&room.state)
    );
    assert!(player.group > Some(1));
}

#[test]
fn a_state_past_a_groups_size_is_said_to_be_too_large() {
    let mut room = room(wide(MAX_GROUP_BYTES));
    assert!(room.published(1).is_err());
}

fn taken(room: &mut Room, log: &Log) -> Row {
    let present = log.present.clone();
    let tip = Tip {
        next: log.to + 1,
        root: log.ticks.last().expect("ticks").root,
        present,
    };
    room.committed(&tip);
    Row {
        declared: abi::session::Declared {
            tick_micros: 1,
            commit_every: 1,
        },
        leader: None,
        since: 0,
        commits: 1,
        tip,
        redo: Vec::new(),
        ended: false,
    }
}

#[test]
fn play_past_a_blocks_size_is_committed_over_several() {
    const BLOCK: usize = 10_000;
    let mut room = room(State::new());
    for seq in 0..100 {
        let writes = vec![(b"pos/5".to_vec(), Some(vec![seq as u8]))];
        play(&mut room, seq, 1000, writes).expect("nobody watches yet");
    }
    let mut next = 0;
    let mut held = root(&State::new());
    let mut ticks = Vec::new();
    while let Some(log) = room
        .log(CODE, next, 100, |bytes| bytes <= BLOCK)
        .expect("a tick fits a block")
    {
        assert!(abi::encode(&log).len() <= BLOCK, "a block refuses this log");
        assert_eq!(log.from, next);
        assert_eq!(root(&log.snapshot.iter().cloned().collect()), held);
        ticks.extend(log.ticks.iter().map(|tick| tick.tick));
        let row = taken(&mut room, &log);
        next = row.tip.next;
        held = row.tip.root;
    }
    assert_eq!(ticks, (1..=100).collect::<Vec<_>>());
    assert_eq!(next, 101);
}

#[test]
fn a_state_that_leaves_no_block_room_for_a_tick_is_said_to_be_too_large() {
    let mut room = room(wide(10_000));
    play(&mut room, 0, 1, Vec::new()).expect("nobody watches yet");
    assert!(room.log(CODE, 0, 1, |bytes| bytes <= 10_000).is_err());
}
