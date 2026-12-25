use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use light::{CertificateKind, Header, Proven, StateProof};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;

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
fn a_write_asked_for_by_its_value_is_found_whenever_its_close_was() {
    for closed_after in [false, true] {
        let found = step(Some(&written(b"row")), false, closed_after);
        assert_eq!(found, Step::Found(b"row".to_vec()));
    }
}

#[test]
fn a_row_read_whole_is_told_by_no_close_before_the_height() {
    let writes = [written(b"row"), Found::Before(9), Found::Absent];
    for found in &writes {
        assert_eq!(step(Some(found), true, false), Step::Wait);
    }
    let found = step(Some(&written(b"row")), true, true);
    assert_eq!(found, Step::Found(b"row".to_vec()));
}

#[test]
fn a_spent_page_goes_on_where_it_stopped() {
    let before = Found::Before(9);
    assert_eq!(step(Some(&before), true, true), Step::Page(9));
    assert_eq!(step(Some(&before), false, false), Step::Page(9));
}

#[test]
fn a_close_before_the_height_that_holds_no_such_write_waits_for_the_next() {
    for found in [None, Some(Found::Absent), Some(Found::Unheld)] {
        assert_eq!(step(found.as_ref(), false, false), Step::Wait);
    }
}

#[test]
fn a_close_at_or_after_the_height_that_holds_no_such_write_misses_it() {
    for found in [None, Some(Found::Absent)] {
        assert_eq!(step(found.as_ref(), true, true), Step::Missing);
        assert_eq!(step(found.as_ref(), false, true), Step::Missing);
    }
}

#[test]
fn a_close_the_source_does_not_hold_waits_for_the_next_and_never_misses() {
    assert_eq!(step(Some(&Found::Unheld), true, true), Step::Wait);
}

#[test]
fn a_page_goes_on_under_a_newer_close_once_its_own_reached_the_height() {
    assert!(paged_on(None, 1173823, 0));
    assert!(paged_on(Some(1173759), 1173759, 1173800));
    assert!(paged_on(Some(1173759), 1173823, 1173759));
    assert!(!paged_on(Some(1173759), 1173823, 1173800));
}

#[test]
fn a_page_goes_on_only_when_it_goes_back() {
    assert!(goes_back(None, 40));
    assert!(goes_back(Some(40), 12));
    assert!(!goes_back(Some(40), 40));
    assert!(!goes_back(Some(40), 41));
}

#[test]
fn the_next_epoch_opens_after_the_trusted_one() {
    assert_eq!(opening(20293, 64), 20294 * 64);
    assert_eq!(opening(0, 64), 64);
    assert_eq!(opening(1298816 / 64, 64), 1298816 + 64);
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

fn settings() -> LightSettings {
    LightSettings {
        network: "duckpond".to_owned(),
        epoch_length: 64,
        epoch: 5,
        validators: vec![hex::encode([7; 32])],
        verify: true,
    }
}

#[test]
fn a_moved_trust_is_kept_in_the_workspace_for_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings(), &first).unwrap();
    assert_eq!(light.trusted().unwrap(), trust("duckpond", 64, 5));
    light.moved(trust("duckpond", 64, 9)).unwrap();
    light.moved(trust("duckpond", 64, 7)).unwrap();
    let restarted = LightNode::open(&workspace, &settings(), &first).unwrap();
    assert_eq!(restarted.trusted().unwrap(), trust("duckpond", 64, 9));
    assert!(dir.path().join("light.trust").is_file());
}

#[test]
fn the_first_height_of_the_trusted_epoch_moves_with_the_trust_and_outlives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let node = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings(), &node).unwrap();
    assert_eq!(light.first_of_the_trusted_epoch(), 320);
    light.moved(trust("duckpond", 64, 9)).unwrap();
    assert_eq!(light.first_of_the_trusted_epoch(), 576);
    let restarted = LightNode::open(&workspace, &settings(), &node).unwrap();
    assert_eq!(restarted.first_of_the_trusted_epoch(), 576);
}

#[test]
fn a_trust_an_earlier_release_kept_is_read_at_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let kept = [
        [8, 0, 0, 0].as_slice(),
        b"duckpond",
        &[64, 0, 0, 0, 0, 0, 0, 0],
        &[9, 0, 0, 0, 0, 0, 0, 0],
        &[1, 0, 0, 0],
        &[32, 0, 0, 0],
        &[7; 32],
    ];
    std::fs::write(dir.path().join("light.trust"), kept.concat()).unwrap();
    let first = Client::new("http://127.0.0.1:9");
    let workspace = Workspace::at(dir.path());
    let light = LightNode::open(&workspace, &settings(), &first).unwrap();
    assert_eq!(light.trusted().unwrap(), trust("duckpond", 64, 9));
}

#[test]
fn a_light_node_opens_only_on_validators_that_are_hex_keys() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let unhexed = LightSettings {
        validators: vec!["75bg".to_owned()],
        ..settings()
    };
    assert!(LightNode::open(&workspace, &unhexed, &first).is_err());
}

#[test]
fn a_block_past_its_epochs_opening_is_stamped() {
    let at = |block: u64| Accepted {
        epoch: 2,
        height: block - 1,
        block,
        time: 0,
        settled: [0; 32],
        roots: Vec::new(),
    };
    assert!(!stamped(&at(8), 4));
    assert!(stamped(&at(10), 4));
}

#[test]
fn a_read_behind_waits_past_its_newest_head_and_no_earlier_than_the_trusted_epoch() {
    let trusted = trust("duckpond", 64, 5);
    let early = behind(&trusted, 2, 100);
    assert_eq!((early.waits, early.ends), (319, 384));
    assert_eq!(behind(&trusted, 4, 330).waits, 330);
}

#[tokio::test]
async fn heads_no_source_told_are_asked_again_once_the_way_moves_and_following_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings(), &first).unwrap();
    let asked = std::cell::Cell::new(0);
    let past = |_: u64| {
        asked.set(asked.get() + 1);
        let refused = asked.get() < 3;
        async move {
            match refused {
                true => Err("no source told its heads: HTTP error: 500".to_owned()),
                false => std::future::pending::<Result<u64, String>>().await,
            }
        }
    };
    let (moving, way_moves) = tokio::sync::watch::channel(0);
    let following = light.following(past, way_moves);
    futures::pin_mut!(following);
    assert!(futures::poll!(following.as_mut()).is_pending());
    assert!(futures::poll!(following.as_mut()).is_pending());
    assert_eq!(asked.get(), 1);
    moving.send_modify(|moves| *moves += 1);
    assert!(futures::poll!(following.as_mut()).is_pending());
    assert_eq!(asked.get(), 2);
    moving.send_modify(|moves| *moves += 1);
    assert!(futures::poll!(following.as_mut()).is_pending());
    assert_eq!(asked.get(), 3);
}

fn early(waits: u64, ends: u64) -> Proof {
    Proof::Early(Early {
        trusted: ends / 64 - 1,
        proven: 2,
        waits,
        ends,
    })
}

fn found(key: &[u8], value: &[u8]) -> Proof {
    proof(Vec::new(), key, written(value))
}

fn logged_at(size: u64, found: Found) -> Proof {
    let root = abi::ProgramRoot {
        program: "halo".to_owned(),
        root: abi::Root([0; 32]),
        size,
    };
    proof(vec![root], b"row", found)
}

fn proof(roots: Vec<abi::ProgramRoot>, key: &[u8], found: Found) -> Proof {
    proof_in(6, roots, key, found)
}

fn proof_in(epoch: u64, roots: Vec<abi::ProgramRoot>, key: &[u8], found: Found) -> Proof {
    let accepted = Accepted {
        epoch,
        height: 447,
        block: 448,
        time: 0,
        settled: [0; 32],
        roots,
    };
    let header = Header {
        kind: CertificateKind::Ed25519SimplexFinalize,
        block: Vec::new(),
        certificate: Vec::new(),
        roots: Vec::new(),
        roots_proof: Vec::new(),
        validators: Vec::new(),
        validators_proof: StateProof {
            location: 0,
            proof: Vec::new(),
        },
    };
    let rows = vec![Proven {
        key: key.to_vec(),
        found,
    }];
    Proof::At(Box::new((accepted, Proved { header, rows })))
}

fn closed_at(height: u64, proof: Proof) -> Proof {
    let Proof::At(mut proven) = proof else {
        panic!("an early proof has no close to move");
    };
    let block = height + 1;
    proven.0 = Accepted {
        height,
        block,
        ..proven.0
    };
    Proof::At(proven)
}

type SoughtThrough = (Result<Vec<Sought>, String>, Vec<u64>, usize);

async fn sought_through(answers: Vec<Proof>) -> SoughtThrough {
    sought_after(0, answers).await
}

async fn sought_after(after: u64, answers: Vec<Proof>) -> SoughtThrough {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings(), &first).unwrap();
    let answers = Mutex::new(answers.into_iter());
    let asked = Mutex::new(0);
    let waited = Mutex::new(Vec::new());
    let proved = |_: Prove| {
        *asked.lock().unwrap() += 1;
        let answer = answers.lock().unwrap().next();
        async move { answer.ok_or_else(|| "no answer left".to_owned()) }
    };
    let past = |height: u64| {
        waited.lock().unwrap().push(height);
        async move { Ok(height + 1) }
    };
    let rows = [Seek {
        key: b"row".to_vec(),
        value: None,
    }];
    let sought = (light.seeking("halo", &rows, after, proved, past).await).map(|read| read.sought);
    let waited = waited.into_inner().unwrap();
    (sought, waited, asked.into_inner().unwrap())
}

#[tokio::test]
async fn a_row_written_again_after_the_newest_close_is_read_at_the_next() {
    let answers = vec![
        closed_at(447, found(b"row", b"waits")),
        closed_at(511, found(b"row", b"signed")),
    ];
    let (sought, waited, asked) = sought_after(470, answers).await;
    assert_eq!(sought.unwrap(), [Sought::Written(b"signed".to_vec())]);
    assert_eq!(waited, [448]);
    assert_eq!(asked, 2);
}

#[tokio::test]
async fn a_read_its_sources_prove_early_asks_again_at_their_next_head_and_goes_on() {
    let answers = vec![early(330, 384), found(b"row", b"value")];
    let (sought, waited, asked) = sought_through(answers).await;
    assert_eq!(sought.unwrap(), [Sought::Written(b"value".to_vec())]);
    assert_eq!(waited, [330]);
    assert_eq!(asked, 2);
}

#[tokio::test]
async fn a_read_whose_sources_stay_behind_past_the_trusted_epochs_end_fails_with_why() {
    let answers = vec![early(383, 384), early(384, 384), early(385, 384)];
    let (sought, waited, asked) = sought_through(answers).await;
    let why = sought.unwrap_err();
    assert!(why.contains("trusted epoch 5"), "{why}");
    assert!(why.contains("epoch 2"), "{why}");
    assert!(why.contains("ends at height 384"), "{why}");
    assert_eq!(waited, [383, 384]);
    assert_eq!(asked, 3);
}

#[tokio::test]
async fn a_trust_moved_while_its_read_waited_fails_only_past_its_own_end() {
    let answers = vec![early(384, 384), early(448, 448), early(448, 448)];
    let (sought, waited, asked) = sought_through(answers).await;
    assert!(sought.is_err());
    assert_eq!(waited, [384, 448]);
    assert_eq!(asked, 3);
}

#[tokio::test]
async fn a_read_waiting_at_an_epochs_opening_asks_again_at_the_next_head() {
    let opening = proof_in(7, Vec::new(), b"row", Found::Unheld);
    let (sought, waited, asked) = sought_through(vec![opening, found(b"row", b"value")]).await;
    assert_eq!(sought.unwrap(), [Sought::Written(b"value".to_vec())]);
    assert_eq!(waited, [448]);
    assert_eq!(asked, 2);
}

async fn reads_through(reads: Vec<Vec<Proof>>) -> Vec<(Result<Vec<Sought>, String>, usize)> {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings(), &first).unwrap();
    let rows = [Seek {
        key: b"row".to_vec(),
        value: None,
    }];
    let mut read = Vec::new();
    for answers in reads {
        let answers = Mutex::new(answers.into_iter());
        let asked = Mutex::new(0);
        let proved = |_: Prove| {
            *asked.lock().unwrap() += 1;
            let answer = answers.lock().unwrap().next();
            async move { answer.ok_or_else(|| "no answer left".to_owned()) }
        };
        let past = |height: u64| async move { Ok(height + 1) };
        let sought = (light.seeking("halo", &rows, 0, proved, past).await).map(|read| read.sought);
        read.push((sought, asked.into_inner().unwrap()));
    }
    read
}

#[tokio::test]
async fn a_row_paged_back_for_is_proven_again_over_only_the_log_written_since() {
    let read = reads_through(vec![
        vec![
            logged_at(100, Found::Before(90)),
            logged_at(100, written(b"value")),
        ],
        vec![
            logged_at(120, Found::Before(110)),
            logged_at(120, Found::Before(95)),
        ],
        vec![logged_at(130, Found::Before(118))],
    ])
    .await;
    let value = [Sought::Written(b"value".to_vec())];
    let asked: Vec<usize> = read.iter().map(|(_, asked)| *asked).collect();
    for (sought, _) in read {
        assert_eq!(sought.unwrap(), value);
    }
    assert_eq!(asked, [2, 2, 1]);
}

#[tokio::test]
async fn a_row_found_on_the_first_page_pages_back_in_full_next_time() {
    let read = reads_through(vec![
        vec![logged_at(100, written(b"value"))],
        vec![
            logged_at(120, Found::Before(110)),
            logged_at(120, Found::Before(95)),
        ],
    ])
    .await;
    assert!(read[1].0.is_err());
    assert_eq!(read[1].1, 3);
}

#[tokio::test]
async fn a_log_shorter_than_the_one_a_row_was_paged_back_in_forgets_it() {
    let read = reads_through(vec![
        vec![
            logged_at(100, Found::Before(90)),
            logged_at(100, written(b"value")),
        ],
        vec![
            logged_at(50, Found::Before(40)),
            logged_at(50, written(b"new")),
        ],
    ])
    .await;
    assert_eq!(
        read[1].0.as_ref().unwrap(),
        &[Sought::Written(b"new".to_vec())]
    );
    assert_eq!(read[1].1, 2);
}

#[tokio::test]
async fn a_row_proven_missing_is_paged_back_for_in_full_again() {
    let read = reads_through(vec![
        vec![
            logged_at(100, Found::Before(90)),
            logged_at(100, written(b"value")),
        ],
        vec![logged_at(110, Found::Absent)],
        vec![
            logged_at(120, Found::Before(115)),
            logged_at(120, Found::Before(95)),
        ],
    ])
    .await;
    assert_eq!(read[1].0.as_ref().unwrap(), &[Sought::Missing]);
    assert!(read[2].0.is_err());
}

#[tokio::test]
async fn a_walk_that_went_on_under_newer_closes_is_remembered_at_the_size_it_started_at() {
    let read = reads_through(vec![
        vec![
            logged_at(100, Found::Before(90)),
            logged_at(150, written(b"value")),
        ],
        vec![
            logged_at(160, Found::Before(140)),
            logged_at(160, written(b"newer")),
        ],
        vec![logged_at(170, Found::Before(150))],
    ])
    .await;
    let newer = [Sought::Written(b"newer".to_vec())];
    assert_eq!(read[1].0.as_ref().unwrap(), &newer);
    assert_eq!(read[1].1, 2);
    assert_eq!(read[2].0.as_ref().unwrap(), &newer);
    assert_eq!(read[2].1, 1);
}

#[tokio::test]
async fn a_row_proven_in_another_programs_log_reads_as_that_log_at_its_close() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings(), &first).unwrap();
    let place = abi::ProgramRoot {
        program: "voice".to_owned(),
        root: abi::Root([0; 32]),
        size: 90,
    };
    let answers = Mutex::new(vec![proof(vec![place], b"row", written(b"value"))].into_iter());
    let proved = |_: Prove| {
        let answer = answers.lock().unwrap().next();
        async move { answer.ok_or_else(|| "no answer left".to_owned()) }
    };
    let past = |height: u64| async move { Ok(height + 1) };
    let rows = [Seek {
        key: b"row".to_vec(),
        value: None,
    }];
    let read = light
        .seeking("speech", &rows, 0, proved, past)
        .await
        .unwrap();
    assert_eq!(read.sought, [Sought::Written(b"value".to_vec())]);
    assert_eq!(read.log, "voice");
    assert_eq!(read.close, 447);
}

#[test]
fn a_read_is_of_the_one_program_its_header_opens_beside_the_network() {
    assert_eq!(placed_at("halo", [light::NETWORK, "halo"]), "halo");
    assert_eq!(placed_at("speech", [light::NETWORK, "voice"]), "voice");
    assert_eq!(placed_at(light::NETWORK, [light::NETWORK]), light::NETWORK);
    assert_eq!(
        placed_at("speech", [light::NETWORK, "voice", "chat"]),
        "speech"
    );
}

#[test]
fn only_the_networks_place_row_naming_the_log_binds_a_program_to_it() {
    assert!(binds(&[Sought::Written(b"voice".to_vec())], "voice"));
    assert!(!binds(&[Sought::Written(b"chat".to_vec())], "voice"));
    assert!(!binds(&[Sought::Missing], "voice"));
    assert!(!binds(&[], "voice"));
}

fn placed(log: &str, size: u64) -> Vec<abi::ProgramRoot> {
    vec![abi::ProgramRoot {
        program: log.to_owned(),
        root: abi::Root([0; 32]),
        size,
    }]
}

async fn bound_through(
    program: &str,
    answers: Vec<Proof>,
) -> (Result<Vec<Sought>, String>, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings(), &first).unwrap();
    let answers = Mutex::new(answers.into_iter());
    let asked = Mutex::new(Vec::new());
    let proved = |prove: Prove| {
        asked.lock().unwrap().push(prove.program.clone());
        let answer = answers.lock().unwrap().next();
        async move { answer.ok_or_else(|| "no answer left".to_owned()) }
    };
    let past = |height: u64| async move { Ok(height + 1) };
    let rows = [Seek {
        key: b"row".to_vec(),
        value: None,
    }];
    let sought = light.bound_seeking(program, &rows, 0, proved, past).await;
    (sought, asked.into_inner().unwrap())
}

#[tokio::test]
async fn a_read_in_its_own_log_asks_the_network_nothing() {
    let answers = vec![proof(placed("halo", 9), b"row", written(b"value"))];
    let (sought, asked) = bound_through("halo", answers).await;
    assert_eq!(sought.unwrap(), [Sought::Written(b"value".to_vec())]);
    assert_eq!(asked, ["halo"]);
}

#[tokio::test]
async fn a_read_in_its_places_log_holds_once_the_network_places_it_there() {
    let key = host::place("speech");
    let answers = vec![
        proof(placed("voice", 9), b"row", written(b"value")),
        proof(Vec::new(), &key, written(b"voice")),
    ];
    let (sought, asked) = bound_through("speech", answers).await;
    assert_eq!(sought.unwrap(), [Sought::Written(b"value".to_vec())]);
    assert_eq!(asked, ["speech", light::NETWORK]);
}

#[tokio::test]
async fn a_read_in_a_log_the_network_places_elsewhere_is_refused() {
    let key = host::place("speech");
    let answers = vec![
        proof(placed("voice", 9), b"row", written(b"value")),
        proof(Vec::new(), &key, written(b"chat")),
    ];
    let (sought, asked) = bound_through("speech", answers).await;
    let why = sought.unwrap_err();
    assert!(why.contains("log of voice"), "{why}");
    assert_eq!(asked, ["speech", light::NETWORK]);
}

async fn proof_through(
    program: &str,
    answers: Vec<Proof>,
) -> (Result<(u64, Proved), String>, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings(), &first).unwrap();
    let mut answers = answers.into_iter();
    let given = answers.next().unwrap();
    let answers = Mutex::new(answers);
    let asked = Mutex::new(Vec::new());
    let proved = |prove: Prove| {
        asked.lock().unwrap().push(prove.program.clone());
        let answer = answers.lock().unwrap().next();
        async move { answer.ok_or_else(|| "no answer left".to_owned()) }
    };
    let prove = Prove {
        program: program.into(),
        rows: Vec::new(),
    };
    let bound = light.bound_proof(&prove, given, proved).await;
    (bound, asked.into_inner().unwrap())
}

#[tokio::test]
async fn a_proof_in_its_own_log_asks_the_network_nothing() {
    let answers = vec![proof(placed("halo", 9), b"row", written(b"value"))];
    let (bound, asked) = proof_through("halo", answers).await;
    assert_eq!(bound.unwrap().0, 447);
    assert!(asked.is_empty());
}

#[tokio::test]
async fn a_proof_in_its_places_log_is_handed_over_once_the_close_places_it_there() {
    let key = host::place("speech");
    let answers = vec![
        proof(placed("voice", 9), b"row", written(b"value")),
        proof(Vec::new(), &key, written(b"voice")),
    ];
    let (bound, asked) = proof_through("speech", answers).await;
    let (height, proved) = bound.unwrap();
    assert_eq!(height, 447);
    assert_eq!(proved.rows.len(), 1);
    assert_eq!(proved.rows[0].key, b"row");
    assert_eq!(asked, [light::NETWORK]);
}

#[tokio::test]
async fn a_proof_in_a_log_the_close_places_elsewhere_is_refused() {
    let key = host::place("speech");
    let answers = vec![
        proof(placed("voice", 9), b"row", written(b"value")),
        proof(Vec::new(), &key, written(b"chat")),
    ];
    let (bound, asked) = proof_through("speech", answers).await;
    let why = bound.unwrap_err();
    assert!(why.contains("log of voice"), "{why}");
    assert_eq!(asked, [light::NETWORK]);
}

#[test]
fn a_light_node_verifies_only_when_its_settings_say_so() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let verifying = LightNode::open(&workspace, &settings(), &first).unwrap();
    assert!(verifying.verifies());
    let told = LightSettings {
        verify: false,
        ..settings()
    };
    let trusting = LightNode::open(&workspace, &told, &first).unwrap();
    assert!(!trusting.verifies());
}

#[test]
fn an_exact_scan_admits_only_its_own_key() {
    let scan = exact(b"queue/assigned");
    assert!(scan.admits(b"queue/assigned"));
    assert!(!scan.admits(b"queue/assigned\0"));
    assert!(!scan.admits(b"queue/assigne"));
    assert_eq!(scan.limit, Some(1));
}

#[tokio::test]
async fn an_unverified_read_takes_each_row_as_its_node_tells_it() {
    let asked = Mutex::new(Vec::new());
    let scan = |scan: Scan| {
        asked.lock().unwrap().push(scan.lo.clone());
        let entries = match scan.lo.as_slice() {
            b"held" => vec![Entry {
                key: b"held".to_vec(),
                value: b"value".to_vec(),
            }],
            b"near" => vec![Entry {
                key: b"near\0".to_vec(),
                value: b"other".to_vec(),
            }],
            _ => Vec::new(),
        };
        async move { Ok(entries) }
    };
    let rows: Vec<Seek> = [b"held".as_slice(), b"near", b"gone"]
        .iter()
        .map(|key| Seek {
            key: key.to_vec(),
            value: None,
        })
        .collect();
    let sought = told(&rows, scan).await.unwrap();
    assert_eq!(
        sought,
        [
            Sought::Written(b"value".to_vec()),
            Sought::Missing,
            Sought::Missing
        ]
    );
    assert_eq!(
        asked.into_inner().unwrap(),
        [b"held".to_vec(), b"near".to_vec(), b"gone".to_vec()]
    );
}

#[tokio::test]
async fn an_unverified_read_stops_on_a_node_that_does_not_answer() {
    let scan = |_: Scan| async { Err::<Vec<Entry>, String>("refused".to_owned()) };
    let rows = [Seek {
        key: b"held".to_vec(),
        value: None,
    }];
    assert_eq!(told(&rows, scan).await, Err("refused".to_owned()));
}

enum Answered {
    Cut,
    With(u16, Vec<u8>),
}

async fn scripted(at: std::path::PathBuf, answers: Vec<Answered>) -> (Client, Arc<AtomicUsize>) {
    let listener = tokio::net::UnixListener::bind(&at).unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = asked.clone();
    tokio::spawn(async move {
        for answer in answers {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_asked(&mut stream).await;
            counted.fetch_add(1, Ordering::SeqCst);
            let Answered::With(status, body) = answer else {
                continue;
            };
            let head = format!(
                "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
        }
    });
    (Client::over_unix(at).unwrap(), asked)
}

async fn read_asked(stream: &mut tokio::net::UnixStream) {
    let mut read = Vec::new();
    loop {
        let end = read.windows(4).position(|window| window == b"\r\n\r\n");
        if let Some(end) = end {
            let head = String::from_utf8_lossy(&read[..end]).to_ascii_lowercase();
            let body = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |length| length.trim().parse::<usize>().unwrap());
            let whole = read.len() >= end + 4 + body;
            if whole {
                return;
            }
        }
        let mut chunk = [0; 4096];
        let n = stream.read(&mut chunk).await.unwrap();
        if n == 0 {
            return;
        }
        read.extend_from_slice(&chunk[..n]);
    }
}

fn told_by(dir: &std::path::Path, first: &Client) -> LightNode {
    let workspace = Workspace::at(dir);
    let as_told = LightSettings {
        verify: false,
        ..settings()
    };
    LightNode::open(&workspace, &as_told, first).unwrap()
}

fn assigned() -> [Seek; 1] {
    [Seek {
        key: b"queue/assigned".to_vec(),
        value: None,
    }]
}

#[tokio::test]
async fn a_read_its_node_cuts_ends_with_the_cut_and_never_asks_the_node_again() {
    let entries = abi::encode(&vec![Entry {
        key: b"queue/assigned".to_vec(),
        value: b"row".to_vec(),
    }]);
    let dir = tempfile::tempdir().unwrap();
    let answers = vec![Answered::Cut, Answered::With(200, entries)];
    let (node, asked) = scripted(dir.path().join("node.sock"), answers).await;
    let light = told_by(dir.path(), &node);
    let read = light.seek("model", &assigned(), 0).await;
    assert!(read.is_err(), "{read:?}");
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

async fn pinned_through(at: u64, answer: Proof) -> Result<Vec<Sought>, String> {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings(), &first).unwrap();
    let answer = Mutex::new(Some(answer));
    let proved = |_: Prove| {
        let answer = answer.lock().unwrap().take();
        async move { answer.ok_or_else(|| "asked twice".to_owned()) }
    };
    let rows = [Seek {
        key: b"row".to_vec(),
        value: None,
    }];
    light.pinned_seeking("halo", &rows, at, proved).await
}

#[tokio::test]
async fn a_pinned_read_takes_the_rows_its_node_proves_at_exactly_its_pin() {
    let sought = pinned_through(447, found(b"row", b"value")).await;
    assert_eq!(sought.unwrap(), [Sought::Written(b"value".to_vec())]);
}

#[tokio::test]
async fn a_pinned_read_refuses_a_proof_at_any_close_but_its_pin() {
    let why = pinned_through(446, found(b"row", b"value"))
        .await
        .unwrap_err();
    assert!(why.contains("close at 447, not at its pin 446"), "{why}");
}

#[tokio::test]
async fn a_pinned_read_fails_when_the_light_nodes_trust_is_past_its_close() {
    let why = pinned_through(447, early(330, 384)).await.unwrap_err();
    assert!(why.contains("behind the light node's trust"), "{why}");
}

#[tokio::test]
async fn a_pinned_read_fails_when_the_log_no_longer_holds_its_pin() {
    let unheld = proof(Vec::new(), b"row", Found::Unheld);
    let why = pinned_through(447, unheld).await.unwrap_err();
    assert!(why.contains("no longer holds row"), "{why}");
}

fn certified(epoch: u8) -> Proved {
    let mut certificate = vec![epoch, 0, 0];
    certificate.extend([0; 32]);
    certificate.extend(1_u64.to_be_bytes());
    certificate.extend([1, 1]);
    certificate.extend([0; 64]);
    let header = Header {
        kind: CertificateKind::Ed25519SimplexFinalize,
        block: Vec::new(),
        certificate,
        roots: Vec::new(),
        roots_proof: Vec::new(),
        validators: vec![vec![7; 32]],
        validators_proof: StateProof {
            location: 0,
            proof: Vec::new(),
        },
    };
    Proved {
        header,
        rows: Vec::new(),
    }
}

#[tokio::test]
async fn a_pinned_read_is_checked_under_the_trust_taken_with_its_pin_not_one_moved_since() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings(), &first).unwrap();
    let pinned_under = light.trusted().unwrap();
    light.moved(trust("duckpond", 64, 6)).unwrap();
    let prove = |_: Prove| async { Ok::<Proved, String>(certified(5)) };
    let rows = [Seek {
        key: b"row".to_vec(),
        value: None,
    }];
    let why = light
        .pinned(&pinned_under, "halo", &rows, 447, prove)
        .await
        .unwrap_err();
    assert!(!why.contains("behind the light node's trust"), "{why}");
    assert!(why.contains("finalizes another block"), "{why}");
    let moved = light.trusted().unwrap();
    let why = light
        .pinned(&moved, "halo", &rows, 447, prove)
        .await
        .unwrap_err();
    assert!(why.contains("behind the light node's trust"), "{why}");
}

#[tokio::test]
async fn a_runs_proof_is_checked_under_the_trust_taken_with_its_close_pin_not_one_moved_since() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let first = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings(), &first).unwrap();
    let pinned_under = light.trusted().unwrap();
    light.moved(trust("duckpond", 64, 6)).unwrap();
    let prove = |_: Prove| async { Ok::<Proved, String>(certified(5)) };
    let asked = Prove {
        program: "halo".into(),
        rows: Vec::new(),
    };
    let why = light
        .proof(&pinned_under, &asked, certified(5), prove)
        .await
        .unwrap_err();
    assert!(!why.contains("the node proves no close"), "{why}");
    assert!(why.contains("finalizes another block"), "{why}");
    let moved = light.trusted().unwrap();
    let why = light
        .proof(&moved, &asked, certified(5), prove)
        .await
        .unwrap_err();
    assert!(
        why.contains("the node proves no close from the trusted epoch 6 on"),
        "{why}"
    );
}
