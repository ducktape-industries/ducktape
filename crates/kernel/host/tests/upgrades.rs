//! An upgrade is tried before it lands: code that does not load, or that does not answer for the
//! role its program fills, leaves the running code, its waiting calls and the role as they were on
//! every node alike, and an epoch whose seats cannot be used keeps the ones before it. Code nobody
//! prepared waits for the validators that do, and no block compiles it.
use std::collections::BTreeSet;
use std::sync::Arc;

use abi::kernel::programs::{Ask as Told, Entry};
use abi::kernel::validators;
use abi::{BlobId, HashKind, HostOp, HostReply, Message, Outcome, Scan, carrier, role};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_awaiter::Plan;
use fixture_halo as halo;
use fixture_oracle::Ask;
use fixture_probe::{Reply, Step, UPGRADED_FROM, UPGRADES};
use fixture_programs::Change;
use fixture_wasm::{
    ACCESS, AWAITER, AWAITS, BLOBS as BLOBS_PROGRAM, HALO, IDENTITY, ORACLE, PROBE, PROBE_BATCH,
    PROGRAMS, RELAY, VALSET,
};
use host::{
    Applied, Block, BlockId, Founding, Genesis, Host, Layer, Limits, Listed, NETWORK, PARKED,
    Submission, Tip, Wanted,
};

const SIGNER: &[u8] = b"signer";
const TIME: u64 = 1_700_000_000;
const EPOCH: u64 = 4;
const NO_WASM: &[u8] = b"no wasm";

type Ctx = deterministic::Context;

fn key(seed: u64) -> Vec<u8> {
    PrivateKey::from_seed(seed).public_key().as_ref().to_vec()
}

fn founding(program: &str, code: &[u8], params: Vec<u8>, roles: &[&str]) -> Founding {
    Founding {
        program: program.to_owned(),
        code: code.to_vec(),
        params,
        roles: roles.iter().map(|role| (*role).to_owned()).collect(),
    }
}

fn no_lanes() -> Vec<u8> {
    abi::encode(&halo::Genesis { lanes: Vec::new() })
}

fn genesis() -> Genesis {
    let held = vec![(SIGNER.to_vec(), 1u64)];
    let idle = abi::encode(&Vec::<Step>::new());
    Genesis {
        network: b"net".to_vec(),
        validators: vec![validators::Member {
            key: key(1),
            address: Some("v1:1".into()),
            halo: "v1:1".into(),
        }],
        programs: vec![
            founding("programs", PROGRAMS, Vec::new(), &[role::PROGRAMS]),
            founding("valset", VALSET, Vec::new(), &[role::VALIDATORS]),
            founding("identity", IDENTITY, abi::encode(&held), &[role::IDENTITY]),
            founding("blobs", BLOBS_PROGRAM, Vec::new(), &[role::BLOBS]),
            founding("awaits", AWAITS, Vec::new(), &[role::AWAITS]),
            founding("halo", HALO, no_lanes(), &[role::HALO]),
            founding("access", ACCESS, Vec::new(), &[role::ACCESS]),
            founding("awaiter", AWAITER, Vec::new(), &[]),
            founding("oracle", ORACLE, Vec::new(), &[]),
            founding("probe", PROBE, idle, &[]),
        ],
        blobs: Vec::new(),
        hooks: Vec::new(),
        limits: Some(Limits::default()),
        epoch_length: EPOCH,
        block_time_ms: std::num::NonZeroU64::MIN,
        time: TIME,
        member_cap: 2,
        founder: None,
        queries: validators::QueryPolicy::Signed,
    }
}

fn block_id(height: u64) -> BlockId {
    let mut id = [0u8; 32];
    id[..8].copy_from_slice(&height.to_be_bytes());
    id
}

fn block(height: u64, sent: Vec<(&str, Vec<u8>)>) -> Block {
    signed_by(SIGNER, height, sent)
}

fn signed_by(signer: &[u8], height: u64, sent: Vec<(&str, Vec<u8>)>) -> Block {
    let submissions = sent
        .into_iter()
        .enumerate()
        .map(|(n, (target, payload))| Submission {
            signer: signer.to_vec(),
            anchor: Tip {
                height: height - 1,
                id: block_id(height - 1),
            },
            salt: Some(height * 64 + n as u64),
            target: target.to_owned(),
            payload,
            client: None,
        })
        .collect();
    Block {
        height,
        id: block_id(height),
        time: TIME + height,
        submissions,
    }
}

fn with(mut block: Block, more: Block) -> Block {
    block.submissions.extend(more.submissions);
    block
}

async fn found(context: Ctx, dir: &std::path::Path) -> Host<Ctx> {
    Host::found(context, "net", dir, block_id(0), genesis())
        .await
        .unwrap()
        .0
}

async fn quiet(host: &mut Host<Ctx>, height: u64) -> Applied {
    host.apply(block(height, Vec::new())).await.unwrap()
}

fn code_of(body: &[u8]) -> BlobId {
    let framed = blob::frame(host::CODE_KIND, body).unwrap();
    blob::id_of(HashKind::Sha256, &framed).unwrap()
}

fn put(body: &[u8]) -> (&'static str, Vec<u8>) {
    let put = Step::Op(HostOp::BlobPutAlone {
        hash: HashKind::Sha256,
        kind: host::CODE_KIND.to_owned(),
        body: body.to_vec(),
    });
    ("probe", abi::encode(&vec![put]))
}

fn change(change: Change) -> (&'static str, Vec<u8>) {
    ("programs", abi::encode(&change))
}

fn set(program: &str, code: &[u8]) -> (&'static str, Vec<u8>) {
    set_with(program, code, Vec::new())
}

fn set_with(program: &str, code: &[u8], params: Vec<u8>) -> (&'static str, Vec<u8>) {
    change(Change::Set(Entry {
        program: program.into(),
        code: code_of(code),
        params,
    }))
}

fn remove(program: &str) -> (&'static str, Vec<u8>) {
    change(Change::Remove(program.to_owned()))
}

fn fill(role: &str, program: &str) -> (&'static str, Vec<u8>) {
    change(Change::Fill {
        role: role.into(),
        program: Some(program.into()),
    })
}

fn wait() -> (&'static str, Vec<u8>) {
    ("awaiter", waits_on_the_oracle())
}

fn waits_on_the_oracle() -> Vec<u8> {
    let plan = Plan {
        target: "oracle".into(),
        acting: None,
        carried: false,
        asks: vec![abi::encode(&Ask::Later)],
        together: false,
        kept: 0,
        fail: false,
        spin: false,
    };
    abi::encode(&plan)
}

fn parked_frames(host: &Host<Ctx>) -> Vec<Vec<u8>> {
    let view = host.view(Layer::Confirmed);
    let frames = view.scan(PARKED, &Scan::prefix(b"frame/")).unwrap();
    frames.into_iter().map(|frame| frame.key).collect()
}

fn waiting(host: &Host<Ctx>) -> usize {
    parked_frames(host).len()
}

fn refused(host: &Host<Ctx>, program: &str) -> bool {
    let row = format!("unadmitted/{program}");
    host.view(Layer::Confirmed)
        .get(NETWORK, row.as_bytes())
        .unwrap()
        .is_some()
}

fn unprepared(host: &Host<Ctx>, program: &str) -> Option<BlobId> {
    let row = format!("unprepared/{program}");
    let kept = host.view(Layer::Confirmed);
    let kept = kept.get(NETWORK, row.as_bytes()).unwrap();
    kept.map(|code| abi::decode(&code).unwrap())
}

fn told(host: &Host<Ctx>, height: u64) -> Option<Told> {
    host.view(Layer::Confirmed)
        .get("programs", &fixture_programs::told_key(height))
        .unwrap()
        .map(|told| abi::decode(&told).unwrap())
}

fn runs(host: &Host<Ctx>, program: &str) -> Option<BlobId> {
    host.programs().unwrap().get(program).copied()
}

fn filling<'a>(host: &'a Host<Ctx>, role: &str) -> Option<&'a str> {
    host.roles().get(role).map(String::as_str)
}

#[test]
fn an_upgrade_whose_code_the_network_does_not_hold_leaves_the_running_program_and_its_calls() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        host.apply(block(1, vec![wait(), set("awaiter", b"held by nobody")]))
            .await
            .unwrap();
        for height in 2..4 {
            quiet(&mut host, height).await;
            assert_eq!(runs(&host, "awaiter"), Some(code_of(AWAITER)));
            assert_eq!(waiting(&host), 1);
            assert!(refused(&host, "awaiter"));
        }
    });
}

struct Unloadable {
    roots: Vec<[u8; 32]>,
    waiting: usize,
    refused: bool,
    code: Option<BlobId>,
}

async fn unloadable(context: Ctx, restarts: bool) -> Unloadable {
    let dir = tempfile::tempdir().unwrap();
    let mut host = found(context.child("found"), dir.path()).await;
    host.apply(block(1, vec![put(NO_WASM), wait()]))
        .await
        .unwrap();
    host.apply(block(2, vec![set("awaiter", NO_WASM)]))
        .await
        .unwrap();
    quiet(&mut host, 3).await;
    host.apply(block(4, vec![wait()])).await.unwrap();
    if restarts {
        drop(host);
        host = Host::open(context.child("reopened"), "net", dir.path(), TIME)
            .await
            .unwrap();
    }
    let mut roots = Vec::new();
    for height in 5..=6 {
        roots.push(quiet(&mut host, height).await.root.0);
    }
    Unloadable {
        roots,
        waiting: waiting(&host),
        refused: refused(&host, "awaiter"),
        code: runs(&host, "awaiter"),
    }
}

#[test]
fn an_upgrade_whose_code_does_not_load_leaves_a_restarted_node_where_the_others_are() {
    let unbroken = deterministic::Runner::default().start(|context| unloadable(context, false));
    let restarted = deterministic::Runner::default().start(|context| unloadable(context, true));
    assert_eq!(unbroken.roots, restarted.roots);
}

#[test]
fn an_upgrade_whose_code_does_not_load_cancels_no_waiting_call_and_says_so_in_state() {
    let kept = deterministic::Runner::default().start(|context| unloadable(context, false));
    assert_eq!(kept.waiting, 2);
    assert_eq!(kept.code, Some(code_of(AWAITER)));
    assert!(kept.refused);
}

#[test]
fn a_refused_upgrade_is_forgotten_once_the_roster_names_code_that_runs() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        for (height, code) in [(2, AWAITER), (5, ORACLE)] {
            host.apply(block(
                height - 1,
                vec![put(NO_WASM), set("awaiter", NO_WASM)],
            ))
            .await
            .unwrap();
            let named = host.apply(block(height, vec![set("awaiter", code)])).await;
            named.unwrap();
            assert!(refused(&host, "awaiter"), "height {height}");
            quiet(&mut host, height + 1).await;
            assert!(!refused(&host, "awaiter"), "height {height}");
            assert_eq!(runs(&host, "awaiter"), Some(code_of(code)));
        }
    });
}

#[test]
fn the_code_a_program_stops_running_is_deleted_once_nothing_names_it() {
    deterministic::Runner::default().start(|context| async move {
        let stops = [
            ("replaced", vec![set("fresh", ORACLE), set("fresh", PROBE)]),
            ("removed", vec![remove("fresh")]),
            ("removed_after", vec![set("fresh", ORACLE), remove("fresh")]),
        ];
        for (label, mut stops) in stops {
            let last = stops.pop().unwrap();
            let dir = tempfile::tempdir().unwrap();
            let mut host = found(context.child(label), dir.path()).await;
            let code = code_of(RELAY);
            host.apply(block(1, vec![put(RELAY), set("fresh", RELAY)]))
                .await
                .unwrap();
            quiet(&mut host, 2).await;
            assert_eq!(runs(&host, "fresh"), Some(code), "{label}");
            let let_go = Step::Op(HostOp::BlobRelease(code));
            host.apply(block(3, vec![("probe", abi::encode(&vec![let_go]))]))
                .await
                .unwrap();
            host.blobs().retention().swept();
            assert!(host.blobs().has(&code).unwrap(), "{label}: it still runs");

            for stop in stops {
                host.apply(block(4, vec![stop])).await.unwrap();
                quiet(&mut host, 5).await;
                assert_ne!(runs(&host, "fresh"), Some(code), "{label}");
                host.blobs().retention().swept();
                assert!(host.blobs().has(&code).unwrap(), "{label}: it just ran");
            }
            let height = host.height().unwrap() + 1;
            host.apply(block(height, vec![last])).await.unwrap();
            quiet(&mut host, height + 1).await;
            assert_ne!(runs(&host, "fresh"), Some(code), "{label}");
            host.blobs().retention().swept();
            assert!(!host.blobs().has(&code).unwrap(), "{label}");
        }
    });
}

async fn network_goes_on(host: &mut Host<Ctx>, height: u64) {
    host.apply(block(height, vec![set("fresh", ORACLE)]))
        .await
        .unwrap();
    for height in height + 1..=height + 2 * EPOCH {
        quiet(host, height).await;
    }
    assert_eq!(runs(host, "fresh"), Some(code_of(ORACLE)));
    let epoch = host.height().unwrap() / EPOCH;
    assert_eq!(host.epoch_validators(epoch).unwrap(), Some(vec![key(1)]));
}

async fn holds_its_code(context: Ctx, program: &str, code: &[u8]) {
    let dir = tempfile::tempdir().unwrap();
    let mut host = found(context.child("found"), dir.path()).await;
    let running = runs(&host, program);
    host.apply(block(1, vec![set(program, code)]))
        .await
        .unwrap();
    quiet(&mut host, 2).await;
    assert_eq!(runs(&host, program), running);
    assert!(refused(&host, program));
    network_goes_on(&mut host, 3).await;
}

#[test]
fn a_validators_build_that_does_not_answer_does_not_land() {
    deterministic::Runner::default()
        .start(|context| async move { holds_its_code(context, "valset", PROBE).await });
}

#[test]
fn an_identity_build_that_does_not_answer_does_not_land() {
    deterministic::Runner::default()
        .start(|context| async move { holds_its_code(context, "identity", PROBE).await });
}

#[test]
fn a_programs_build_that_does_not_answer_does_not_land() {
    deterministic::Runner::default()
        .start(|context| async move { holds_its_code(context, "programs", PROBE).await });
}

#[test]
fn an_awaits_build_that_does_not_answer_does_not_land() {
    deterministic::Runner::default()
        .start(|context| async move { holds_its_code(context, "awaits", PROBE).await });
}

#[test]
fn a_blobs_build_that_does_not_answer_does_not_land() {
    deterministic::Runner::default()
        .start(|context| async move { holds_its_code(context, "blobs", PROBE).await });
}

#[test]
fn a_halo_build_that_does_not_answer_does_not_land() {
    deterministic::Runner::default()
        .start(|context| async move { holds_its_code(context, "halo", PROBE).await });
}

#[test]
fn code_held_after_its_landing_height_lands_with_no_other_change() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        host.apply(block(1, vec![set("awaiter", RELAY), set("fresh", RELAY)]))
            .await
            .unwrap();
        quiet(&mut host, 2).await;
        assert_eq!(runs(&host, "awaiter"), Some(code_of(AWAITER)));
        assert_eq!(runs(&host, "fresh"), None);
        assert!(refused(&host, "awaiter") && refused(&host, "fresh"));
        host.apply(block(3, vec![put(RELAY)])).await.unwrap();
        quiet(&mut host, 4).await;
        for program in ["awaiter", "fresh"] {
            assert_eq!(runs(&host, program), Some(code_of(RELAY)), "{program}");
            assert!(!refused(&host, program), "{program}");
        }
    });
}

#[test]
fn a_build_refused_for_a_role_lands_once_the_role_has_moved() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let moves = vec![
            set("awaits", PROBE),
            set("tickets", AWAITS),
            fill(role::AWAITS, "tickets"),
        ];
        host.apply(block(1, moves)).await.unwrap();
        quiet(&mut host, 2).await;
        assert_eq!(runs(&host, "awaits"), Some(code_of(AWAITS)));
        assert!(refused(&host, "awaits"));
        assert_eq!(filling(&host, role::AWAITS), Some("tickets"));
        quiet(&mut host, 3).await;
        assert_eq!(runs(&host, "awaits"), Some(code_of(PROBE)));
        assert!(!refused(&host, "awaits"));
    });
}

#[test]
fn a_role_stays_with_the_program_that_answers_for_it() {
    deterministic::Runner::default().start(|context| async move {
        for (label, role, program) in [
            ("validators", role::VALIDATORS, "valset"),
            ("identity", role::IDENTITY, "identity"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut host = found(context.child(label), dir.path()).await;
            let roles = host.roles().clone();
            let moved = vec![fill(role, "probe"), remove(program)];
            host.apply(block(1, moved)).await.unwrap();
            quiet(&mut host, 2).await;
            assert_eq!(host.roles(), &roles, "{role}");
            assert!(runs(&host, program).is_some(), "{role}");
            network_goes_on(&mut host, 3).await;
        }
    });
}

#[test]
fn a_role_moves_to_a_program_that_runs_and_answers_for_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let moves = vec![
            set("custody", BLOBS_PROGRAM),
            fill(role::BLOBS, "custody"),
            set_with("lanes", HALO, no_lanes()),
            fill(role::HALO, "lanes"),
        ];
        host.apply(block(1, moves)).await.unwrap();
        quiet(&mut host, 2).await;
        assert_eq!(filling(&host, role::BLOBS), Some("custody"));
        assert_eq!(filling(&host, role::HALO), Some("lanes"));
        network_goes_on(&mut host, 3).await;
    });
}

#[test]
fn a_role_given_to_a_program_that_does_not_run_stays_with_the_one_that_does() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let moves = vec![
            put(NO_WASM),
            set("guard", NO_WASM),
            fill(role::ACCESS, "guard"),
            remove("access"),
            set("clock", NO_WASM),
            fill(role::SCHEDULER, "clock"),
        ];
        host.apply(block(1, moves)).await.unwrap();
        for height in 2..=3 {
            quiet(&mut host, height).await;
            assert_eq!(filling(&host, role::ACCESS), Some("access"));
            assert!(runs(&host, "access").is_some());
            assert_eq!(filling(&host, role::SCHEDULER), None);
        }
        host.apply(block(4, vec![set("guard", ACCESS)]))
            .await
            .unwrap();
        quiet(&mut host, 5).await;
        assert_eq!(filling(&host, role::ACCESS), Some("guard"));
        assert_eq!(runs(&host, "access"), None);
        assert_eq!(filling(&host, role::SCHEDULER), None);
    });
}

#[test]
fn a_program_takes_a_role_only_with_the_code_named_for_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let moves = vec![
            put(NO_WASM),
            set("awaiter", NO_WASM),
            fill(role::ACCESS, "awaiter"),
        ];
        host.apply(block(1, moves)).await.unwrap();
        quiet(&mut host, 2).await;
        assert_eq!(runs(&host, "awaiter"), Some(code_of(AWAITER)));
        assert_eq!(filling(&host, role::ACCESS), Some("access"));
        host.apply(block(3, vec![set("awaiter", ACCESS)]))
            .await
            .unwrap();
        quiet(&mut host, 4).await;
        assert_eq!(runs(&host, "awaiter"), Some(code_of(ACCESS)));
        assert_eq!(filling(&host, role::ACCESS), Some("awaiter"));
    });
}

#[test]
fn a_program_takes_the_roles_newly_given_to_it_together_or_not_at_all() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let roles = host.roles().clone();
        let moves = vec![fill(role::ACCESS, "probe"), fill(role::VALIDATORS, "probe")];
        host.apply(block(1, moves)).await.unwrap();
        quiet(&mut host, 2).await;
        assert_eq!(host.roles(), &roles);
    });
}

#[test]
fn a_role_that_stays_keeps_no_other_program_from_taking_its_own() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let moves = vec![
            fill(role::VALIDATORS, "probe"),
            set("guard", ACCESS),
            fill(role::ACCESS, "guard"),
        ];
        host.apply(block(1, moves)).await.unwrap();
        quiet(&mut host, 2).await;
        assert_eq!(filling(&host, role::VALIDATORS), Some("valset"));
        assert_eq!(filling(&host, role::ACCESS), Some("guard"));
    });
}

#[test]
fn an_epoch_whose_seats_cannot_be_used_keeps_the_ones_before_it() {
    let enroll = |halo: &str| fixture_valset::Op::Enroll {
        address: None,
        halo: halo.into(),
        invite: None,
    };
    let promote = |key: Vec<u8>| fixture_valset::Op::Vote(fixture_valset::Motion::Promote { key });
    let remove = |key: Vec<u8>| fixture_valset::Op::Vote(fixture_valset::Motion::Remove { key });
    let undecodable = vec![enroll("signer:1"), promote(SIGNER.to_vec())];
    let nobody = vec![remove(key(1))];
    deterministic::Runner::default().start(|context| async move {
        for (label, ops) in [("undecodable", undecodable), ("nobody", nobody)] {
            let dir = tempfile::tempdir().unwrap();
            let mut host = found(context.child(label), dir.path()).await;
            let ops = ops.iter().map(|op| ("valset", abi::encode(op))).collect();
            let voted = host.apply(block(1, ops)).await.unwrap();
            let enacted =
                |receipt: &abi::Receipt| matches!(receipt.outcome, Outcome::Applied { .. });
            assert!(voted.submissions.iter().all(enacted), "{label}");
            for height in 2..EPOCH {
                quiet(&mut host, height).await;
            }
            let seated = host.epoch_validators(1).unwrap();
            assert_eq!(seated, Some(vec![key(1)]), "{label}");
            assert_eq!(
                host.epoch_members(1).unwrap(),
                host.epoch_members(0).unwrap(),
                "{label}"
            );
        }
    });
}

const MOVED: &[u8] = b"moved";

fn write(key: &[u8], value: &[u8]) -> Step {
    Step::Op(HostOp::Set {
        key: key.to_vec(),
        value: value.to_vec(),
    })
}

fn row(host: &Host<Ctx>, key: &[u8]) -> Option<Vec<u8>> {
    let view = host.view(Layer::Confirmed);
    view.get("probe", key).unwrap()
}

fn on_upgrade(steps: Vec<Step>) -> (&'static str, Vec<u8>) {
    let script = write(UPGRADES, &abi::encode(&steps));
    ("probe", abi::encode(&vec![script]))
}

#[test]
fn new_code_moves_its_data_before_any_frame_of_the_block_it_lands_in() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let sent = vec![
            put(PROBE_BATCH),
            on_upgrade(vec![write(MOVED, b"whole")]),
            set("probe", PROBE_BATCH),
        ];
        host.apply(block(1, sent)).await.unwrap();
        assert_eq!(row(&host, MOVED), None);
        let read = abi::encode(&vec![Step::Op(HostOp::Get(MOVED.to_vec()))]);
        let landed = host.apply(block(2, vec![("probe", read)])).await.unwrap();
        let Outcome::Applied { output } = &landed.submissions[0].outcome else {
            panic!("{:?}", landed.submissions[0].outcome);
        };
        let seen: Vec<Reply> = abi::decode(output).unwrap();
        let moved = Reply::Host(HostReply::Value(Some(b"whole".to_vec())));
        assert_eq!(seen, [moved]);
        assert_eq!(
            row(&host, UPGRADED_FROM),
            Some(abi::encode(&code_of(PROBE)))
        );
        assert_eq!(runs(&host, "probe"), Some(code_of(PROBE_BATCH)));
        host.apply(block(
            3,
            vec![("probe", abi::encode(&vec![write(MOVED, b"kept")]))],
        ))
        .await
        .unwrap();
        quiet(&mut host, 4).await;
        assert_eq!(row(&host, MOVED), Some(b"kept".to_vec()));
    });
}

#[test]
fn a_call_the_new_code_makes_as_it_lands_waits_on_and_only_the_old_codes_calls_are_cancelled() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let empty_section = [0, 2, 1, b'n'];
        let newer = [AWAITER, &empty_section].concat();
        let asks_the_new_awaiter = Step::Op(HostOp::Emit(Message {
            target: "awaiter".into(),
            payload: waits_on_the_oracle(),
            reply: false,
            acting: None,
        }));
        let sent = vec![
            wait(),
            put(&newer),
            put(PROBE_BATCH),
            on_upgrade(vec![asks_the_new_awaiter]),
            set("awaiter", &newer),
            set("probe", PROBE_BATCH),
        ];
        host.apply(block(1, sent)).await.unwrap();
        let by_the_old_code = parked_frames(&host);
        assert_eq!(by_the_old_code.len(), 1);
        quiet(&mut host, 2).await;
        assert_eq!(runs(&host, "awaiter"), Some(code_of(&newer)));
        assert_eq!(runs(&host, "probe"), Some(code_of(PROBE_BATCH)));
        let by_the_new_code = parked_frames(&host);
        assert_eq!(by_the_new_code.len(), 1);
        assert_ne!(by_the_new_code, by_the_old_code);
    });
}

async fn cannot_move(context: Ctx, restarts: bool) -> Vec<[u8; 32]> {
    let dir = tempfile::tempdir().unwrap();
    let mut host = found(context.child("found"), dir.path()).await;
    let half = vec![write(MOVED, b"half"), Step::Fail("no room".into())];
    let sent = vec![
        put(PROBE_BATCH),
        on_upgrade(half),
        set("probe", PROBE_BATCH),
    ];
    host.apply(block(1, sent)).await.unwrap();
    quiet(&mut host, 2).await;
    if restarts {
        drop(host);
        host = Host::open(context.child("reopened"), "net", dir.path(), TIME)
            .await
            .unwrap();
    }
    let mut roots = Vec::new();
    for height in 3..=4 {
        roots.push(quiet(&mut host, height).await.root.0);
    }
    assert_eq!(runs(&host, "probe"), Some(code_of(PROBE)));
    assert_eq!(row(&host, MOVED), None);
    assert_eq!(row(&host, UPGRADED_FROM), None);
    assert!(refused(&host, "probe"));
    let written = block(5, vec![("probe", abi::encode(&vec![write(MOVED, b"old")]))]);
    host.apply(written).await.unwrap();
    assert_eq!(row(&host, MOVED), Some(b"old".to_vec()));
    roots
}

#[test]
fn new_code_that_cannot_move_its_data_leaves_the_old_code_on_the_old_data() {
    let unbroken = deterministic::Runner::default().start(|context| cannot_move(context, false));
    let restarted = deterministic::Runner::default().start(|context| cannot_move(context, true));
    assert_eq!(unbroken, restarted);
}

fn tells_of(most: Option<u64>) -> (&'static str, Vec<u8>) {
    change(Change::Tells(most))
}

fn tells() -> (&'static str, Vec<u8>) {
    tells_of(Some(u64::MAX))
}

fn prepared(height: u64, seed: u64, codes: &[&[u8]]) -> Block {
    let acts = codes.iter().map(|code| {
        let code = code_of(code);
        let act = carrier::Act::Programs(carrier::programs::Act::Prepared { code });
        (carrier::PROGRAM, abi::encode(&act))
    });
    signed_by(&key(seed), height, acts.collect())
}

/// Code that does as `code` does and is another blob.
fn another(code: &[u8]) -> Vec<u8> {
    const NAMELESS_SECTION: [u8; 3] = [0, 1, 0];
    [code, &NAMELESS_SECTION].concat()
}

fn told_to_wait(programs: &[&str]) -> Option<Told> {
    Some(Told::Landed {
        refused: Vec::new(),
        roles: Vec::new(),
        waits: programs.iter().map(|it| (*it).to_owned()).collect(),
    })
}

async fn reopened(context: Ctx, dir: &std::path::Path, host: Host<Ctx>) -> Host<Ctx> {
    drop(host);
    Host::open(context, "net", dir, TIME).await.unwrap()
}

async fn waits_for_its_quorum(context: Ctx, restarts: bool) -> Vec<[u8; 32]> {
    let dir = tempfile::tempdir().unwrap();
    let mut host = found(context.child("found"), dir.path()).await;
    let sent = vec![
        tells(),
        put(RELAY),
        wait(),
        set("awaiter", RELAY),
        set("fresh", RELAY),
    ];
    let mut roots = vec![host.apply(block(1, sent)).await.unwrap().root.0];
    if restarts {
        host = reopened(context.child("reopened"), dir.path(), host).await;
    }
    for height in 2..4 {
        let applied = quiet(&mut host, height).await;
        assert!(applied.admissions.is_empty());
        roots.push(applied.root.0);
        assert_eq!(runs(&host, "awaiter"), Some(code_of(AWAITER)));
        assert_eq!(runs(&host, "fresh"), None);
        assert_eq!(waiting(&host), 1);
        for program in ["awaiter", "fresh"] {
            assert_eq!(unprepared(&host, program), Some(code_of(RELAY)));
            assert!(!refused(&host, program));
        }
    }
    assert_eq!(told(&host, 2), told_to_wait(&["awaiter", "fresh"]));
    assert_eq!(told(&host, 3), None, "what waits is told once");
    let signed = host.apply(prepared(4, 1, &[RELAY])).await.unwrap();
    roots.push(signed.root.0);
    assert_eq!(runs(&host, "awaiter"), Some(code_of(AWAITER)));
    if restarts {
        host = reopened(context.child("again"), dir.path(), host).await;
    }
    roots.push(quiet(&mut host, 5).await.root.0);
    for program in ["awaiter", "fresh"] {
        assert_eq!(runs(&host, program), Some(code_of(RELAY)), "{program}");
        assert_eq!(unprepared(&host, program), None, "{program}");
    }
    assert_eq!(told(&host, 5), told_to_wait(&[]));
    roots
}

#[test]
fn code_waits_for_a_quorum_that_prepared_it_and_every_node_waits_alike() {
    let unbroken =
        deterministic::Runner::default().start(|context| waits_for_its_quorum(context, false));
    let restarted =
        deterministic::Runner::default().start(|context| waits_for_its_quorum(context, true));
    assert_eq!(unbroken, restarted);
}

#[test]
fn a_block_that_lands_code_no_compiler_finishes_ends_and_the_network_goes_on() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let endless = fixture_wasm::endless();
        let sent = vec![tells(), put(&endless), set("awaiter", &endless)];
        host.apply(block(1, sent)).await.unwrap();
        quiet(&mut host, 2).await;
        assert_eq!(runs(&host, "awaiter"), Some(code_of(AWAITER)));
        network_goes_on(&mut host, 3).await;
        host.apply(block(12, vec![set("awaiter", ORACLE)]))
            .await
            .unwrap();
        quiet(&mut host, 13).await;
        assert_eq!(runs(&host, "awaiter"), Some(code_of(ORACLE)));
    });
}

#[test]
fn a_program_goes_back_at_once_to_the_code_it_ran_just_before_and_to_no_older_one() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let sent = vec![tells(), set("probe", ACCESS)];
        host.apply(block(1, sent)).await.unwrap();
        quiet(&mut host, 2).await;
        assert_eq!(runs(&host, "probe"), Some(code_of(ACCESS)));
        host = reopened(context.child("reopened"), dir.path(), host).await;
        host.apply(block(3, vec![set("probe", PROBE)]))
            .await
            .unwrap();
        quiet(&mut host, 4).await;
        assert_eq!(runs(&host, "probe"), Some(code_of(PROBE)));
        for (height, code) in [(5, RELAY), (7, AWAITER)] {
            let sent = block(height, vec![put(code), set("oracle", code)]);
            let sent = with(sent, prepared(height, 1, &[code]));
            host.apply(sent).await.unwrap();
            quiet(&mut host, height + 1).await;
            assert_eq!(runs(&host, "oracle"), Some(code_of(code)));
        }
        host.apply(block(9, vec![set("oracle", ORACLE)]))
            .await
            .unwrap();
        quiet(&mut host, 10).await;
        assert_eq!(runs(&host, "oracle"), Some(code_of(AWAITER)));
        assert_eq!(unprepared(&host, "oracle"), Some(code_of(ORACLE)));
    });
}

/// Deletes a blob the network still names.
async fn lose(host: &Host<Ctx>, id: BlobId) {
    let height = host.height().unwrap();
    let retention = host.blobs().retention();
    let names_nothing = |_: &[BlobId]| Ok::<_, String>(BTreeSet::<BlobId>::new());
    retention.committed(height, Arc::new(names_nothing));
    retention.keep(&[id], height).unwrap();
    host.mark_unnamed(&BTreeSet::new(), TIME).await.unwrap();
    host.blobs().retention().swept();
    assert!(!host.blobs().has(&id).unwrap());
}

#[test]
fn the_code_a_program_ran_just_before_stays_with_every_node_once_no_one_holds_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let relay = code_of(RELAY);
        let sent = block(1, vec![tells(), put(RELAY), set("awaiter", RELAY)]);
        let sent = with(sent, prepared(1, 1, &[RELAY]));
        host.apply(sent).await.unwrap();
        quiet(&mut host, 2).await;
        assert_eq!(runs(&host, "awaiter"), Some(relay));
        host.apply(block(3, vec![set("awaiter", ORACLE)]))
            .await
            .unwrap();
        quiet(&mut host, 4).await;
        assert_eq!(runs(&host, "awaiter"), Some(code_of(ORACLE)));
        let release = abi::encode(&vec![Step::Op(HostOp::BlobRelease(relay))]);
        host.apply(block(5, vec![("probe", release)]))
            .await
            .unwrap();
        host.mark_unnamed(&BTreeSet::from([relay]), TIME)
            .await
            .unwrap();
        host.blobs().retention().swept();
        assert!(host.blobs().has(&relay).unwrap());
        assert!(host.readable(&relay, TIME).await.unwrap());
        let framed = host.blobs().framed(&relay).unwrap().unwrap();
        lose(&host, relay).await;
        assert_eq!(host.missing_blobs().unwrap(), [relay]);
        host.blobs().write(&relay, &framed).unwrap();
        host.apply(block(6, vec![set("awaiter", PROBE)]))
            .await
            .unwrap();
        quiet(&mut host, 7).await;
        host.blobs().retention().swept();
        assert!(!host.readable(&relay, TIME).await.unwrap());
        assert!(!host.blobs().has(&relay).unwrap());
    });
}

#[test]
fn a_programs_build_that_counts_no_preparation_takes_code_in_as_it_did() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let sent = vec![tells_of(None), put(RELAY), set("awaiter", RELAY)];
        host.apply(block(1, sent)).await.unwrap();
        quiet(&mut host, 2).await;
        assert_eq!(runs(&host, "awaiter"), Some(code_of(RELAY)));
    });
}

#[test]
fn a_programs_build_that_does_not_know_who_prepared_a_code_fills_the_role_no_more() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let newer = another(PROGRAMS);
        let sent = vec![tells_of(None), put(&newer), set("programs", &newer)];
        host.apply(block(1, sent)).await.unwrap();
        quiet(&mut host, 2).await;
        assert_eq!(runs(&host, "programs"), Some(code_of(PROGRAMS)));
        assert!(refused(&host, "programs"));
        let newest = another(&newer);
        let sent = vec![tells(), put(&newest), set("programs", &newest)];
        host.apply(block(3, sent)).await.unwrap();
        quiet(&mut host, 4).await;
        assert_eq!(runs(&host, "programs"), Some(code_of(PROGRAMS)));
        host.apply(prepared(5, 1, &[&newest])).await.unwrap();
        quiet(&mut host, 6).await;
        assert_eq!(runs(&host, "programs"), Some(code_of(&newest)));
    });
}

#[test]
fn a_code_whose_signatures_cannot_be_read_waits_and_no_other_waits_with_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let codes = [another(ORACLE), another(RELAY), another(AWAITER)];
        let programs = ["awaiter", "fresh", "young"];
        let mut sent = vec![tells_of(Some(0))];
        for (program, code) in programs.iter().zip(&codes) {
            sent.extend([put(code), set(program, code)]);
        }
        let signed = prepared(1, 1, &[&codes[0], &codes[1]]);
        host.apply(with(block(1, sent), signed)).await.unwrap();
        for height in 2..4 {
            quiet(&mut host, height).await;
            assert_eq!(runs(&host, "awaiter"), Some(code_of(AWAITER)));
            assert_eq!(runs(&host, "fresh"), None);
        }
        let one_at_a_time = vec![tells_of(Some(1))];
        host.apply(block(4, one_at_a_time)).await.unwrap();
        quiet(&mut host, 5).await;
        assert_eq!(runs(&host, "awaiter"), Some(code_of(&codes[0])));
        assert_eq!(runs(&host, "fresh"), Some(code_of(&codes[1])));
        assert_eq!(runs(&host, "young"), None);
        assert_eq!(unprepared(&host, "young"), Some(code_of(&codes[2])));
    });
}

#[test]
fn the_validators_of_the_epoch_a_code_would_run_in_are_the_ones_counted() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let valset = |op: fixture_valset::Op| ("valset", abi::encode(&op));
        let vote = |motion| valset(fixture_valset::Op::Vote(motion));
        let enroll = valset(fixture_valset::Op::Enroll {
            address: None,
            halo: "v2:1".into(),
            invite: None,
        });
        let promote = vote(fixture_valset::Motion::Promote { key: key(2) });
        let remove = vote(fixture_valset::Motion::Remove { key: key(1) });
        let sent = signed_by(&key(2), 1, vec![enroll, promote, remove]);
        let sent = with(sent, prepared(1, 2, &[RELAY]));
        let set = vec![tells(), put(RELAY), set("awaiter", RELAY)];
        host.apply(with(block(1, set), sent)).await.unwrap();
        for height in 2..EPOCH {
            quiet(&mut host, height).await;
            assert_eq!(runs(&host, "awaiter"), Some(code_of(AWAITER)));
        }
        quiet(&mut host, EPOCH).await;
        assert_eq!(host.epoch_validators(1).unwrap(), Some(vec![key(2)]));
        assert_eq!(runs(&host, "awaiter"), Some(code_of(RELAY)));
    });
}

#[test]
fn a_role_whose_next_program_waits_stays_with_the_one_that_fills_it_until_the_next_runs() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let guard = another(ACCESS);
        let sent = vec![
            tells(),
            put(&guard),
            set("guard", &guard),
            fill(role::ACCESS, "guard"),
            remove("access"),
        ];
        host.apply(block(1, sent)).await.unwrap();
        for height in 2..4 {
            quiet(&mut host, height).await;
            assert_eq!(filling(&host, role::ACCESS), Some("access"));
            assert_eq!(runs(&host, "access"), Some(code_of(ACCESS)));
        }
        assert_eq!(told(&host, 2), told_to_wait(&["guard", "access"]));
        host.apply(prepared(4, 1, &[&guard])).await.unwrap();
        quiet(&mut host, 5).await;
        assert_eq!(filling(&host, role::ACCESS), Some("guard"));
        assert_eq!(runs(&host, "access"), None);
        assert_eq!(told(&host, 5), told_to_wait(&[]));
    });
}

fn wanted(code: &[u8], first: bool) -> Wanted {
    Wanted {
        code: code_of(code),
        by: Some(1),
        first,
    }
}

#[test]
fn a_node_is_told_each_code_that_waits_once_and_asks_who_signed_for_one() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let guard = another(ACCESS);
        let more = [another(ORACLE), another(PROBE)];
        let sent = vec![
            tells(),
            put(RELAY),
            put(&guard),
            set("awaiter", RELAY),
            set("access", &guard),
        ];
        let later = vec![
            put(&more[0]),
            put(&more[1]),
            set("fresh", &more[0]),
            set("young", &more[1]),
            set("old", ORACLE),
        ];
        let me = Some(vec![key(1)]);
        let unsigned = Some(Vec::new());
        let told = [
            (
                block(1, sent),
                vec![wanted(&guard, true), wanted(RELAY, false)],
                unsigned.clone(),
            ),
            (block(2, Vec::new()), Vec::new(), unsigned.clone()),
            (
                block(3, later),
                vec![
                    wanted(&more[0], false),
                    wanted(ORACLE, false),
                    wanted(&more[1], false),
                ],
                unsigned,
            ),
            (prepared(4, 1, &[RELAY]), Vec::new(), me),
            (block(5, Vec::new()), Vec::new(), None),
        ];
        let mut listed = Listed::default();
        for (block, asked, signed) in told {
            let height = block.height;
            host.apply(block).await.unwrap();
            let source = host.source();
            let preparing = source.preparing(TIME, &mut listed).await.unwrap();
            assert_eq!(preparing.asked, asked, "at {height}");
            assert_eq!(preparing.anew, height == 1, "at {height}");
            assert!(preparing.moved && preparing.counts, "at {height}");
            assert_eq!(preparing.validators, [key(1)]);
            let told = source.signers(&code_of(RELAY), TIME, &listed).await;
            assert_eq!(told.unwrap(), signed, "at {height}");
        }
        let again = host.source().preparing(TIME, &mut listed).await.unwrap();
        assert!(!again.moved && again.asked.is_empty());
    });
}

#[test]
fn a_node_prepares_code_that_runs_now_since_it_may_run_no_more_when_its_change_lands() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let sent = vec![tells(), set("fresh", ORACLE)];
        host.apply(block(1, sent)).await.unwrap();
        assert_eq!(runs(&host, "oracle"), Some(code_of(ORACLE)));
        let mut listed = Listed::default();
        let source = host.source();
        let preparing = source.preparing(TIME, &mut listed).await.unwrap();
        assert_eq!(preparing.asked, [wanted(ORACLE, false)]);
        let signed = source.signers(&code_of(ORACLE), TIME, &listed).await;
        assert_eq!(signed.unwrap(), Some(Vec::new()));
    });
}

#[test]
fn a_node_is_told_again_what_waits_once_another_program_fills_a_role() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let (guard, next) = (another(ACCESS), another(ORACLE));
        let sent = vec![tells(), put(&guard), put(&next), set("guard", &guard)];
        let sent = with(block(1, sent), prepared(1, 1, &[&guard]));
        host.apply(sent).await.unwrap();
        host.apply(block(2, vec![set("access", &next)]))
            .await
            .unwrap();
        host.apply(block(3, vec![fill(role::ACCESS, "guard")]))
            .await
            .unwrap();
        let mut listed = Listed::default();
        let source = host.source();
        let preparing = source.preparing(TIME, &mut listed).await.unwrap();
        assert_eq!(preparing.asked, [wanted(&next, true)]);
        quiet(&mut host, 4).await;
        assert_eq!(filling(&host, role::ACCESS), Some("guard"));
        let source = host.source();
        let preparing = source.preparing(TIME, &mut listed).await.unwrap();
        assert!(preparing.moved);
        assert_eq!(preparing.asked, [wanted(&next, false)]);
    });
}

#[test]
fn a_node_prepares_what_a_programs_build_that_counts_no_preparation_names() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let sent = vec![put(RELAY), set("awaiter", RELAY)];
        host.apply(block(1, sent)).await.unwrap();
        let mut listed = Listed::default();
        let source = host.source();
        let preparing = source.preparing(TIME, &mut listed).await.unwrap();
        let code = code_of(RELAY);
        let named = Wanted {
            code,
            by: None,
            first: false,
        };
        assert_eq!(preparing.asked, [named]);
        assert!(!preparing.counts);
        let waits = source.signers(&code, TIME, &listed).await.unwrap();
        assert_eq!(waits, Some(Vec::new()));
        quiet(&mut host, 2).await;
        let source = host.source();
        let preparing = source.preparing(TIME, &mut listed).await.unwrap();
        assert!(preparing.asked.is_empty());
        let waits = source.signers(&code, TIME, &listed).await.unwrap();
        assert_eq!(waits, None);
    });
}

#[test]
fn programs_is_told_at_its_block_what_the_kernel_did_with_the_roster() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let sent = vec![
            put(NO_WASM),
            set("awaiter", NO_WASM),
            set("missing", b"held by no one"),
            set("fresh", ORACLE),
            fill(role::ACCESS, "awaiter"),
        ];
        host.apply(block(1, sent)).await.unwrap();
        quiet(&mut host, 2).await;
        let Some(Told::Landed { refused, roles, .. }) = told(&host, 2) else {
            panic!("programs heard what landed at 2");
        };
        let names: Vec<&str> = refused.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["awaiter", "missing"]);
        let stayed: Vec<&str> = roles.iter().map(|(role, _)| role.as_str()).collect();
        assert_eq!(stayed, [role::ACCESS]);
        assert_eq!(filling(&host, role::ACCESS), Some("access"));
        assert_eq!(runs(&host, "fresh"), Some(code_of(ORACLE)));

        host.apply(block(
            3,
            vec![
                set("awaiter", AWAITER),
                set("missing", ORACLE),
                fill(role::ACCESS, "access"),
            ],
        ))
        .await
        .unwrap();
        quiet(&mut host, 4).await;
        let nothing_refused = Told::Landed {
            refused: Vec::new(),
            roles: Vec::new(),
            waits: Vec::new(),
        };
        assert_eq!(told(&host, 4), Some(nothing_refused));
        quiet(&mut host, 5).await;
        assert_eq!(told(&host, 5), None, "nothing lands at 5");
    });
}

#[test]
fn programs_is_told_why_a_role_stayed_and_why_a_whole_roster_was_refused() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let moves = vec![
            fill(role::VALIDATORS, "probe"),
            fill(role::ACCESS, "probe"),
            fill(role::SCHEDULER, "oracle"),
        ];
        host.apply(block(1, moves)).await.unwrap();
        quiet(&mut host, 2).await;
        let Some(Told::Landed { refused, roles, .. }) = told(&host, 2) else {
            panic!("programs heard what landed at 2");
        };
        assert!(refused.is_empty());
        let stayed: Vec<&str> = roles.iter().map(|(role, _)| role.as_str()).collect();
        assert_eq!(stayed, [role::ACCESS, role::VALIDATORS]);
        assert_eq!(filling(&host, role::ACCESS), Some("access"));
        assert_eq!(filling(&host, role::SCHEDULER), Some("oracle"));

        host.apply(block(3, vec![fill(role::VALIDATORS, "nobody")]))
            .await
            .unwrap();
        quiet(&mut host, 4).await;
        let Some(Told::Refused(refusal)) = told(&host, 4) else {
            panic!("programs heard the roster was refused at 4");
        };
        assert!(refusal.sentence.contains("nobody"), "{refusal}");
    });
}

#[test]
fn a_rename_onto_an_id_that_runs_is_refused_and_its_program_runs_on() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let onto = change(Change::Rename {
            from: "probe".into(),
            to: "oracle".into(),
        });
        host.apply(block(1, vec![onto])).await.unwrap();
        quiet(&mut host, 2).await;
        let Some(Told::Landed { refused, .. }) = told(&host, 2) else {
            panic!("programs heard what landed at 2");
        };
        let names: Vec<&str> = refused.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["probe"]);
        assert_eq!(runs(&host, "probe"), Some(code_of(PROBE)));
        assert_eq!(runs(&host, "oracle"), Some(code_of(PROBE)));
    });
}

#[test]
fn a_program_under_an_id_renamed_twice_over_can_be_removed() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let rename = |from: &str, to: &str| {
            change(Change::Rename {
                from: from.into(),
                to: to.into(),
            })
        };
        let sent = [
            rename("probe", "first/probe"),
            rename("first/probe", "second/probe"),
            set_with("first/probe", PROBE, abi::encode(&Vec::<Step>::new())),
            remove("first/probe"),
        ];
        for (height, sent) in (1..).step_by(2).zip(sent) {
            host.apply(block(height, vec![sent])).await.unwrap();
            quiet(&mut host, height + 1).await;
            let Some(Told::Landed { refused, waits, .. }) = told(&host, height + 1) else {
                panic!("programs heard what landed at {}", height + 1);
            };
            assert_eq!((refused, waits), (Vec::new(), Vec::new()));
        }
        assert_eq!(runs(&host, "first/probe"), None);
        assert_eq!(runs(&host, "second/probe"), Some(code_of(PROBE)));
    });
}

#[test]
fn a_roster_whose_renames_cannot_be_read_is_refused_and_drops_nothing() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        let before = host.programs().unwrap();
        let renamed = change(Change::Rename {
            from: "probe".into(),
            to: "owner/probe".into(),
        });
        host.apply(block(1, vec![renamed, change(Change::HoldRenames)]))
            .await
            .unwrap();
        quiet(&mut host, 2).await;
        let Some(Told::Refused(refusal)) = told(&host, 2) else {
            panic!("programs heard the roster was refused at 2");
        };
        assert_eq!(refusal.sentence, "the renames are held");
        assert_eq!(host.programs().unwrap(), before);
    });
}
