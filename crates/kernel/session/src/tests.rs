use abi::session::{Event, Input, Log, Sent, Session, Tick, merkle};
use abi::{BlobId, CryptoOp, HostReply, Refusal, Root, Scheme, reason};
use runtime::{Limits, Runtime};

use crate::{Engine, Replayed, Setting, State, sha256, state_root};

fn no_crypto(_op: CryptoOp) -> HostReply {
    HostReply::Refused(Refusal::new(
        reason::UNSUPPORTED,
        "no crypto in these tests",
    ))
}

fn engine(state: State) -> Engine {
    let runtime = Runtime::counted(Limits {
        fuel: Some(50_000_000),
        memory_bytes: None,
    });
    let code = runtime
        .load(fixture_wasm::SESSION)
        .expect("the session fixture loads");
    Engine::new(runtime, code, setting(), no_crypto, state)
}

fn setting() -> Setting {
    Setting {
        network: b"test".to_vec(),
        program: "walk".into(),
        version: abi::began::FIRST,
    }
}

fn joined(account: u64) -> Input {
    Input {
        account,
        event: Event::Joined,
    }
}

fn moved(account: u64, seq: u64, delta: i64) -> Input {
    Input {
        account,
        event: Event::Sent(Sent {
            seq,
            body: delta.to_le_bytes().to_vec(),
            scheme: Scheme::Ed25519,
            key: Vec::new(),
            proof: Vec::new(),
        }),
    }
}

fn left(account: u64) -> Input {
    Input {
        account,
        event: Event::Left,
    }
}

fn position(engine: &Engine, account: u64) -> Option<i64> {
    let bytes = engine.state().get(format!("pos/{account}").as_bytes())?;
    Some(i64::from_le_bytes(bytes.as_slice().try_into().ok()?))
}

#[tokio::test]
async fn a_tick_runs_its_inputs_in_order_and_names_what_it_changed() {
    let mut engine = engine(State::new());
    let stepped = engine
        .step(3, &[joined(7), moved(7, 0, 5), moved(7, 1, -2), joined(8)])
        .await;
    assert_eq!(position(&engine, 7), Some(3));
    assert_eq!(position(&engine, 8), Some(0));
    assert_eq!(
        stepped.writes,
        vec![
            (b"pos/7".to_vec(), Some(3i64.to_le_bytes().to_vec())),
            (b"pos/8".to_vec(), Some(0i64.to_le_bytes().to_vec())),
        ]
    );
    assert_eq!(stepped.root, state_root(engine.state()));
}

#[tokio::test]
async fn a_refused_input_changes_nothing_and_the_rest_of_the_tick_runs() {
    let mut engine = engine(State::new());
    engine.step(1, &[joined(7)]).await;
    let before = engine.root();
    let garbled = Input {
        account: 7,
        event: Event::Sent(Sent {
            seq: 0,
            body: vec![1, 2, 3],
            scheme: Scheme::Ed25519,
            key: Vec::new(),
            proof: Vec::new(),
        }),
    };
    let stepped = engine.step(2, &[garbled]).await;
    assert_eq!(stepped.writes, Vec::new());
    assert_eq!(stepped.root, before);
    engine.step(3, &[moved(7, 1, 4)]).await;
    assert_eq!(position(&engine, 7), Some(4));
}

#[tokio::test]
async fn a_left_player_is_deleted_and_the_write_says_so() {
    let mut engine = engine(State::new());
    engine.step(1, &[joined(7), moved(7, 0, 9)]).await;
    let stepped = engine.step(2, &[left(7)]).await;
    assert_eq!(position(&engine, 7), None);
    assert_eq!(stepped.writes, vec![(b"pos/7".to_vec(), None)]);
    assert_eq!(stepped.root, state_root(&State::new()));
}

async fn log_of(ticks: &[(u64, Vec<Input>)]) -> (Root, Log) {
    let mut leader = engine(State::new());
    let prev_root = leader.root();
    let mut logged = Vec::new();
    for (tick, inputs) in ticks {
        let stepped = leader.step(*tick, inputs).await;
        logged.push(Tick {
            tick: *tick,
            inputs: inputs.clone(),
            root: stepped.root,
        });
    }
    let log = Log {
        session: Session {
            program: "walk".into(),
            room: "plaza".into(),
        },
        code: BlobId::Sha256([0; 32]),
        from: 0,
        to: ticks.last().map_or(0, |(tick, _)| *tick),
        snapshot: Vec::new(),
        present: Vec::new(),
        ticks: logged,
    };
    (prev_root, log)
}

fn three_ticks() -> Vec<(u64, Vec<Input>)> {
    vec![
        (1, vec![joined(7), joined(8)]),
        (4, vec![moved(7, 0, 2)]),
        (9, vec![moved(8, 0, -1), left(7)]),
    ]
}

#[tokio::test]
async fn a_replay_of_an_honest_log_matches_every_tick() {
    let (prev_root, log) = log_of(&three_ticks()).await;
    let end = log.ticks.last().expect("three ticks").root;
    let replayed = crate::replay(engine(State::new()), prev_root, &log).await;
    assert_eq!(replayed, Replayed::Matched { end });
}

#[tokio::test]
async fn a_replay_names_the_first_tick_whose_root_was_forged() {
    let (prev_root, mut log) = log_of(&three_ticks()).await;
    let honest = log.ticks[1].root;
    log.ticks[1].root = Root([9; 32]);
    let mut before = engine(State::new());
    before.step(1, &[joined(7), joined(8)]).await;
    let replayed = crate::replay(engine(State::new()), prev_root, &log).await;
    assert_eq!(
        replayed,
        Replayed::Diverged {
            position: 1,
            tick: 4,
            expected: Root([9; 32]),
            found: honest,
            state: before.state().clone(),
        }
    );
    assert_eq!(state_root(before.state()), log.ticks[0].root);
}

#[tokio::test]
async fn a_replay_refuses_a_snapshot_that_is_not_the_range_start() {
    let (prev_root, log) = log_of(&three_ticks()).await;
    let mut other = State::new();
    other.insert(b"pos/1".to_vec(), 5i64.to_le_bytes().to_vec());
    let found = state_root(&other);
    let replayed = crate::replay(engine(other), prev_root, &log).await;
    assert_eq!(
        replayed,
        Replayed::Snapshot {
            expected: prev_root,
            found,
        }
    );
}

fn leaves(count: u8) -> Vec<[u8; 32]> {
    (0..count).map(|leaf| sha256(&[leaf])).collect()
}

#[test]
fn every_leaf_of_every_tree_up_to_nine_proves_against_its_root() {
    for count in 1..=9u8 {
        let leaves = leaves(count);
        let root = merkle::root(&leaves, &mut sha256);
        for (index, leaf) in leaves.iter().enumerate() {
            let proof = merkle::prove(&leaves, index, &mut sha256).expect("a leaf of the tree");
            assert!(merkle::verify(&root, leaf, &proof, &mut sha256));
        }
    }
}

#[test]
fn a_proof_does_not_carry_another_leaf_or_another_place() {
    let leaves = leaves(5);
    let root = merkle::root(&leaves, &mut sha256);
    let proof = merkle::prove(&leaves, 2, &mut sha256).expect("a leaf of the tree");
    assert!(!merkle::verify(&root, &leaves[3], &proof, &mut sha256));
    let moved = merkle::Proof { index: 3, ..proof };
    assert!(!merkle::verify(&root, &leaves[2], &moved, &mut sha256));
}

#[test]
fn a_state_root_turns_on_every_key_and_value() {
    let mut state = State::new();
    state.insert(b"a".to_vec(), b"1".to_vec());
    let one = state_root(&state);
    state.insert(b"a".to_vec(), b"2".to_vec());
    let other_value = state_root(&state);
    state.insert(b"b".to_vec(), Vec::new());
    let more_keys = state_root(&state);
    assert_ne!(one, other_value);
    assert_ne!(other_value, more_keys);
    assert_ne!(state_root(&State::new()), one);
}

fn bounded_engine(fuel: u64) -> Engine {
    let runtime = Runtime::counted(Limits {
        fuel: Some(fuel),
        memory_bytes: None,
    });
    let code = runtime
        .load(fixture_wasm::SESSION)
        .expect("the session fixture loads");
    Engine::new(runtime, code, setting(), no_crypto, State::new())
}

#[tokio::test]
async fn a_tick_within_fuel_spends_what_it_burned_and_one_cut_short_is_none() {
    let inputs = [joined(7), moved(7, 0, 5)];
    let mut whole = bounded_engine(50_000_000);
    let stepped = whole.step(1, &inputs).await;
    let mut within = bounded_engine(50_000_000);
    let bounded = within.step_within(1, &inputs, stepped.spent + 1).await;
    assert_eq!(bounded, Some(stepped.clone()));
    let mut short = bounded_engine(50_000_000);
    assert_eq!(short.step_within(1, &inputs, stepped.spent / 2).await, None);
}
