use std::collections::BTreeMap;

use abi::carrier::sessions::Act;
use abi::session::{Event, Input, Log, STATE_BYTES, Sent, Session, Tick, entry_bytes, merkle};
use abi::version::Version;
use abi::{BlobId, CryptoOp, Entry, HostReply, Refusal, Root, Scan, Scheme, reason};
use runtime::{Limits, Runtime, price};

use crate::wire::{self, Answer, Ask};
use crate::{Engine, Replayed, Setting, State, sha256, state_root};

fn no_crypto(_op: CryptoOp) -> HostReply {
    HostReply::Refused(Refusal::new(
        reason::UNSUPPORTED,
        "no crypto in these tests",
    ))
}

fn engine(state: State) -> Engine {
    engine_at(Version::First, state)
}

fn engine_at(version: Version, state: State) -> Engine {
    engine_within(50_000_000, version, state)
}

fn engine_within(fuel: u64, version: Version, state: State) -> Engine {
    let runtime = Runtime::counted(Limits {
        fuel: Some(fuel),
        memory_bytes: None,
    });
    let code = runtime
        .load(fixture_wasm::SESSION)
        .expect("the session fixture loads");
    let setting = Setting {
        version: version as u64,
        ..setting()
    };
    Engine::new(runtime, code, setting, no_crypto, state)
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
    sent(account, seq, delta.to_le_bytes().to_vec())
}

fn mapped(account: u64, seq: u64, length: usize) -> Input {
    sent(account, seq, (length as u32).to_le_bytes().to_vec())
}

fn sent(account: u64, seq: u64, body: Vec<u8>) -> Input {
    Input {
        account,
        event: Event::Sent(Sent {
            seq,
            body,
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
    log_led_by(engine(State::new()), ticks).await
}

async fn log_led_by(mut leader: Engine, ticks: &[(u64, Vec<Input>)]) -> (Root, Log) {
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

fn settlement(log: &Log, replayed: Replayed) -> (u64, usize) {
    let Replayed::Diverged {
        position, state, ..
    } = replayed
    else {
        panic!("a forged log replays as it says");
    };
    let act = Act::Settle {
        session: log.session.clone(),
        commit: 0,
        position,
        state: state.into_iter().collect(),
    };
    (position, abi::encode(&act).len())
}

#[tokio::test]
async fn a_leader_that_forges_a_tick_over_a_state_no_block_carries_is_settled_by_the_tick_that_grew_it()
 {
    let ticks = [
        (1, vec![joined(7)]),
        (2, vec![mapped(7, 0, abi::BLOCK_BYTES)]),
        (3, vec![moved(7, 1, 1)]),
        (4, vec![moved(7, 2, 1)]),
    ];
    let (prev_root, mut log) = log_led_by(engine(State::new()), &ticks).await;
    let made_up = State::from([(b"pos/7".to_vec(), 99i64.to_le_bytes().to_vec())]);
    for tick in &mut log.ticks[2..] {
        tick.root = state_root(&made_up);
    }

    let before = engine_at(Version::Stowed, State::new());
    let (position, carried) = settlement(&log, crate::replay(before, prev_root, &log).await);
    assert_eq!(position, 2);
    assert!(carried > abi::BLOCK_BYTES, "a block carries it");

    let bounded = engine_at(Version::RoomBounds, State::new());
    let (position, carried) = settlement(&log, crate::replay(bounded, prev_root, &log).await);
    assert_eq!(position, 1);
    assert!(carried < STATE_BYTES);
}

fn held(engine: &Engine) -> usize {
    engine
        .state()
        .iter()
        .map(|(key, value)| entry_bytes(key, value))
        .sum()
}

#[tokio::test]
async fn an_input_that_would_grow_the_state_past_its_bound_changes_nothing() {
    let mut engine = engine_at(Version::RoomBounds, State::new());
    engine.step(1, &[joined(7)]).await;
    let room_left = STATE_BYTES - held(&engine) - entry_bytes(b"map", &[]);
    let before = engine.root();
    let over = engine.step(2, &[mapped(7, 0, room_left + 1)]).await;
    assert_eq!((over.writes, over.root), (Vec::new(), before));
    let full = engine.step(3, &[mapped(7, 1, room_left)]).await;
    assert_eq!((full.writes.len(), held(&engine)), (1, STATE_BYTES));
    let one_more = engine.step(4, &[joined(8), moved(7, 2, 5)]).await;
    assert_eq!(position(&engine, 8), None);
    assert_eq!(position(&engine, 7), Some(5), "the rest of the tick runs");
    assert_eq!(one_more.writes.len(), 1);
    engine.step(5, &[mapped(7, 3, 9), joined(8)]).await;
    assert_eq!(position(&engine, 8), Some(0), "a smaller map leaves room");
}

#[tokio::test]
async fn a_state_past_the_bound_already_shrinks_and_never_grows() {
    let wide = State::from([(b"map".to_vec(), vec![0; 2 * STATE_BYTES])]);
    let mut engine = engine_at(Version::RoomBounds, wide);
    engine.step(1, &[joined(7)]).await;
    assert_eq!(position(&engine, 7), None);
    engine.step(2, &[mapped(7, 0, STATE_BYTES + 1)]).await;
    assert_eq!(held(&engine), STATE_BYTES + 1 + entry_bytes(b"map", &[]));
}

#[tokio::test]
async fn a_ticks_inputs_together_spend_what_one_input_may() {
    let crowd: Vec<Input> = (0..20).map(joined).collect();
    let one = engine(State::new()).step(1, &crowd[..1]).await.spent;
    let budget = 5 * one + one / 2;
    let led_at = |version| engine_within(budget, version, State::new());

    let mut each = led_at(Version::Stowed);
    assert!(each.step(1, &crowd).await.spent > budget);
    assert_eq!(each.state().len(), crowd.len());

    let mut shared = led_at(Version::RoomBounds);
    let stepped = shared.step(1, &crowd).await;
    assert_eq!((stepped.spent, shared.state().len()), (budget, 5));
    let settled = led_at(Version::RoomBounds)
        .step_within(1, &crowd, budget)
        .await;
    assert_eq!(settled, Some(stepped));
    let short = led_at(Version::RoomBounds)
        .step_within(1, &crowd, budget - 1)
        .await;
    assert_eq!(short, None);
}

async fn one_tick_over(map: usize) -> Ask {
    let state = State::from([(b"map".to_vec(), vec![0; map])]);
    let mut leader = engine(state.clone());
    let prev_root = leader.root();
    let inputs = vec![joined(7)];
    let root = leader.step(1, &inputs).await.root;
    let (_, empty) = log_of(&[]).await;
    Ask::Replay {
        code: fixture_wasm::SESSION.to_vec(),
        setting: setting(),
        fuel: Some(50_000_000),
        memory_bytes: None,
        prev_root,
        log: Log {
            to: 1,
            snapshot: state.into_iter().collect(),
            ticks: vec![Tick {
                tick: 1,
                inputs,
                root,
            }],
            ..empty
        },
    }
}

async fn served(ask: &Ask) -> Answer {
    let mut asked = Vec::new();
    wire::send(&mut asked, ask).await.expect("the ask is sent");
    let mut answered = Vec::new();
    wire::serve(&mut asked.as_slice(), &mut answered, no_crypto)
        .await
        .expect("the process goes on");
    wire::receive(&mut answered.as_slice(), wire::MAX_ANSWER)
        .await
        .expect("the node takes the answer")
        .expect("one answer an ask")
}

#[tokio::test]
async fn a_log_as_long_as_a_block_is_replayed_beside_its_code() {
    let ask = one_tick_over(abi::BLOCK_BYTES - 1024).await;
    let answer = served(&ask).await;
    assert!(
        matches!(answer, Answer::Replayed(Replayed::Matched { .. })),
        "the process answered something else"
    );
}

#[tokio::test]
async fn an_answer_longer_than_a_block_goes_back_as_why() {
    let mut ask = one_tick_over(abi::BLOCK_BYTES).await;
    if let Ask::Replay { log, .. } = &mut ask {
        log.ticks[0].root = Root([9; 32]);
    }
    assert!(matches!(served(&ask).await, Answer::Failed(_)));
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
    engine_within(fuel, Version::First, State::new())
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

fn named(n: usize) -> Vec<u8> {
    format!("{n:02}").into_bytes()
}

fn whole(rows: &BTreeMap<Vec<u8>, Vec<u8>>, scan: &Scan) -> Vec<Entry> {
    let mut entries: Vec<Entry> = rows
        .iter()
        .filter(|(key, _)| scan.admits(key))
        .map(|(key, value)| Entry {
            key: key.clone(),
            value: value.clone(),
        })
        .collect();
    if scan.reverse {
        entries.reverse();
    }
    entries.truncate(scan.limit.map_or(usize::MAX, |limit| limit as usize));
    entries
}

#[test]
fn a_scan_of_any_range_either_way_answers_what_a_read_of_every_row_answers() {
    let base: State = (0..30)
        .filter(|n| n % 3 != 0)
        .map(|n| (named(n), b"kept".to_vec()))
        .collect();
    let writes: BTreeMap<Vec<u8>, Option<Vec<u8>>> = (0..30)
        .filter(|n| n % 4 == 0)
        .map(|n| (named(n), (n % 8 == 0).then(|| b"written".to_vec())))
        .collect();
    let mut merged = base.clone();
    for (key, value) in &writes {
        match value {
            Some(value) => merged.insert(key.clone(), value.clone()),
            None => merged.remove(key),
        };
    }
    let runtime = Runtime::counted(Limits::default());
    let overlay = crate::Overlay {
        base: &base,
        writes,
        crypto: no_crypto,
        runtime: &runtime,
        version: abi::began::FIRST,
    };
    let ends = [
        None,
        Some(named(0)),
        Some(named(4)),
        Some(named(17)),
        Some(named(40)),
    ];
    for lo in [
        Vec::new(),
        named(4),
        named(8),
        named(9),
        named(29),
        named(50),
    ] {
        for hi in &ends {
            for reverse in [false, true] {
                for limit in [None, Some(0), Some(1), Some(7)] {
                    let scan = Scan {
                        lo: lo.clone(),
                        hi: hi.clone(),
                        reverse,
                        limit,
                    };
                    assert_eq!(
                        overlay.scan(&scan, &mut None),
                        HostReply::Entries(whole(&merged, &scan)),
                        "{scan:?}"
                    );
                    assert_eq!(
                        overlay.committed_scan(&scan, &mut None),
                        HostReply::Entries(whole(&base, &scan)),
                        "{scan:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_scan_pays_for_the_rows_it_passes_alone_and_is_refused_where_its_fuel_ends() {
    let base: State = (0..30).map(|n| (named(n), b"kept".to_vec())).collect();
    let bounded = crate::bounded();
    let overlay = crate::Overlay {
        base: &base,
        writes: BTreeMap::from([(named(3), None)]),
        crypto: no_crypto,
        runtime: &bounded,
        version: abi::began::FIRST,
    };
    let narrow = Scan::range(named(2), Some(named(5)));
    let passed = [(named(2), "kept"), (named(3), ""), (named(4), "kept")];
    let paid: u64 = passed
        .iter()
        .map(|(key, value)| price::scanned(key, value.as_bytes()))
        .sum();
    let mut fuel = Some(paid + 1);
    let HostReply::Entries(rows) = overlay.scan(&narrow, &mut fuel) else {
        panic!("a scan with the fuel for its rows is refused");
    };
    let keys: Vec<Vec<u8>> = rows.into_iter().map(|row| row.key).collect();
    assert_eq!((keys, fuel), (vec![named(2), named(4)], Some(1)));
    let refused = HostReply::Refused(Refusal::new(reason::CAPACITY, runtime::OUT_OF_FUEL));
    assert_eq!(overlay.scan(&narrow, &mut Some(paid)), refused);
}
