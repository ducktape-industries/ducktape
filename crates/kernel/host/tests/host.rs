use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::task::Poll;

use abi::Receipt;
use abi::role::halo::{Class, Lane, LaneId};
use abi::{
    Blob, BlobHeader, BlobId, Cause, CryptoOp, CryptoReply, Entry, Env, HashKind, HostOp,
    HostReply, ItemRef, Message, Origin, Outcome, Principal, ProgramCall, Refusal, Scan, Scheme,
    bulk, hook,
    kernel::{identity, programs, validators},
    reason, role,
};
use blob::contract as blobs;
use commonware_codec::Encode as _;
use commonware_cryptography::bls12381::primitives::group::{Private, Scalar};
use commonware_cryptography::bls12381::primitives::ops;
use commonware_cryptography::bls12381::primitives::variant::MinPk;
use commonware_cryptography::{Signer as _, ed25519};
use commonware_runtime::{Metrics as _, Runner as _, Storage as _, Supervisor as _, deterministic};
use commonware_utils::probability;
use fixture_halo as halo;
use fixture_probe::{Reply, Step};
use fixture_programs::Change;
use fixture_relay::Script;
use fixture_wasm::{
    ACCESS, AWAITS, BLOBS as BLOBS_PROGRAM, HALO, IDENTITY, PROBE, PROBE_BATCH, PROGRAMS, RELAY,
    VALSET,
};
use host::clock::Work;
use host::{
    ANCHOR_WINDOW, BLOBS, Block, BlockId, Cost, Error, Flush, Founding, FoundingBlob, Genesis,
    Hears, Host, Layer, Limits, MAX_DEPTH, NETWORK, Predicted, Queried, RECENT, Roles, SPENT,
    Snapshot, Submission, Tip,
};
use keyscheme::testkit;
use sha2::Digest as _;
use state::{Commitment, SyncTarget, commitment_name};

const SIGNER: &[u8] = b"signer";
/// Fuel that runs one relay handler and a message of it, not a chain of eight.
const FRAME_FUEL: u64 = 20_000_000;
const EPOCH_LENGTH: u64 = 4;
const TIME: u64 = 1_700_000_000;
const MERGE_NOTICE_TO_MODEL_CALL_DEPTH: u32 = 10;

type Ctx = deterministic::Context;

fn member(key: &[u8], address: &str) -> validators::Member {
    validators::Member {
        key: key.to_vec(),
        address: Some(address.to_owned()),
        halo: address.to_owned(),
    }
}

fn founding(program: &str, code: &[u8], params: Vec<u8>) -> Founding {
    Founding {
        program: program.to_owned(),
        code: code.to_vec(),
        params,
        roles: Vec::new(),
    }
}

fn filling(role: &str, mut founding: Founding) -> Founding {
    founding.roles.push(role.to_owned());
    founding
}

/// The account [`SIGNER`] holds.
const ACCOUNT: u64 = 1;

fn roles() -> Roles {
    Roles::from_iter([
        (role::PROGRAMS, "programs"),
        (role::VALIDATORS, "valset"),
        (role::IDENTITY, "identity"),
        (role::BLOBS, "blobs"),
        (role::AWAITS, "awaits"),
        (role::HALO, "halo"),
        (role::ACCESS, "access"),
    ])
}

const PING: u64 = fixture_identity::PROGRAMS_FROM + 5;

/// The lanes the halo role is founded with: `first` pinned, `second` not.
fn lanes() -> Vec<u8> {
    let founded = |name: &str, cap, pinned| halo::Founded {
        name: name.into(),
        cap,
        pinned,
    };
    abi::encode(&halo::Genesis {
        lanes: vec![
            founded("first", Class::Critical, true),
            founded("second", Class::Client, false),
        ],
    })
}

/// The programs role, the validators and identity (where [`SIGNER`] holds
/// [`ACCOUNT`]), then `programs`.
fn genesis(programs: Vec<Founding>) -> Genesis {
    let bound = vec![
        filling(role::PROGRAMS, founding("programs", PROGRAMS, Vec::new())),
        filling(role::VALIDATORS, founding("valset", VALSET, Vec::new())),
        filling(
            role::IDENTITY,
            founding(
                "identity",
                IDENTITY,
                abi::encode(&vec![(SIGNER.to_vec(), ACCOUNT)]),
            ),
        ),
        filling(role::BLOBS, founding("blobs", BLOBS_PROGRAM, Vec::new())),
    ];
    Genesis {
        network: b"net".to_vec(),
        validators: vec![member(b"v1", "v1:1")],
        programs: bound
            .into_iter()
            .chain(programs)
            .chain([
                filling(role::AWAITS, founding("awaits", AWAITS, Vec::new())),
                filling(role::HALO, founding("halo", HALO, lanes())),
                filling(role::ACCESS, founding("access", ACCESS, Vec::new())),
            ])
            .collect(),
        blobs: Vec::new(),
        hooks: Vec::new(),
        limits: Some(Limits::default()),
        epoch_length: EPOCH_LENGTH,
        time: TIME,
        member_cap: 16,
        block_time_ms: std::num::NonZeroU64::MIN,
        founder: None,
        queries: abi::kernel::validators::QueryPolicy::Signed,
    }
}

fn standard() -> Genesis {
    genesis(vec![
        founding("ping", RELAY, Vec::new()),
        founding("pong", RELAY, Vec::new()),
        founding("probe", PROBE, script(Vec::new())),
    ])
}

async fn found(context: Ctx, name: &str, dir: &Path, genesis: Genesis) -> Host<Ctx> {
    Host::found(context, name, dir, block_id(0), genesis)
        .await
        .unwrap()
        .0
}

/// Restarts `host` over its directory and asserts the restarted node's root
/// is the running node's: a commitment the running node still holds that a
/// reopened one would not open is a root the two disagree on.
async fn restart(context: Ctx, dir: &Path, host: Host<Ctx>) -> Host<Ctx> {
    let root = host.root().unwrap();
    drop(host);
    let reopened = Host::open(context, "net", dir, TIME).await.unwrap();
    assert_eq!(reopened.root().unwrap(), root);
    let let_go = *reopened.blobs().retention().let_go().borrow();
    assert_eq!(
        let_go,
        reopened.height().unwrap(),
        "an earlier process may have deleted what blocks up to here released"
    );
    reopened
}

fn script(steps: Vec<Step>) -> Vec<u8> {
    abi::encode(&steps)
}

fn op(op: HostOp) -> Step {
    Step::Op(op)
}

fn set(key: &[u8], value: &[u8]) -> Step {
    op(HostOp::Set {
        key: key.to_vec(),
        value: value.to_vec(),
    })
}

fn get(key: &[u8]) -> Step {
    op(HostOp::Get(key.to_vec()))
}

fn submit(target: &str, payload: Vec<u8>) -> Submission {
    Submission {
        signer: SIGNER.to_vec(),
        anchor: anchor(0),
        salt: None,
        target: target.to_owned(),
        payload,
        client: None,
    }
}

fn enroll(key: &[u8], address: &str) -> Submission {
    let enroll = fixture_valset::Op::Enroll {
        address: Some(address.to_owned()),
        halo: address.to_owned(),
        invite: None,
    };
    Submission {
        signer: key.to_vec(),
        ..submit("valset", abi::encode(&enroll))
    }
}

fn node_key(seed: u64) -> Vec<u8> {
    let key = ed25519::PrivateKey::from_seed(seed).public_key();
    key.as_ref().to_vec()
}

fn promote(key: &[u8]) -> Submission {
    let motion = fixture_valset::Motion::Promote { key: key.to_vec() };
    submit("valset", abi::encode(&fixture_valset::Op::Vote(motion)))
}

fn anchor(height: u64) -> Tip {
    Tip {
        height,
        id: block_id(height),
    }
}

fn anchored(height: u64, submission: Submission) -> Submission {
    Submission {
        anchor: anchor(height),
        ..submission
    }
}

fn block_id(height: u64) -> BlockId {
    let mut id = [0u8; 32];
    id[..8].copy_from_slice(&height.to_be_bytes());
    id
}

fn block(height: u64, submissions: Vec<Submission>) -> Block {
    Block {
        height,
        id: block_id(height),
        time: TIME + height,
        submissions,
    }
}

/// The host's blobs once its store has deleted every released one it may.
fn swept(host: &Host<Ctx>) -> &blob::Blobs {
    host.blobs().retention().swept();
    host.blobs()
}

/// A relay message: `target` runs `script` in the frame, replying or not.
fn message(target: &str, script: Script, reply: bool) -> Message {
    Message {
        target: target.to_owned(),
        payload: abi::encode(&script),
        reply,
        acting: None,
    }
}

/// A relay payload that emits `messages`.
fn send(messages: Vec<Message>) -> Vec<u8> {
    abi::encode(&Script::Send(messages))
}

fn note(bytes: &[u8]) -> Script {
    Script::Note(bytes.to_vec())
}

fn fail(loud: bool) -> Script {
    Script::Fail {
        sentence: "asked to fail".into(),
        loud,
    }
}

/// The refusal a relay's `fail` is.
fn refused() -> Refusal {
    Refusal::new(reason::INVALID_INPUT, "asked to fail")
}

/// `receipt` with `nested` runs.
fn nested(mut receipt: Receipt, nested: Vec<Receipt>) -> Receipt {
    receipt.nested = nested;
    receipt
}

fn stored(host: &Host<Ctx>, program: &str, key: &[u8]) -> Option<Vec<u8>> {
    host.view(Layer::Confirmed).get(program, key).unwrap()
}

fn item(source: &str, item: u64) -> ItemRef {
    ItemRef {
        source: source.to_owned(),
        item,
    }
}

fn output(receipt: &Receipt) -> &[u8] {
    match &receipt.outcome {
        Outcome::Applied { output } => output,
        Outcome::Rejected(refusal) => panic!("{} was rejected: {refusal}", receipt.program),
    }
}

fn rejected(receipt: &Receipt) -> &Refusal {
    match &receipt.outcome {
        Outcome::Applied { .. } => panic!("{} was applied", receipt.program),
        Outcome::Rejected(refusal) => refusal,
    }
}

fn held(submissions: Vec<Submission>) -> Vec<(Submission, Flush)> {
    submissions
        .into_iter()
        .map(|submission| (submission, Flush::Held))
        .collect()
}

fn receipts_of(predicted: Vec<Predicted>) -> Vec<Receipt> {
    predicted
        .into_iter()
        .map(|predicted| predicted.receipt)
        .collect()
}

fn replies(receipt: &Receipt) -> Vec<Reply> {
    abi::decode(output(receipt)).unwrap()
}

fn answers(bytes: &[u8]) -> Vec<Reply> {
    abi::decode(bytes).unwrap()
}

/// The account identity says `program` runs as.
async fn account_of(host: &Host<Ctx>, program: &str) -> Option<u64> {
    let asked = identity::Read::OfProgram(program.into());
    let reply = host
        .query(
            Layer::Confirmed,
            TIME,
            Origin::System,
            "identity",
            abi::encode(&asked),
        )
        .await
        .unwrap()
        .unwrap();
    let identity::Reply::Account(account) = abi::decode(&reply).unwrap();
    account
}

async fn ask_over(
    snapshot: &Snapshot<Ctx>,
    layer: Layer,
    program: &str,
    steps: Vec<Step>,
) -> Vec<Reply> {
    let answer = snapshot
        .source()
        .query(
            layer,
            TIME,
            Origin::External(SIGNER.to_vec()),
            program,
            script(steps),
        )
        .await
        .unwrap()
        .unwrap();
    answers(&answer)
}

async fn ask(host: &Host<Ctx>, layer: Layer, program: &str, steps: Vec<Step>) -> Vec<Reply> {
    let answer = host
        .query(
            layer,
            TIME,
            Origin::External(SIGNER.to_vec()),
            program,
            script(steps),
        )
        .await
        .unwrap()
        .unwrap();
    answers(&answer)
}

fn receipt(program: &str, outcome: Outcome, events: Vec<&[u8]>) -> Receipt {
    Receipt {
        program: program.to_owned(),
        outcome,
        events: events.into_iter().map(<[u8]>::to_vec).collect(),
        nested: Vec::new(),
    }
}

fn ok(output: &[u8]) -> Outcome {
    Outcome::Applied {
        output: output.to_vec(),
    }
}

fn change(program: &str, code: BlobId, params: Vec<u8>) -> Vec<u8> {
    abi::encode(&Change::Set(programs::Entry {
        program: program.to_owned(),
        code,
        params,
    }))
}

fn fill(role: &str, program: Option<&str>) -> Submission {
    let change = Change::Fill {
        role: role.to_owned(),
        program: program.map(str::to_owned),
    };
    submit("programs", abi::encode(&change))
}

#[test]
fn founding_admits_every_program_and_the_host_reopens() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut founded = standard();
        // a blob has no program behind it: it is stored, never admitted
        founded.blobs.push(FoundingBlob {
            name: "explorer".into(),
            bytes: b"view".to_vec(),
        });
        let founder = abi::kernel::identity::Founder {
            scheme: abi::Scheme::Ed25519,
            key: vec![1; 32],
        };
        founded.founder = Some(founder.clone());
        let programs = founded
            .programs
            .iter_mut()
            .find(|p| p.program == "programs");
        programs.unwrap().params = b"its own".to_vec();
        let (host, applied) = Host::found(
            context.child("found"),
            "net",
            dir.path(),
            block_id(0),
            founded,
        )
        .await
        .unwrap();
        assert_eq!(applied.height, 0);
        let admitted: Vec<&str> = applied
            .admissions
            .iter()
            .map(|r| r.program.as_str())
            .collect();
        let founded = [
            "programs", "valset", "identity", "blobs", "access", "ping", "pong", "probe",
        ];
        // the roles' admissions and accounts, then each other program's
        // account before its admission
        assert_eq!(admitted[..5], founded[..5]);
        assert_eq!(admitted[5..10], ["identity"; 5]);
        for (pair, program) in admitted[10..].chunks(2).zip(&founded[5..]) {
            assert_eq!(pair, ["identity", *program]);
        }
        for (at, program) in founded.into_iter().enumerate() {
            let number = fixture_identity::PROGRAMS_FROM + at as u64;
            assert_eq!(account_of(&host, program).await, Some(number));
        }
        for receipt in &applied.admissions {
            assert!(
                matches!(receipt.outcome, Outcome::Applied { .. }),
                "{receipt:?}"
            );
        }
        let programs = host.programs().unwrap();
        let ids: Vec<&str> = programs.keys().map(String::as_str).collect();
        assert_eq!(
            ids,
            [
                "access", "awaits", "blobs", "halo", "identity", "ping", "pong", "probe",
                "programs", "valset"
            ]
        );
        assert_eq!(programs["ping"], programs["pong"]);
        assert_ne!(programs["ping"], programs["probe"]);
        assert_eq!(
            host.epoch_members(0).unwrap(),
            Some(vec![member(b"v1", "v1:1")])
        );
        assert_eq!(host.epoch_members(1).unwrap(), None);
        assert_eq!(host.epoch_length().unwrap(), EPOCH_LENGTH);
        assert_eq!(
            host.tip().unwrap(),
            Tip {
                height: 0,
                id: block_id(0)
            }
        );
        assert_eq!(host.height().unwrap(), 0);
        assert_eq!(host.root().unwrap(), applied.root);
        assert!(host.missing_blobs().unwrap().is_empty());
        let handed = stored(&host, "programs", fixture_programs::FOUNDING).unwrap();
        let (blobs, by, params): (Vec<programs::Stored>, Option<_>, Vec<u8>) =
            abi::decode(&handed).unwrap();
        assert_eq!(blobs[0].name, "explorer");
        assert!(stored(&host, BLOBS, &abi::encode(&blobs[0].blob)).is_some());
        assert_eq!(by, Some(founder));
        assert_eq!(params, b"its own");
        assert_eq!(
            host.view(Layer::Confirmed).get(NETWORK, b"bounds").unwrap(),
            Some(abi::encode(&Some(Limits::default())))
        );
        let host_tip = host.tip().unwrap();
        drop(host);

        let reopened = Host::open(context.child("reopen"), "net", dir.path(), TIME)
            .await
            .unwrap();
        assert_eq!(reopened.root().unwrap(), applied.root);
        assert_eq!(reopened.programs().unwrap(), programs);
        assert_eq!(
            reopened.epoch_members(0).unwrap(),
            Some(vec![member(b"v1", "v1:1")])
        );
        assert_eq!(reopened.tip().unwrap(), host_tip);
        let env = ask(&reopened, Layer::Confirmed, "probe", vec![Step::Env]).await;
        assert_eq!(
            env,
            vec![Reply::Env(Env {
                network: b"net".to_vec(),
                height: 0,
                time: TIME,
                me: "probe".into(),
                origin: Origin::External(SIGNER.to_vec()),
                sender: None,
                roles: roles(),
                cause: Cause::Direct,
            })]
        );
    });
}

#[test]
fn founding_opens_every_programs_commitment_together_as_a_restart_does() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founding = context.child("found");
        let founded = Host::found(founding, "net", dir.path(), block_id(0), standard()).await;
        drop(founded.unwrap());
        let restarting = context.child("reopen");
        drop(
            Host::open(restarting, "net", dir.path(), TIME)
                .await
                .unwrap(),
        );
        let encoded = context.encode();
        let opened = |host: &str| -> u64 {
            let task = format!("name=\"{host}_opening\"");
            encoded
                .lines()
                .filter(|line| line.contains("tasks_spawned_total{") && line.contains(&task))
                .filter_map(|line| line.rsplit(' ').next()?.parse::<u64>().ok())
                .sum()
        };
        assert_ne!(opened("reopen"), 0, "{encoded}");
        assert_eq!(opened("found"), opened("reopen"), "{encoded}");
    });
}

#[test]
fn founding_compiles_every_program_before_it_runs_one() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let images = dir.path().join("images");
        std::fs::create_dir(&images).unwrap();
        let genesis = refusing();
        let codes: BTreeSet<Vec<u8>> = genesis
            .programs
            .iter()
            .map(|founding| founding.code.clone())
            .collect();
        let refused = Host::found(context, "net", dir.path(), block_id(0), genesis).await;
        assert!(matches!(refused, Err(Error::Genesis { .. })));
        let kept: Vec<usize> = std::fs::read_dir(&images)
            .unwrap()
            .map(|engine| {
                let files = std::fs::read_dir(engine.unwrap().path()).unwrap();
                let modules = files.filter(|file| {
                    let path = file.as_ref().unwrap().path();
                    let beside_an_image = path
                        .extension()
                        .is_some_and(|kind| kind == "sum" || kind == "rewritten");
                    !beside_an_image
                });
                modules.count()
            })
            .collect();
        assert!(!kept.is_empty());
        assert!(kept.iter().all(|kept| *kept == codes.len()), "{kept:?}");
    });
}

#[test]
fn a_tests_node_compiles_no_fixture_that_an_earlier_ones_compiled() {
    deterministic::Runner::default().start(|context| async move {
        let first = fixture_wasm::home();
        drop(found(context.child("first"), "first", first.path(), standard()).await);
        drop(first);
        let later = fixture_wasm::home();
        drop(found(context.child("later"), "later", later.path(), standard()).await);
        let engines = std::fs::read_dir(later.path().join(host::IMAGES_DIR)).unwrap();
        let made: Vec<_> = engines
            .flat_map(|engine| std::fs::read_dir(engine.unwrap().path()).unwrap())
            .map(Result::unwrap)
            .filter(|kept| {
                kept.path()
                    .extension()
                    .is_none_or(|kind| kind != "rewritten")
            })
            .collect();
        assert!(!made.is_empty());
        let again: Vec<_> = made
            .iter()
            .filter(|kept| !kept.file_type().unwrap().is_symlink())
            .collect();
        assert!(again.is_empty(), "compiled once more: {again:?}");
    });
}

#[test]
fn founding_refuses_a_role_two_programs_fill() {
    deterministic::Runner::default().start(|context| async move {
        for twice in [role::IDENTITY, role::ACCESS, role::EGRESS] {
            let dir = fixture_wasm::home();
            let mut doubled = standard();
            doubled
                .programs
                .push(filling(twice, founding("twin", PROBE, script(Vec::new()))));
            doubled
                .programs
                .push(filling(role::EGRESS, founding("other", RELAY, Vec::new())));
            let Err(Error::Roles(refusal)) = Host::found(
                context.child(twice),
                twice,
                dir.path(),
                block_id(0),
                doubled,
            )
            .await
            else {
                panic!("a genesis with {twice} filled twice was founded");
            };
            assert_eq!(refusal.reason, reason::INVALID_INPUT);
            assert!(refusal.sentence.contains(twice), "{refusal:?}");
            assert!(!dir.path().join("state").exists(), "{twice} wrote state");
            assert!(!dir.path().join("blobs").exists(), "{twice} wrote blobs");
        }
    });
}

#[test]
fn founding_refuses_a_roster_that_leaves_a_kernel_role_unfilled() {
    deterministic::Runner::default().start(|context| async move {
        for lacking in role::REQUIRED {
            let dir = fixture_wasm::home();
            let mut short = standard();
            for founding in &mut short.programs {
                founding.roles.retain(|role| role != lacking);
            }
            let Err(Error::Roles(refusal)) = Host::found(
                context.child(lacking),
                lacking,
                dir.path(),
                block_id(0),
                short,
            )
            .await
            else {
                panic!("a genesis with no {lacking} role was founded");
            };
            assert_eq!(refusal.reason, reason::INVALID_INPUT);
            assert!(refusal.sentence.contains(lacking), "{refusal:?}");
            assert!(!dir.path().join("state").exists(), "{lacking} wrote state");
        }
    });
}

#[test]
fn founding_keeps_a_role_row_the_kernel_never_calls() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut extra = standard();
        for founding in &mut extra.programs {
            if founding.program == "probe" {
                founding.roles.push("later".into());
            }
        }
        let (host, _) = Host::found(context, "later", dir.path(), block_id(0), extra)
            .await
            .unwrap();
        let expected: Roles = roles()
            .iter()
            .map(|(role, program)| (role, program.clone()))
            .chain([("later", "probe".to_owned())])
            .collect();
        assert_eq!(host.roles(), &expected);
        assert_eq!(host.role("later").unwrap(), "probe");
    });
}

/// The halo role's lanes, as the kernel reads them.
async fn lanes_of(host: &Host<Ctx>) -> Vec<Lane> {
    let reply = host
        .query(
            Layer::Confirmed,
            TIME,
            Origin::System,
            "halo",
            abi::encode(&halo::Query::Lanes),
        )
        .await
        .unwrap()
        .unwrap();
    match abi::decode(&reply).unwrap() {
        halo::Reply::Lanes(lanes) => lanes,
        other => panic!("{other:?}"),
    }
}

fn lane(name: &str, id: LaneId, cap: Class, since: u64) -> Lane {
    Lane {
        name: name.into(),
        id,
        cap,
        enabled: true,
        pinned: false,
        since,
    }
}

fn pinned(lane: Lane) -> Lane {
    Lane {
        pinned: true,
        ..lane
    }
}

#[test]
fn the_halo_role_opens_a_lane_on_the_validators_vote_alone() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let founded = vec![
            pinned(lane("first", 0, Class::Critical, 0)),
            lane("second", 1, Class::Client, 0),
        ];
        assert_eq!(lanes_of(&host).await, founded);

        let open = abi::encode(&halo::Op::Open {
            name: "third".into(),
            cap: Class::Member,
        });
        let motion = fixture_valset::Motion::Role {
            role: role::HALO.into(),
            op: open.clone(),
        };
        let voted = submit("valset", abi::encode(&fixture_valset::Op::Vote(motion)));
        let applied = host
            .apply(block(1, vec![submit("halo", open), voted]))
            .await
            .unwrap();
        assert_eq!(
            rejected(&applied.submissions[0]).reason,
            reason::UNAUTHORIZED,
            "a signed frame changes no lane"
        );
        output(&applied.submissions[1]);
        let opened = lane("third", 2, Class::Member, 1);
        assert_eq!(lanes_of(&host).await, [founded, vec![opened]].concat());
    });
}

/// The validators' vote on `motion`, through the fixture valset: its receipt.
async fn vote(host: &mut Host<Ctx>, height: u64, motion: fixture_valset::Motion) -> Receipt {
    let voted = submit("valset", abi::encode(&fixture_valset::Op::Vote(motion)));
    let mut applied = host.apply(block(height, vec![voted])).await.unwrap();
    applied.submissions.remove(0)
}

#[test]
fn a_role_motion_runs_its_op_on_the_program_bound_to_the_role() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), "net", dir.path(), standard()).await;
        let relay = host.programs().unwrap()["ping"];
        let motion = fixture_valset::Motion::Role {
            role: role::PROGRAMS.into(),
            op: change("echo", relay, Vec::new()),
        };
        output(&vote(&mut host, 1, motion).await);
        host.apply(block(2, Vec::new())).await.unwrap();
        assert_eq!(host.programs().unwrap()["echo"], relay);

        let motion = fixture_valset::Motion::Role {
            role: "ledger".into(),
            op: Vec::new(),
        };
        let refused = vote(&mut host, 3, motion).await;
        assert_eq!(rejected(&refused).reason, reason::UNSUPPORTED);
        assert!(rejected(&refused).sentence.contains("ledger"));
    });
}

#[test]
fn the_roster_moves_a_role_at_its_height_and_refuses_a_table_it_cannot_run() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), "net", dir.path(), standard()).await;
        let relay = host.programs().unwrap()["ping"];
        let bound = |host: &Host<Ctx>, role: &str| host.roles().get(role).cloned();
        let set = |program: &str| submit("programs", change(program, relay, Vec::new()));

        host.apply(block(
            1,
            vec![set("echo"), fill(role::EGRESS, Some("echo"))],
        ))
        .await
        .unwrap();
        assert_eq!(
            bound(&host, role::EGRESS),
            None,
            "a role moves at its height"
        );
        host.apply(block(2, Vec::new())).await.unwrap();
        assert_eq!(bound(&host, role::EGRESS).as_deref(), Some("echo"));

        host.apply(block(
            3,
            vec![
                fill(role::EGRESS, Some("pong")),
                fill(role::SCHEDULER, Some("pong")),
            ],
        ))
        .await
        .unwrap();
        host.apply(block(4, Vec::new())).await.unwrap();
        assert_eq!(bound(&host, role::EGRESS).as_deref(), Some("pong"));
        assert_eq!(bound(&host, role::SCHEDULER).as_deref(), Some("pong"));
        let moved = host.roles().clone();

        host.apply(block(5, vec![set("fresh"), fill(role::HALO, None)]))
            .await
            .unwrap();
        host.apply(block(6, Vec::new())).await.unwrap();
        assert_eq!(host.roles(), &moved, "a table without halo moves nothing");
        assert!(
            !host.programs().unwrap().contains_key("fresh"),
            "a refused roster lands no entry"
        );
        host.apply(block(7, vec![fill(role::HALO, Some("halo"))]))
            .await
            .unwrap();
        host.apply(block(8, Vec::new())).await.unwrap();
        assert!(host.programs().unwrap().contains_key("fresh"));

        host.apply(block(9, vec![fill("ledger", Some("nobody"))]))
            .await
            .unwrap();
        host.apply(block(10, vec![set("later")])).await.unwrap();
        host.apply(block(11, Vec::new())).await.unwrap();
        assert_eq!(
            host.roles(),
            &moved,
            "a role naming no roster program moves nothing"
        );
        assert!(!host.programs().unwrap().contains_key("later"));
        host.apply(block(12, vec![fill("ledger", None)]))
            .await
            .unwrap();
        host.apply(block(13, Vec::new())).await.unwrap();
        assert!(host.programs().unwrap().contains_key("later"));
        assert_eq!(host.roles(), &moved);

        drop(host);
        let reopened = Host::open(context.child("reopen"), "net", dir.path(), TIME)
            .await
            .unwrap();
        assert_eq!(reopened.roles(), &moved);
    });
}

#[test]
fn dropping_a_program_drops_every_role_it_filled_in_the_same_block() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), "net", dir.path(), standard()).await;
        let relay = host.programs().unwrap()["ping"];
        host.apply(block(
            1,
            vec![
                submit("programs", change("echo", relay, Vec::new())),
                fill(role::SCHEDULER, Some("echo")),
                fill(role::EGRESS, Some("echo")),
                fill("ledger", Some("pong")),
            ],
        ))
        .await
        .unwrap();
        host.apply(block(2, Vec::new())).await.unwrap();
        assert_eq!(
            host.roles().get(role::SCHEDULER).map(String::as_str),
            Some("echo")
        );

        host.apply(block(
            3,
            vec![submit(
                "programs",
                abi::encode(&Change::Remove("echo".into())),
            )],
        ))
        .await
        .unwrap();
        let applied = host.apply(block(4, Vec::new())).await.unwrap();
        assert!(!host.programs().unwrap().contains_key("echo"));
        let table_written = applied
            .writes
            .programs
            .get(NETWORK)
            .is_some_and(|written| written.contains_key(b"roles".as_slice()));
        assert!(
            table_written,
            "the block that drops echo rewrites the roles table"
        );
        assert_eq!(host.roles().get(role::SCHEDULER), None);
        assert_eq!(host.roles().get(role::EGRESS), None);
        assert_eq!(host.roles().get("ledger").map(String::as_str), Some("pong"));
        let names: Vec<&str> = host.roles().iter().map(|(role, _)| role).collect();
        assert_eq!(
            names,
            [
                "access",
                "awaits",
                "blobs",
                "halo",
                "identity",
                "ledger",
                "programs",
                "validators"
            ]
        );
    });
}

async fn halo_vote(host: &mut Host<Ctx>, height: u64, op: &halo::Op) -> Receipt {
    let motion = fixture_valset::Motion::Role {
        role: role::HALO.into(),
        op: abi::encode(op),
    };
    let receipt = vote(host, height, motion).await;
    output(&receipt);
    receipt.nested.into_iter().next().unwrap()
}

#[test]
fn a_pinned_lane_is_never_paused_or_closed_and_an_unpinned_one_is() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let first = pinned(lane("first", 0, Class::Critical, 0));
        let second = lane("second", 1, Class::Client, 0);
        let set = |name: &str, cap, enabled| halo::Op::Set {
            name: name.into(),
            cap,
            enabled,
        };
        let close = |name: &str| halo::Op::Close { name: name.into() };

        let paused = halo_vote(&mut host, 1, &set("first", Class::Critical, false)).await;
        assert_eq!(rejected(&paused).reason, reason::INVALID_INPUT);
        let closed = halo_vote(&mut host, 2, &close("first")).await;
        assert_eq!(rejected(&closed).reason, reason::INVALID_INPUT);
        assert_eq!(lanes_of(&host).await, [first.clone(), second.clone()]);

        let capped = halo_vote(&mut host, 3, &set("first", Class::Member, true)).await;
        output(&capped);
        let first = Lane {
            cap: Class::Member,
            ..first
        };
        assert_eq!(lanes_of(&host).await, [first.clone(), second.clone()]);

        output(&halo_vote(&mut host, 4, &set("second", Class::Client, false)).await);
        let second = Lane {
            enabled: false,
            ..second
        };
        assert_eq!(lanes_of(&host).await, [first.clone(), second]);
        output(&halo_vote(&mut host, 5, &close("second")).await);
        assert_eq!(lanes_of(&host).await, [first]);
    });
}

/// Whether the runtime's storage holds any partition of `program`'s
/// commitment in the store `name`: the partitions its merkle journal,
/// merkle metadata and variable op log lay out.
async fn committed(context: &Ctx, name: &str, program: &str) -> bool {
    let commitment = commitment_name(name, program);
    for partition in [
        "merkle-journal-blobs",
        "merkle-journal-metadata",
        "merkle-meta",
        "log_data",
        "log_offsets-blobs",
        "log_offsets-metadata",
    ] {
        let scanned = context
            .scan(&format!("commitment-{commitment}-{partition}"))
            .await;
        if scanned.is_ok() {
            return true;
        }
    }
    false
}

/// The bound programs, then a probe whose init refuses.
fn refusing() -> Genesis {
    genesis(vec![founding(
        "probe",
        PROBE,
        script(vec![Step::Fail("no".into())]),
    )])
}

/// Founds [`standard`] as `name` in `dir`, then deletes its `state/` and
/// `blobs/`: its commitments stay in the runtime's storage holding height
/// 0, as a failed join, a moved `state/` or an interrupted cleanup leaves
/// them.
async fn plant(context: &Ctx, name: &str, dir: &Path) {
    drop(found(context.child("planted"), name, dir, standard()).await);
    std::fs::remove_dir_all(dir.join("state")).unwrap();
    std::fs::remove_dir_all(dir.join("blobs")).unwrap();
    assert!(committed(context, name, "valset").await);
}

#[test]
fn a_refused_founding_removes_the_dirs_it_made() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let refused = Host::found(
            context.child("refused"),
            "net",
            dir.path(),
            block_id(0),
            refusing(),
        )
        .await
        .err();
        assert!(
            matches!(refused, Some(Error::Genesis { .. })),
            "{refused:?}"
        );
        assert!(!dir.path().join("state").exists());
        assert!(!dir.path().join("blobs").exists());
        // valset's init ran and opened its commitment before probe's
        // refused, and the store opened the reserved ones: they stay in the
        // runtime's storage, and the corrected founding opens each empty
        assert!(committed(&context, "net", "valset").await);
        assert!(committed(&context, "net", NETWORK).await);

        let clean = fixture_wasm::home();
        let clean = found(context.child("clean"), "clean", clean.path(), standard())
            .await
            .root()
            .unwrap();
        let host = found(context.child("corrected"), "net", dir.path(), standard()).await;
        assert_eq!(host.height().unwrap(), 0);
        assert_eq!(host.root().unwrap(), clean);
        restart(context.child("restart"), dir.path(), host).await;

        // blobs that were there stay; the state the founding made goes
        let dir = fixture_wasm::home();
        std::fs::create_dir(dir.path().join("blobs")).unwrap();
        std::fs::write(dir.path().join("blobs").join("kept"), b"kept").unwrap();
        let refused = Host::found(
            context.child("blobs_kept"),
            "blobs_kept",
            dir.path(),
            block_id(0),
            refusing(),
        )
        .await
        .err();
        assert!(
            matches!(refused, Some(Error::Genesis { .. })),
            "{refused:?}"
        );
        assert!(!dir.path().join("state").exists());
        assert_eq!(
            std::fs::read(dir.path().join("blobs").join("kept")).unwrap(),
            b"kept"
        );

        // a state that was there is left as the refused founding leaves it
        let dir = fixture_wasm::home();
        std::fs::create_dir(dir.path().join("state")).unwrap();
        let refused = Host::found(
            context.child("state_kept"),
            "state_kept",
            dir.path(),
            block_id(0),
            refusing(),
        )
        .await
        .err();
        assert!(
            matches!(refused, Some(Error::Genesis { .. })),
            "{refused:?}"
        );
        assert!(dir.path().join("state").exists());
        assert!(!dir.path().join("blobs").exists());
    });
}

/// Opening a directory whose store records no height is refused before any
/// commitment under the name opens: a `state/` restored from a backup finds
/// them as it left them.
#[test]
fn an_unfounded_store_is_refused_before_its_commitments_open() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("founded"), "net", dir.path(), standard()).await;
        // a block past genesis, so the last block's writes cannot rebuild
        // the reserved commitments on their own
        host.apply(block(1, Vec::new())).await.unwrap();
        let root = host.root().unwrap();
        drop(host);
        let backup = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::rename(&state, backup.path().join("state")).unwrap();

        let refused = Host::open(context.child("unfounded"), "net", dir.path(), TIME)
            .await
            .err();
        assert!(matches!(refused, Some(Error::Unfounded)), "{refused:?}");

        let _ = std::fs::remove_dir_all(&state);
        std::fs::rename(backup.path().join("state"), &state).unwrap();
        let restored = Host::open(context.child("restored"), "net", dir.path(), TIME)
            .await
            .unwrap();
        assert_eq!(restored.root().unwrap(), root);
    });
}

#[test]
fn a_corrected_founding_over_a_refused_one_founds_the_clean_root() {
    deterministic::Runner::default().start(|context| async move {
        let clean = fixture_wasm::home();
        let clean = found(context.child("clean"), "clean", clean.path(), standard())
            .await
            .root()
            .unwrap();
        let dir = fixture_wasm::home();
        plant(&context, "net", dir.path()).await;
        let refused = Host::found(
            context.child("refused"),
            "net",
            dir.path(),
            block_id(0),
            refusing(),
        )
        .await
        .err();
        assert!(
            matches!(refused, Some(Error::Genesis { .. })),
            "{refused:?}"
        );
        let host = found(context.child("corrected"), "net", dir.path(), standard()).await;
        assert_eq!(host.root().unwrap(), clean);
    });
}

#[test]
fn a_fresh_founding_destroys_the_commitments_left_under_its_name() {
    deterministic::Runner::default().start(|context| async move {
        let clean = fixture_wasm::home();
        let clean = found(context.child("clean"), "clean", clean.path(), standard())
            .await
            .root()
            .unwrap();
        let dir = fixture_wasm::home();
        plant(&context, "net", dir.path()).await;
        let host = found(context.child("over"), "net", dir.path(), standard()).await;
        assert_eq!(host.root().unwrap(), clean);
    });
}

#[test]
fn founding_refuses_a_program_that_does_not_admit() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let Err(Error::Genesis { program, refusal }) = Host::found(
            context.child("refusing"),
            "a",
            dir.path(),
            block_id(0),
            refusing(),
        )
        .await
        else {
            panic!("a refusing founder was admitted");
        };
        assert_eq!(program, "probe");
        assert_eq!(refusal, Refusal::new("probe", "no"));

        let dir = fixture_wasm::home();
        let twice = genesis(vec![
            founding("ping", RELAY, Vec::new()),
            founding("ping", RELAY, Vec::new()),
        ]);
        let Err(Error::Genesis { program, refusal }) =
            Host::found(context.child("twice"), "b", dir.path(), block_id(0), twice).await
        else {
            panic!("a duplicate founder was admitted");
        };
        assert_eq!(program, "ping");
        assert_eq!(refusal.reason, reason::INVALID_INPUT);
        assert!(!dir.path().join("state").exists());
        assert!(!dir.path().join("blobs").exists());

        let dir = fixture_wasm::home();
        let reserved = genesis(vec![founding("$ping", RELAY, Vec::new())]);
        let Err(Error::Genesis { program, .. }) = Host::found(
            context.child("reserved"),
            "c",
            dir.path(),
            block_id(0),
            reserved,
        )
        .await
        else {
            panic!("a reserved founder was admitted");
        };
        assert_eq!(program, "$ping");
        assert!(!dir.path().join("state").exists());
        assert!(!dir.path().join("blobs").exists());

        let dir = fixture_wasm::home();
        assert!(matches!(
            Host::open(context.child("empty"), "d", dir.path(), TIME).await,
            Err(Error::Unfounded)
        ));
    });
}

#[test]
fn blocks_apply_in_sequence_only() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        assert!(matches!(
            host.apply(block(2, Vec::new())).await,
            Err(Error::Height {
                expected: 1,
                got: 2
            })
        ));
        assert!(matches!(
            host.apply(block(0, Vec::new())).await,
            Err(Error::Height {
                expected: 1,
                got: 0
            })
        ));
        assert_eq!(host.apply(block(1, Vec::new())).await.unwrap().height, 1);
        assert_eq!(host.height().unwrap(), 1);
    });
}

#[test]
fn a_message_runs_in_the_frame_that_emits_it_and_replies_there() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let first = item("ping", 0);

        let applied = host
            .apply(block(
                1,
                vec![submit(
                    "ping",
                    send(vec![message("pong", note(b"hello"), true)]),
                )],
            ))
            .await
            .unwrap();
        assert_eq!(
            applied.submissions,
            vec![nested(
                receipt("ping", ok(&abi::encode(&vec![first.clone()])), vec![]),
                vec![
                    receipt("pong", ok(b"olleh"), vec![b"hello"]),
                    receipt("ping", ok(b""), vec![]),
                ]
            )]
        );
        assert_eq!(
            stored(&host, "ping", &fixture_relay::sent(&first)),
            Some(abi::encode(&note(b"hello")))
        );
        assert_eq!(
            stored(&host, "pong", &fixture_relay::got(&first)),
            Some(b"hello".to_vec())
        );
        assert_eq!(
            stored(&host, "ping", &fixture_relay::done(&first)),
            Some(abi::encode(&ok(b"olleh")))
        );

        // without a reply wanted, the target's run is all that nests
        let again = item("ping", 1);
        let applied = host
            .apply(block(
                2,
                vec![submit(
                    "ping",
                    send(vec![message("pong", note(b"again"), false)]),
                )],
            ))
            .await
            .unwrap();
        assert_eq!(
            applied.submissions,
            vec![nested(
                receipt("ping", ok(&abi::encode(&vec![again.clone()])), vec![]),
                vec![receipt("pong", ok(b"niaga"), vec![b"again"])]
            )]
        );
    });
}

#[test]
fn messages_run_in_emit_order_depth_first() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        // ping: [pong: [ping: a], pong: b]
        let inner = Script::Send(vec![message("ping", note(b"a"), false)]);
        let applied = host
            .apply(block(
                1,
                vec![submit(
                    "ping",
                    send(vec![
                        message("pong", inner, false),
                        message("pong", note(b"b"), false),
                    ]),
                )],
            ))
            .await
            .unwrap();
        let items = |items: &[ItemRef]| ok(&abi::encode(&items.to_vec()));
        assert_eq!(
            applied.submissions,
            vec![nested(
                receipt("ping", items(&[item("ping", 0), item("ping", 1)]), vec![]),
                vec![
                    nested(
                        receipt("pong", items(&[item("pong", 2)]), vec![]),
                        vec![receipt("ping", ok(b"a"), vec![b"a"])]
                    ),
                    receipt("pong", ok(b"b"), vec![b"b"]),
                ]
            )]
        );
    });
}

#[test]
fn a_message_sees_who_emitted_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let probe_script = script(vec![Step::Env]);
        let applied = host
            .apply(block(
                1,
                vec![submit(
                    "ping",
                    send(vec![Message {
                        target: "probe".into(),
                        payload: probe_script,
                        reply: true,
                        acting: None,
                    }]),
                )],
            ))
            .await
            .unwrap();
        let env = Env {
            network: b"net".to_vec(),
            height: 1,
            time: TIME + 1,
            me: "probe".into(),
            origin: Origin::Program("ping".into()),
            // ping's own account, which identity gave it at genesis
            sender: Some(Principal::Account(PING)),
            roles: roles(),
            cause: Cause::Message(item("ping", 0)),
        };
        let [probed, replied] = applied.submissions[0].nested.as_slice() else {
            panic!("{:?}", applied.submissions[0].nested);
        };
        assert_eq!(replies(probed), vec![Reply::Env(env.clone())]);
        assert_eq!(replied, &receipt("ping", ok(b""), vec![]));
        assert_eq!(
            stored(&host, "ping", &fixture_relay::done(&item("ping", 0))),
            Some(abi::encode(&ok(&abi::encode(&vec![Reply::Env(env)]))))
        );
    });
}

#[test]
fn a_message_acts_as_an_account_only_when_identity_says_its_program_runs_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        const AGENT: u64 = 77;
        let mut genesis = standard();
        let held = vec![(SIGNER.to_vec(), ACCOUNT), (b"#runs/ping".to_vec(), AGENT)];
        genesis.programs[2].params = abi::encode(&held);
        let mut host = found(context, "net", dir.path(), genesis).await;
        let as_agent = |account| Message {
            target: "probe".into(),
            payload: script(vec![Step::Env]),
            reply: true,
            acting: Some(account),
        };
        let applied = host
            .apply(block(
                1,
                vec![
                    submit("ping", send(vec![as_agent(AGENT)])),
                    submit("ping", send(vec![as_agent(AGENT + 1)])),
                ],
            ))
            .await
            .unwrap();
        let env = Env {
            network: b"net".to_vec(),
            height: 1,
            time: TIME + 1,
            me: "probe".into(),
            origin: Origin::Program("ping".into()),
            sender: Some(Principal::Account(AGENT)),
            roles: roles(),
            cause: Cause::Message(item("ping", 0)),
        };
        let [probed, replied] = applied.submissions[0].nested.as_slice() else {
            panic!("{:?}", applied.submissions[0].nested);
        };
        assert_eq!(replies(probed), vec![Reply::Env(env)]);
        assert_eq!(replied, &receipt("ping", ok(b""), vec![]));
        let not_run = Refusal::new(reason::UNAUTHORIZED, "ping");
        let [refused, absorbed] = applied.submissions[1].nested.as_slice() else {
            panic!("{:?}", applied.submissions[1].nested);
        };
        assert_eq!(
            refused,
            &receipt("probe", Outcome::Rejected(not_run), vec![])
        );
        assert_eq!(absorbed, &receipt("ping", ok(b""), vec![]));
    });
}

#[test]
fn no_program_sends_as_the_account_that_signed_its_frame() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founded = genesis(vec![
            filling(role::APPROVALS, founding("ping", RELAY, Vec::new())),
            founding("pong", RELAY, Vec::new()),
            founding("probe", PROBE, script(Vec::new())),
        ]);
        let mut host = found(context, "net", dir.path(), founded).await;
        let as_account = |account| Message {
            target: "probe".into(),
            payload: script(vec![Step::Env]),
            reply: true,
            acting: Some(account),
        };
        let through_pong = Message {
            target: "ping".into(),
            payload: send(vec![as_account(ACCOUNT)]),
            reply: false,
            acting: None,
        };
        let applied = host
            .apply(block(
                1,
                vec![
                    submit("ping", send(vec![as_account(ACCOUNT)])),
                    submit("ping", send(vec![as_account(ACCOUNT + 1)])),
                    submit("pong", send(vec![as_account(ACCOUNT)])),
                    submit("pong", send(vec![through_pong])),
                ],
            ))
            .await
            .unwrap();
        let unauthorized = |by: &str| Outcome::Rejected(Refusal::new(reason::UNAUTHORIZED, by));
        let [refused, absorbed] = applied.submissions[0].nested.as_slice() else {
            panic!("{:?}", applied.submissions[0].nested);
        };
        assert_eq!(refused, &receipt("probe", unauthorized("ping"), vec![]));
        assert_eq!(absorbed, &receipt("ping", ok(b""), vec![]));
        let [refused, absorbed] = applied.submissions[1].nested.as_slice() else {
            panic!("{:?}", applied.submissions[1].nested);
        };
        assert_eq!(refused, &receipt("probe", unauthorized("ping"), vec![]));
        assert_eq!(absorbed, &receipt("ping", ok(b""), vec![]));
        let [refused, absorbed] = applied.submissions[2].nested.as_slice() else {
            panic!("{:?}", applied.submissions[2].nested);
        };
        assert_eq!(refused, &receipt("probe", unauthorized("pong"), vec![]));
        assert_eq!(absorbed, &receipt("pong", ok(b""), vec![]));
        let [through_ping] = applied.submissions[3].nested.as_slice() else {
            panic!("{:?}", applied.submissions[3].nested);
        };
        let [refused, absorbed] = through_ping.nested.as_slice() else {
            panic!("{:?}", through_ping.nested);
        };
        assert_eq!(refused, &receipt("probe", unauthorized("ping"), vec![]));
        assert_eq!(absorbed, &receipt("ping", ok(b""), vec![]));
    });
}

#[test]
fn a_message_emitted_from_init_carries_the_program_account() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut founding_file = standard();
        let emit = op(HostOp::Emit(Message {
            target: "probe".into(),
            payload: script(vec![Step::Env]),
            reply: false,
            acting: None,
        }));
        founding_file
            .programs
            .push(founding("emitter", PROBE, script(vec![emit])));
        let (host, applied) = Host::found(context, "net", dir.path(), block_id(0), founding_file)
            .await
            .unwrap();
        let account = account_of(&host, "emitter").await.unwrap();
        let init = applied
            .admissions
            .iter()
            .find(|receipt| receipt.program == "emitter" && !receipt.nested.is_empty())
            .unwrap();
        let [probed] = init.nested.as_slice() else {
            panic!("{:?}", init.nested);
        };
        let env = Env {
            network: b"net".to_vec(),
            height: 0,
            time: TIME,
            me: "probe".into(),
            origin: Origin::Program("emitter".into()),
            // registered before its init ran
            sender: Some(Principal::Account(account)),
            roles: roles(),
            cause: Cause::Message(item("emitter", 0)),
        };
        assert_eq!(replies(probed), vec![Reply::Env(env)]);
    });
}

#[test]
fn a_rejected_message_without_a_reply_undoes_the_frame() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let applied = host
            .apply(block(
                1,
                vec![
                    submit(
                        "ping",
                        send(vec![
                            message("pong", note(b"first"), false),
                            message("pong", fail(false), false),
                            message("pong", note(b"never"), false),
                        ]),
                    ),
                    submit("ping", send(vec![message("nobody", note(b"x"), false)])),
                ],
            ))
            .await
            .unwrap();
        assert_eq!(
            applied.submissions,
            vec![
                nested(
                    receipt("ping", Outcome::Rejected(refused()), vec![]),
                    vec![
                        receipt("pong", ok(b"tsrif"), vec![b"first"]),
                        receipt("pong", Outcome::Rejected(refused()), vec![]),
                    ]
                ),
                nested(
                    receipt(
                        "ping",
                        Outcome::Rejected(Refusal::new(reason::UNKNOWN_PROGRAM, "nobody")),
                        vec![]
                    ),
                    vec![receipt(
                        "nobody",
                        Outcome::Rejected(Refusal::new(reason::UNKNOWN_PROGRAM, "nobody")),
                        vec![]
                    )]
                ),
            ]
        );
        // the sender's and the applied target's writes are undone with it
        assert_eq!(
            stored(&host, "ping", &fixture_relay::sent(&item("ping", 0))),
            None
        );
        assert_eq!(
            stored(&host, "pong", &fixture_relay::got(&item("ping", 0))),
            None
        );
        assert_eq!(
            stored(&host, "pong", &fixture_relay::got(&item("ping", 2))),
            None
        );
    });
}

#[test]
fn a_rejected_reply_undoes_the_target_and_the_sender_absorbs_or_propagates() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        // pong writes, then fails without a reply: its frame is undone and
        // ping, which wanted the reply, absorbs the rejection and goes on
        let pong = Script::Send(vec![
            message("ping", note(b"inner"), false),
            message("ping", fail(false), false),
        ]);
        let applied = host
            .apply(block(
                1,
                vec![submit(
                    "ping",
                    send(vec![
                        message("pong", pong, true),
                        message("pong", note(b"after"), false),
                    ]),
                )],
            ))
            .await
            .unwrap();
        let receipt_ = &applied.submissions[0];
        assert_eq!(
            receipt_.outcome,
            ok(&abi::encode(&vec![item("ping", 0), item("ping", 1)]))
        );
        let programs: Vec<(&str, bool)> = receipt_
            .nested
            .iter()
            .map(|r| {
                (
                    r.program.as_str(),
                    matches!(r.outcome, Outcome::Applied { .. }),
                )
            })
            .collect();
        assert_eq!(programs, [("pong", false), ("ping", true), ("pong", true)]);
        assert_eq!(receipt_.nested[0].outcome, Outcome::Rejected(refused()));
        assert_eq!(
            stored(&host, "pong", &fixture_relay::sent(&item("pong", 2))),
            None
        );
        assert_eq!(
            stored(&host, "ping", &fixture_relay::got(&item("pong", 2))),
            None
        );
        assert_eq!(
            stored(&host, "ping", &fixture_relay::done(&item("ping", 0))),
            Some(abi::encode(&Outcome::Rejected(refused())))
        );
        assert_eq!(
            stored(&host, "pong", &fixture_relay::got(&item("ping", 1))),
            Some(b"after".to_vec())
        );

        // a reply run that refuses fails the whole frame
        let applied = host
            .apply(block(
                2,
                vec![submit(
                    "ping",
                    send(vec![
                        message("pong", note(b"before"), false),
                        message("pong", fail(true), true),
                    ]),
                )],
            ))
            .await
            .unwrap();
        assert_eq!(
            applied.submissions,
            vec![nested(
                receipt("ping", Outcome::Rejected(refused()), vec![]),
                vec![
                    receipt("pong", ok(b"erofeb"), vec![b"before"]),
                    receipt("pong", Outcome::Rejected(refused()), vec![]),
                    receipt("ping", Outcome::Rejected(refused()), vec![]),
                ]
            )]
        );
        assert_eq!(
            stored(&host, "pong", &fixture_relay::got(&item("ping", 0))),
            None
        );
        assert_eq!(
            stored(&host, "ping", &fixture_relay::done(&item("ping", 1))),
            None
        );
    });
}

/// A chain of `depth` messages, ping to pong and back, ending in a note.
fn chain(depth: u32) -> Script {
    if depth == 0 {
        return note(b"end");
    }
    let target = if depth.is_multiple_of(2) {
        "ping"
    } else {
        "pong"
    };
    Script::Send(vec![message(target, chain(depth - 1), false)])
}

fn innermost(receipt: &Receipt) -> (u32, &Receipt) {
    let mut deepest = receipt;
    let mut depth = 0;
    while let Some(inner) = deepest.nested.first() {
        deepest = inner;
        depth += 1;
    }
    (depth, deepest)
}

#[test]
fn messages_nest_as_deep_as_the_measured_stack_allows() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let applied = host
            .apply(block(
                1,
                vec![
                    submit("ping", abi::encode(&chain(MAX_DEPTH))),
                    submit("ping", abi::encode(&chain(MAX_DEPTH + 1))),
                ],
            ))
            .await
            .unwrap();
        let (depth, deepest) = innermost(&applied.submissions[0]);
        assert_eq!(depth, MAX_DEPTH);
        assert_eq!(deepest, &receipt("pong", ok(b"dne"), vec![b"end"]));
        let refusal = rejected(&applied.submissions[1]);
        assert_eq!(refusal.reason, reason::CAPACITY);
        assert_eq!(
            refusal.sentence,
            format!("messages nest deeper than {MAX_DEPTH}")
        );
    });
}

#[test]
fn a_frame_as_deep_as_a_merge_notice_that_asks_a_model_applies() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let deep = chain(MERGE_NOTICE_TO_MODEL_CALL_DEPTH);
        let applied = host
            .apply(block(1, vec![submit("ping", abi::encode(&deep))]))
            .await
            .unwrap();
        output(&applied.submissions[0]);
        let (depth, deepest) = innermost(&applied.submissions[0]);
        assert_eq!(depth, MERGE_NOTICE_TO_MODEL_CALL_DEPTH);
        assert_eq!(deepest, &receipt("pong", ok(b"dne"), vec![b"end"]));
    });
}

#[test]
fn a_new_founding_uses_measured_depth_regardless_of_its_name() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let genesis = Genesis {
            network: b"duckpond".to_vec(),
            ..standard()
        };
        let mut host = found(context, "net", dir.path(), genesis).await;
        let applied = host
            .apply(block(
                1,
                vec![
                    submit("ping", abi::encode(&chain(8))),
                    submit("ping", abi::encode(&chain(9))),
                ],
            ))
            .await
            .unwrap();
        let (depth, _) = innermost(&applied.submissions[0]);
        assert_eq!(depth, 8);
        output(&applied.submissions[1]);
        assert_eq!(innermost(&applied.submissions[1]).0, 9);
    });
}

fn budget_label(fuel: u64) -> &'static str {
    Box::leak(format!("budget_{fuel}").into_boxed_str())
}

async fn one_round_trip_applies_on(context: Ctx, fuel: u64) -> bool {
    let dir = fixture_wasm::home();
    let founded = Host::found(context, "net", dir.path(), block_id(0), metered_on(fuel)).await;
    let Ok((mut host, _)) = founded else {
        return false;
    };
    let applied = host
        .apply(block(1, vec![submit("ping", abi::encode(&chain(1)))]))
        .await
        .unwrap();
    matches!(applied.submissions[0].outcome, Outcome::Applied { .. })
}

#[test]
fn a_frame_runs_on_one_fuel_budget() {
    deterministic::Runner::default().start(|context| async move {
        let mut enough = FRAME_FUEL;
        while !one_round_trip_applies_on(context.child(budget_label(enough)), enough).await {
            enough *= 2;
        }
        let mut short = 0;
        while enough - short > 1 {
            let middle = short + (enough - short) / 2;
            match one_round_trip_applies_on(context.child(budget_label(middle)), middle).await {
                true => enough = middle,
                false => short = middle,
            }
        }
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), metered_on(enough)).await;
        let applied = host
            .apply(block(
                1,
                vec![
                    submit("ping", abi::encode(&chain(1))),
                    submit("ping", abi::encode(&chain(8))),
                ],
            ))
            .await
            .unwrap();
        assert!(
            matches!(applied.submissions[0].outcome, Outcome::Applied { .. }),
            "{:?}",
            applied.submissions[0]
        );
        assert_eq!(rejected(&applied.submissions[1]).reason, reason::TRAP);
    });
}

/// A probe script that asks `probe`'s own query to spin, `times` times.
fn spin_queries(times: usize) -> Vec<Step> {
    let spin = || HostOp::Query {
        program: "probe".into(),
        request: script(vec![Step::Spin]),
    };
    (0..times).map(|_| op(spin())).collect()
}

/// The refusal of a run whose frame spent its fuel.
fn spent() -> Refusal {
    Refusal::new(reason::TRAP, runtime::OUT_OF_FUEL)
}

fn metered() -> Genesis {
    metered_on(FRAME_FUEL)
}

fn metered_on(fuel: u64) -> Genesis {
    let mut metered = standard();
    metered.limits = Some(Limits {
        fuel,
        ..Limits::default()
    });
    metered
}

#[test]
fn a_query_inside_a_frame_runs_on_the_frame_budget() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), metered()).await;
        // each spin would burn a whole budget of its own: the first spends
        // the frame's, and the handler traps on what is left, nothing
        let applied = host
            .apply(block(1, vec![submit("probe", script(spin_queries(3)))]))
            .await
            .unwrap();
        assert_eq!(rejected(&applied.submissions[0]), &spent());
        // a query from outside any frame still runs on its own budget
        let asked = ask(&host, Layer::Confirmed, "probe", vec![Step::Env]).await;
        assert_eq!(asked.len(), 1);
    });
}

#[test]
fn a_spent_frame_starts_no_further_run() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), metered()).await;
        let spend = Message {
            target: "probe".into(),
            payload: script(spin_queries(1)),
            reply: true,
            acting: None,
        };
        let payload = send(vec![spend, message("pong", note(b"late"), false)]);
        let applied = host
            .apply(block(1, vec![submit("ping", payload)]))
            .await
            .unwrap();
        let frame = &applied.submissions[0];
        assert_eq!(rejected(frame), &spent());
        // the probe spends the frame; the reply it wanted, and pong after
        // it, never start
        assert_eq!(
            frame.nested,
            vec![
                rejected_receipt("probe", spent()),
                rejected_receipt("ping", spent()),
            ]
        );
        assert_eq!(
            stored(&host, "pong", &fixture_relay::got(&item("ping", 1))),
            None
        );
    });
}

fn rejected_receipt(program: &str, refusal: Refusal) -> Receipt {
    receipt(program, Outcome::Rejected(refusal), Vec::new())
}

#[test]
fn a_submission_acts_as_the_account_its_signer_holds() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("net"), "net", dir.path(), standard()).await;
        let stranger = |target: &str, payload| Submission {
            signer: b"stranger".to_vec(),
            ..submit(target, payload)
        };
        let sender = |receipt: &Receipt| match replies(receipt).as_slice() {
            [.., Reply::Env(env)] => env.sender.clone(),
            other => panic!("{other:?}"),
        };
        let env = || script(vec![Step::Env]);
        let env_again = || script(vec![get(b"again"), Step::Env]);
        let applied = host
            .apply(block(
                1,
                vec![
                    submit("probe", env()),
                    // a key that holds no account runs, as no one
                    stranger("probe", env()),
                    // identity seats it; the next frame in the block sees it
                    stranger("identity", abi::encode(&(b"stranger".to_vec(), 2u64))),
                    stranger("probe", env_again()),
                ],
            ))
            .await
            .unwrap();
        let senders: Vec<_> = [0, 1, 3].map(|at| sender(&applied.submissions[at])).into();
        assert_eq!(
            senders,
            [
                Some(Principal::Account(ACCOUNT)),
                None,
                Some(Principal::Account(2))
            ]
        );

        // an identity that does not give programs their accounts founds
        // nothing
        let dir = fixture_wasm::home();
        let mut broken = standard();
        broken.programs[2].code = PROBE.to_vec();
        let founded = Host::found(
            context.child("broken"),
            "broken",
            dir.path(),
            block_id(0),
            broken,
        )
        .await;
        assert!(
            matches!(founded, Err(Error::Genesis { .. })),
            "{:?}",
            founded.err()
        );
    });
}

#[test]
fn a_rejected_unit_leaves_no_writes_and_no_blobs() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let put = || {
            op(HostOp::BlobPutAlone {
                hash: HashKind::Sha256,
                kind: "page".into(),
                body: b"body".to_vec(),
            })
        };
        let id = blob::id_of(HashKind::Sha256, &blob::frame("page", b"body").unwrap()).unwrap();

        let applied = host
            .apply(block(
                1,
                vec![submit(
                    "probe",
                    script(vec![set(b"k", b"v"), put(), Step::Fail("nope".into())]),
                )],
            ))
            .await
            .unwrap();
        assert_eq!(
            rejected(&applied.submissions[0]),
            &Refusal::new("probe", "nope")
        );
        let touched: Vec<&str> = applied.writes.programs.keys().map(String::as_str).collect();
        assert_eq!(touched, [RECENT, SPENT]);
        assert_eq!(
            host.view(Layer::Confirmed).get("probe", b"k").unwrap(),
            None
        );
        assert_eq!(host.blob(&id, TIME).await.unwrap(), None);

        let applied = host
            .apply(block(
                2,
                vec![submit("probe", script(vec![set(b"k", b"v"), put()]))],
            ))
            .await
            .unwrap();
        assert_eq!(
            replies(&applied.submissions[0]),
            vec![
                Reply::Host(HostReply::Done),
                Reply::Host(HostReply::BlobId(id))
            ]
        );
        assert!(applied.writes.programs.contains_key(BLOBS));
        assert_eq!(
            host.blob(&id, TIME).await.unwrap(),
            Some(b"page 4\0body".to_vec())
        );
        assert!(host.missing_blobs().unwrap().is_empty());

        let reads = ask(
            &host,
            Layer::Confirmed,
            "probe",
            vec![
                op(HostOp::BlobGet(id)),
                op(HostOp::BlobStat(id)),
                op(HostOp::BlobRead {
                    id,
                    offset: 1,
                    len: 2,
                }),
                op(HostOp::BlobStat(BlobId::Sha1([0; 20]))),
                put(),
            ],
        )
        .await;
        assert_eq!(
            reads,
            vec![
                Reply::Host(HostReply::Blob(Some(Blob {
                    kind: "page".into(),
                    body: b"body".to_vec()
                }))),
                Reply::Host(HostReply::BlobHeader(Some(BlobHeader {
                    kind: "page".into(),
                    len: 4
                }))),
                Reply::Host(HostReply::Value(Some(b"od".to_vec()))),
                Reply::Host(HostReply::BlobHeader(None)),
                Reply::Host(HostReply::Refused(Refusal::new(
                    reason::UNSUPPORTED,
                    "a query does not write"
                ))),
            ]
        );

        let staged = blob::id_of(HashKind::Sha1, &blob::frame("note", b"x").unwrap()).unwrap();
        let applied = host
            .apply(block(
                3,
                vec![
                    submit(
                        "probe",
                        script(vec![op(HostOp::BlobPutAlone {
                            hash: HashKind::Sha1,
                            kind: "note".into(),
                            body: b"x".to_vec(),
                        })]),
                    ),
                    submit("probe", script(vec![op(HostOp::BlobStat(staged))])),
                ],
            ))
            .await
            .unwrap();
        assert_eq!(
            replies(&applied.submissions[1]),
            vec![Reply::Host(HostReply::BlobHeader(Some(BlobHeader {
                kind: "note".into(),
                len: 1
            })))]
        );
        assert_eq!(
            host.blob(&staged, TIME).await.unwrap(),
            Some(b"note 1\0x".to_vec())
        );
    });
}

#[test]
fn a_program_reads_a_put_blob_only_once_a_quorum_holds_its_bundle() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let framed = blob::frame("page", b"held").unwrap();
        let entry = blobs::Entry::of(&framed).unwrap();
        let id = entry.id;
        host.blobs().write(&id, &framed).unwrap();
        let put = |blobs: Vec<blobs::Entry>| abi::encode(&blobs::Op::Put { blobs });
        let receipt = |signer: &[u8], bundle: u64| Submission {
            signer: signer.to_vec(),
            ..submit("blobs", abi::encode(&blobs::Op::Receipt { bundle }))
        };
        let read = |id: BlobId, salt: u64| Submission {
            salt: Some(salt),
            ..submit("probe", script(vec![op(HostOp::BlobGet(id))]))
        };

        let applied = host
            .apply(block(
                1,
                vec![submit("blobs", put(vec![entry])), read(id, 1)],
            ))
            .await
            .unwrap();
        assert_eq!(output(&applied.submissions[0]), abi::encode(&0u64));
        assert_eq!(
            replies(&applied.submissions[1]),
            vec![Reply::Host(HostReply::Blob(None))]
        );
        assert!(!host.readable(&id, TIME).await.unwrap());

        let applied = host
            .apply(block(
                2,
                vec![receipt(SIGNER, 0), receipt(b"v1", 0), read(id, 2)],
            ))
            .await
            .unwrap();
        assert_eq!(
            rejected(&applied.submissions[0]).reason,
            reason::UNAUTHORIZED
        );
        assert!(matches!(
            applied.submissions[1].outcome,
            Outcome::Applied { .. }
        ));
        assert_eq!(
            replies(&applied.submissions[2]),
            vec![Reply::Host(HostReply::Blob(Some(Blob {
                kind: "page".into(),
                body: b"held".to_vec(),
            })))]
        );
        assert!(host.readable(&id, TIME).await.unwrap());

        let lacking = blob::frame("page", b"held, never gathered").unwrap();
        let lacking = blobs::Entry::of(&lacking).unwrap();
        let lacked = lacking.id;
        host.apply(block(3, vec![submit("blobs", put(vec![lacking]))]))
            .await
            .unwrap();
        host.apply(block(4, vec![receipt(b"v1", 1)])).await.unwrap();
        let unavailable = host.apply(block(5, vec![read(lacked, 5)])).await;
        assert!(
            matches!(unavailable, Err(Error::BlobUnavailable(missing)) if missing == lacked),
            "{unavailable:?}"
        );
    });
}

#[test]
fn an_epoch_is_recorded_as_the_block_ending_the_one_before_commits() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let [v1, v2, r3] = [1, 2, 3].map(|seed| {
            let key = ed25519::PrivateKey::from_seed(seed).public_key();
            key.as_ref().to_vec()
        });
        let founding = vec![member(&v1, "v1:1")];
        let genesis = Genesis {
            validators: founding.clone(),
            ..standard()
        };
        let mut host = found(context, "net", dir.path(), genesis).await;
        let members = vec![
            member(&v1, "v1:1"),
            member(&v2, "v2:2"),
            member(&r3, "r3:3"),
        ];
        let keys = vec![v1.clone(), v2.clone()];

        host.apply(block(1, Vec::new())).await.unwrap();
        let seating = vec![enroll(&v2, "v2:2"), enroll(&r3, "r3:3"), promote(&v2)];
        let applied = host.apply(block(2, seating)).await.unwrap();
        let outcomes: Vec<Outcome> = applied
            .submissions
            .into_iter()
            .map(|receipt| receipt.outcome)
            .collect();
        let enacted = ok(&abi::encode(&fixture_valset::Voted::Enacted));
        assert_eq!(outcomes, vec![ok(b""), ok(b""), enacted]);
        assert_eq!(host.epoch_members(0).unwrap(), Some(founding.clone()));
        assert_eq!(host.epoch_validators(0).unwrap(), Some(vec![v1.clone()]));
        assert_eq!(host.epoch_members(1).unwrap(), None);
        assert_eq!(host.epoch_validators(1).unwrap(), None);

        host.apply(block(3, Vec::new())).await.unwrap();
        assert_eq!(host.epoch_members(0).unwrap(), Some(founding));
        assert_eq!(host.epoch_members(1).unwrap(), Some(members.clone()));
        assert_eq!(host.epoch_validators(1).unwrap(), Some(keys.clone()));
        assert_eq!(host.epoch_members(2).unwrap(), None);
        assert_eq!(
            host.tip().unwrap(),
            Tip {
                height: 3,
                id: block_id(3)
            }
        );

        for height in 4..=6 {
            host.apply(block(height, Vec::new())).await.unwrap();
            assert_eq!(host.epoch_members(2).unwrap(), None);
        }
        host.apply(block(7, Vec::new())).await.unwrap();
        assert_eq!(host.epoch_members(2).unwrap(), Some(members));
        assert_eq!(host.epoch_validators(2).unwrap(), Some(keys));
    });
}

#[test]
fn the_roster_admits_swaps_and_drops_programs() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), "net", dir.path(), standard()).await;
        let programs = host.programs().unwrap();
        let relay = programs["ping"];
        let probe = programs["probe"];

        host.apply(block(
            1,
            vec![submit("programs", change("echo", relay, Vec::new()))],
        ))
        .await
        .unwrap();
        let applied = host.apply(block(2, Vec::new())).await.unwrap();
        assert_eq!(
            applied.admissions,
            vec![
                receipt("identity", ok(b""), vec![]),
                receipt("echo", ok(b""), vec![]),
            ]
        );
        let eleventh = fixture_identity::PROGRAMS_FROM + 10;
        assert_eq!(account_of(&host, "echo").await, Some(eleventh));
        assert_eq!(host.programs().unwrap()["echo"], relay);
        let applied = host
            .apply(block(
                3,
                vec![submit(
                    "echo",
                    send(vec![message("ping", note(b"hi"), false)]),
                )],
            ))
            .await
            .unwrap();
        assert_eq!(
            output(&applied.submissions[0]),
            abi::encode(&vec![item("echo", 0)])
        );

        host.apply(block(
            4,
            vec![submit(
                "programs",
                change("echo", probe, script(Vec::new())),
            )],
        ))
        .await
        .unwrap();
        let applied = host.apply(block(5, Vec::new())).await.unwrap();
        assert_eq!(applied.admissions, vec![receipt("echo", ok(b""), vec![])]);
        let swapped = applied
            .writes
            .programs
            .get(host::PROGRAMS)
            .is_some_and(|written| written.contains_key(b"echo".as_slice()));
        assert!(swapped, "a swap writes `$programs` at the program's id");
        assert_eq!(host.programs().unwrap()["echo"], probe);
        let env = ask(&host, Layer::Confirmed, "echo", vec![Step::Env]).await;
        assert_eq!(
            env,
            vec![Reply::Env(Env {
                network: b"net".to_vec(),
                height: 5,
                time: TIME,
                me: "echo".into(),
                origin: Origin::External(SIGNER.to_vec()),
                sender: None,
                roles: roles(),
                cause: Cause::Direct,
            })]
        );

        host.apply(block(
            6,
            vec![submit(
                "programs",
                abi::encode(&Change::Remove("echo".into())),
            )],
        ))
        .await
        .unwrap();
        let applied = host.apply(block(7, Vec::new())).await.unwrap();
        assert!(applied.admissions.is_empty());
        assert!(!host.programs().unwrap().contains_key("echo"));
        assert!(host.store().commitment("echo").is_none());
        let mut host = restart(context.child("restart"), dir.path(), host).await;
        let applied = host
            .apply(block(8, vec![submit("echo", script(Vec::new()))]))
            .await
            .unwrap();
        assert_eq!(
            rejected(&applied.submissions[0]).reason,
            reason::UNKNOWN_PROGRAM
        );
        assert_eq!(
            host.query(Layer::Confirmed, TIME, Origin::System, "echo", Vec::new())
                .await
                .unwrap(),
            Err(Refusal::new(reason::UNKNOWN_PROGRAM, "echo"))
        );

        host.apply(block(
            9,
            vec![
                submit(
                    "programs",
                    change("ghost", BlobId::Sha256([9; 32]), Vec::new()),
                ),
                submit("programs", change("$evil", relay, Vec::new())),
                submit(
                    "programs",
                    change("bad", probe, script(vec![Step::Fail("no".into())])),
                ),
            ],
        ))
        .await
        .unwrap();
        let applied = host.apply(block(10, Vec::new())).await.unwrap();
        // bad's account is given, then undone with its refused init
        assert_eq!(
            applied.admissions,
            vec![
                receipt("identity", ok(b""), vec![]),
                receipt(
                    "bad",
                    Outcome::Rejected(Refusal::new("probe", "no")),
                    vec![]
                ),
                receipt(
                    "ghost",
                    Outcome::Rejected(Refusal::new(
                        reason::NOT_FOUND,
                        format!("code {} is no blob this network holds", "09".repeat(32))
                    )),
                    vec![]
                ),
            ]
        );
        assert_eq!(account_of(&host, "bad").await, None);
        let programs = host.programs().unwrap();
        let ids: Vec<&str> = programs.keys().map(String::as_str).collect();
        assert_eq!(
            ids,
            [
                "access", "awaits", "blobs", "halo", "identity", "ping", "pong", "probe",
                "programs", "valset"
            ]
        );
        let applied = host.apply(block(11, Vec::new())).await.unwrap();
        assert!(applied.admissions.is_empty(), "{:?}", applied.admissions);
        let applied = host
            .apply(block(12, vec![submit("bad", script(Vec::new()))]))
            .await
            .unwrap();
        let refused = rejected(&applied.submissions[0]);
        assert_eq!(refused.reason, reason::UNKNOWN_PROGRAM);
        assert!(refused.sentence.contains("probe: no"), "{refused:?}");
    });
}

/// A later install whose account identity refuses does not run: its init
/// never runs, the receipt says so, a call to it says why on a node that
/// restarted too, and it is tried again only when the roster changes, which
/// admits it once identity gives it its account.
#[test]
fn a_program_identity_gives_no_account_is_not_admitted() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), "net", dir.path(), standard()).await;
        let relay = host.programs().unwrap()["ping"];
        let closed =
            |number: u64| submit("identity", abi::encode(&(b"#closed/late".to_vec(), number)));
        host.apply(block(
            1,
            vec![
                closed(1),
                submit("programs", change("late", relay, Vec::new())),
            ],
        ))
        .await
        .unwrap();
        let refused = vec![receipt(
            "identity",
            Outcome::Rejected(Refusal::new("closed", "late")),
            vec![],
        )];
        for (height, admissions) in [(2, refused), (3, Vec::new())] {
            let applied = host.apply(block(height, Vec::new())).await.unwrap();
            assert_eq!(applied.admissions, admissions);
            assert!(!host.programs().unwrap().contains_key("late"));
            assert!(host.store().commitment("late").is_none());
            assert_eq!(account_of(&host, "late").await, None);
        }
        let mut host = restart(context.child("restart"), dir.path(), host).await;
        let applied = host
            .apply(block(
                4,
                vec![submit(
                    "late",
                    send(vec![message("ping", note(b"hi"), false)]),
                )],
            ))
            .await
            .unwrap();
        assert!(applied.admissions.is_empty(), "{:?}", applied.admissions);
        assert_eq!(
            rejected(&applied.submissions[0]).reason,
            reason::UNKNOWN_PROGRAM
        );
        assert!(
            rejected(&applied.submissions[0])
                .sentence
                .contains("closed: late"),
            "{:?}",
            applied.submissions[0]
        );

        host.apply(block(5, vec![closed(0)])).await.unwrap();
        let applied = host.apply(block(6, Vec::new())).await.unwrap();
        assert!(applied.admissions.is_empty(), "{:?}", applied.admissions);
        host.apply(block(
            7,
            vec![submit("programs", change("echo", relay, Vec::new()))],
        ))
        .await
        .unwrap();
        let applied = host.apply(block(8, Vec::new())).await.unwrap();
        assert_eq!(
            applied.admissions,
            vec![
                receipt("identity", ok(b""), vec![]),
                receipt("echo", ok(b""), vec![]),
                receipt("identity", ok(b""), vec![]),
                receipt("late", ok(b""), vec![]),
            ]
        );
        assert_eq!(host.programs().unwrap()["late"], relay);
        assert!(account_of(&host, "late").await.is_some());
    });
}

#[test]
fn queries_read_layers_and_the_preconfirmed_layer_dies_at_commit() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        host.apply(block(
            1,
            vec![submit("probe", script(vec![set(b"a", b"1")]))],
        ))
        .await
        .unwrap();
        let mut speculative = host.snapshot().unwrap();
        let receipts = receipts_of(
            speculative
                .preconfirm(
                    TIME,
                    held(vec![submit(
                        "probe",
                        script(vec![set(b"a", b"2"), set(b"b", b"3")]),
                    )]),
                )
                .await
                .unwrap(),
        );
        assert_eq!(
            receipts,
            vec![receipt(
                "probe",
                ok(&abi::encode(&vec![Reply::Host(HostReply::Done); 2])),
                vec![]
            )]
        );

        let steps = || {
            vec![
                get(b"a"),
                get(b"b"),
                op(HostOp::CommittedGet(b"a".to_vec())),
                op(HostOp::Scan(Scan::prefix(b""))),
                Step::Env,
            ]
        };
        let entry = |key: &[u8], value: &[u8]| Entry {
            key: key.to_vec(),
            value: value.to_vec(),
        };
        assert_eq!(
            ask(&host, Layer::Confirmed, "probe", steps()).await,
            vec![
                Reply::Host(HostReply::Value(Some(b"1".to_vec()))),
                Reply::Host(HostReply::Value(None)),
                Reply::Host(HostReply::Value(Some(b"1".to_vec()))),
                Reply::Host(HostReply::Entries(vec![entry(b"a", b"1")])),
                Reply::Env(Env {
                    network: b"net".to_vec(),
                    height: 1,
                    time: TIME,
                    me: "probe".into(),
                    origin: Origin::External(SIGNER.to_vec()),
                    sender: None,
                    roles: roles(),
                    cause: Cause::Direct,
                }),
            ]
        );
        assert_eq!(
            ask_over(&speculative, Layer::Preconfirmed, "probe", steps()).await,
            vec![
                Reply::Host(HostReply::Value(Some(b"2".to_vec()))),
                Reply::Host(HostReply::Value(Some(b"3".to_vec()))),
                Reply::Host(HostReply::Value(Some(b"1".to_vec()))),
                Reply::Host(HostReply::Entries(vec![
                    entry(b"a", b"2"),
                    entry(b"b", b"3")
                ])),
                Reply::Env(Env {
                    network: b"net".to_vec(),
                    height: 2,
                    time: TIME,
                    me: "probe".into(),
                    origin: Origin::External(SIGNER.to_vec()),
                    sender: None,
                    roles: roles(),
                    cause: Cause::Direct,
                }),
            ]
        );
        assert_eq!(
            speculative
                .source()
                .view(Layer::Preconfirmed)
                .get("probe", b"b")
                .unwrap(),
            Some(b"3".to_vec())
        );

        host.apply(block(2, Vec::new())).await.unwrap();
        assert_eq!(
            ask_over(
                &host.snapshot().unwrap(),
                Layer::Preconfirmed,
                "probe",
                vec![get(b"a"), get(b"b")]
            )
            .await,
            vec![
                Reply::Host(HostReply::Value(Some(b"1".to_vec()))),
                Reply::Host(HostReply::Value(None))
            ]
        );
    });
}

fn put_blob(kind: &str, body: &[u8]) -> Step {
    op(HostOp::BlobPutAlone {
        hash: HashKind::Sha256,
        kind: kind.to_owned(),
        body: body.to_vec(),
    })
}

fn blob_id(kind: &str, body: &[u8]) -> BlobId {
    blob::id_of(HashKind::Sha256, &blob::frame(kind, body).unwrap()).unwrap()
}

fn read_blob(id: BlobId) -> Vec<Step> {
    vec![op(HostOp::BlobGet(id))]
}

fn blob_reply(kind: &str, body: &[u8]) -> Vec<Reply> {
    vec![Reply::Host(HostReply::Blob(Some(Blob {
        kind: kind.to_owned(),
        body: body.to_vec(),
    })))]
}

fn no_blob_reply() -> Vec<Reply> {
    vec![Reply::Host(HostReply::Blob(None))]
}

#[test]
fn a_preconfirmed_blob_reads_in_the_preconfirmed_layer_before_its_block_commits() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let id = blob_id("page", b"body");
        let put = submit("probe", script(vec![put_blob("page", b"body")]));

        let mut speculative = host.snapshot().unwrap();
        let predicted = speculative
            .preconfirm(TIME, held(vec![put.clone()]))
            .await
            .unwrap();
        assert_eq!(
            replies(&predicted[0].receipt),
            vec![Reply::Host(HostReply::BlobId(id))]
        );
        assert_eq!(
            ask_over(&speculative, Layer::Preconfirmed, "probe", read_blob(id)).await,
            blob_reply("page", b"body")
        );
        assert_eq!(
            ask(&host, Layer::Confirmed, "probe", read_blob(id)).await,
            no_blob_reply()
        );
        assert_eq!(host.blob(&id, TIME).await.unwrap(), None);

        host.apply(block(1, Vec::new())).await.unwrap();
        let mut speculative = host.snapshot().unwrap();
        assert_eq!(
            ask_over(&speculative, Layer::Preconfirmed, "probe", read_blob(id)).await,
            no_blob_reply()
        );
        speculative
            .preconfirm(TIME, held(vec![put.clone()]))
            .await
            .unwrap();
        assert_eq!(
            ask_over(&speculative, Layer::Preconfirmed, "probe", read_blob(id)).await,
            blob_reply("page", b"body")
        );

        host.apply(block(2, vec![put])).await.unwrap();
        assert_eq!(
            ask(&host, Layer::Confirmed, "probe", read_blob(id)).await,
            blob_reply("page", b"body")
        );
        assert_eq!(
            ask_over(
                &host.snapshot().unwrap(),
                Layer::Preconfirmed,
                "probe",
                read_blob(id)
            )
            .await,
            blob_reply("page", b"body")
        );
        assert_eq!(
            host.blob(&id, TIME).await.unwrap(),
            Some(blob::frame("page", b"body").unwrap())
        );
    });
}

/// Puts what a host lacks into its store as a run waits for it, and keeps what was asked for.
struct Carrier {
    blobs: blob::Blobs,
    framed: BTreeMap<BlobId, Vec<u8>>,
    asked: Mutex<Vec<BlobId>>,
}

impl Carrier {
    fn to(host: &Host<Ctx>, framed: BTreeMap<BlobId, Vec<u8>>) -> Arc<Carrier> {
        Arc::new(Carrier {
            blobs: host.blobs().clone(),
            framed,
            asked: Mutex::default(),
        })
    }

    fn asked(&self) -> Vec<BlobId> {
        self.asked.lock().unwrap().clone()
    }
}

impl host::Brings for Carrier {
    fn brings(&self, id: BlobId) -> host::Bringing<'_> {
        Box::pin(async move {
            self.asked.lock().unwrap().push(id);
            let mut slept = false;
            std::future::poll_fn(|cx| {
                if std::mem::replace(&mut slept, true) {
                    return Poll::Ready(());
                }
                cx.waker().wake_by_ref();
                Poll::Pending
            })
            .await;
            let Some(framed) = self.framed.get(&id) else {
                return false;
            };
            self.blobs.write(&id, framed).unwrap();
            true
        })
    }
}

/// Three pages the state names, which only a host that `had` them holds the bytes of.
struct Pages {
    ids: [BlobId; 3],
    framed: BTreeMap<BlobId, Vec<u8>>,
}

impl Pages {
    fn new() -> Pages {
        let framed = ["first page", "second page", "third page"]
            .map(|body| blob::frame("page", body.as_bytes()).unwrap());
        let ids = framed
            .each_ref()
            .map(|framed| blobs::Entry::of(framed).unwrap().id);
        Pages {
            ids,
            framed: ids.into_iter().zip(framed).collect(),
        }
    }

    async fn named_by(&self, context: Ctx, name: &str, dir: &Path) -> Host<Ctx> {
        let mut host = found(context, name, dir, standard()).await;
        let entries = self.ids.iter().map(|id| &self.framed[id]);
        let put = blobs::Op::Put {
            blobs: entries
                .map(|framed| blobs::Entry::of(framed).unwrap())
                .collect(),
        };
        host.apply(block(1, vec![submit("blobs", abi::encode(&put))]))
            .await
            .unwrap();
        let receipt = Submission {
            signer: b"v1".to_vec(),
            ..submit("blobs", abi::encode(&blobs::Op::Receipt { bundle: 0 }))
        };
        host.apply(block(2, vec![receipt])).await.unwrap();
        host
    }

    async fn had_by(&self, context: Ctx, name: &str, dir: &Path) -> Host<Ctx> {
        let host = self.named_by(context, name, dir).await;
        for (id, framed) in &self.framed {
            host.blobs().write(id, framed).unwrap();
        }
        host
    }

    fn read(&self) -> Block {
        let [first, second, third] = self.ids;
        let piece = HostOp::BlobRead {
            id: second,
            offset: 2,
            len: 5,
        };
        let between_writes = script(vec![
            set(b"k", b"before"),
            op(HostOp::BlobStat(first)),
            op(HostOp::BlobGet(first)),
            op(piece),
            set(b"k", b"after"),
        ]);
        let again = script(vec![
            get(b"k"),
            op(HostOp::BlobGet(third)),
            op(HostOp::BlobGet(first)),
        ]);
        block(
            3,
            vec![submit("probe", between_writes), submit("probe", again)],
        )
    }
}

#[test]
fn a_block_waits_at_each_blob_it_lacks_and_ends_as_one_that_had_them() {
    deterministic::Runner::default().start(|context| async move {
        let pages = Pages::new();
        let [had_dir, lacked_dir] = [(); 2].map(|()| fixture_wasm::home());
        let mut had = pages
            .had_by(context.child("had"), "had", had_dir.path())
            .await;
        let mut lacked = pages
            .named_by(context.child("lacked"), "lacked", lacked_dir.path())
            .await;

        let whole = had.apply(pages.read()).await.unwrap();
        let carrier = Carrier::to(&lacked, pages.framed.clone());
        let waited = lacked
            .apply_bringing(pages.read(), carrier.clone())
            .await
            .unwrap();

        assert_eq!(
            carrier.asked(),
            pages.ids,
            "each once, where the block stood: it never began again"
        );
        for receipt in &waited.submissions {
            assert!(
                matches!(receipt.outcome, Outcome::Applied { .. }),
                "{receipt:?}"
            );
        }
        assert_eq!(waited.submissions, whole.submissions);
        assert_eq!(waited.admissions, whole.admissions);
        assert_eq!(waited.unbegun, whole.unbegun);
        assert_eq!(waited.records, whole.records);
        assert_eq!(waited.writes, whole.writes);
        assert_eq!(waited.root, whole.root);
        assert_eq!(lacked.root().unwrap(), had.root().unwrap());
    });
}

#[test]
fn a_block_whose_blob_does_not_come_commits_nothing_and_applies_once_it_is_here() {
    deterministic::Runner::default().start(|context| async move {
        let pages = Pages::new();
        let [had_dir, lacked_dir] = [(); 2].map(|()| fixture_wasm::home());
        let mut had = pages
            .had_by(context.child("had"), "had", had_dir.path())
            .await;
        let mut lacked = pages
            .named_by(context.child("lacked"), "lacked", lacked_dir.path())
            .await;
        let before = lacked.root().unwrap();
        let [first, second, _] = pages.ids;

        let mut without_the_second = pages.framed.clone();
        without_the_second.remove(&second);
        let carrier = Carrier::to(&lacked, without_the_second);
        let ended = lacked.apply_bringing(pages.read(), carrier.clone()).await;
        assert!(
            matches!(ended, Err(Error::BlobUnavailable(missing)) if missing == second),
            "{ended:?}"
        );
        assert_eq!(carrier.asked(), [first, second]);
        assert_eq!(lacked.root().unwrap(), before);
        assert_eq!(lacked.height().unwrap(), 2);

        let unasked = lacked.apply(pages.read()).await;
        assert!(
            matches!(unasked, Err(Error::BlobUnavailable(missing)) if missing == second),
            "{unasked:?}"
        );
        assert_eq!(carrier.asked().len(), 2, "one apply's waits end with it");

        for (id, framed) in &pages.framed {
            lacked.blobs().write(id, framed).unwrap();
        }
        let applied = lacked.apply(pages.read()).await.unwrap();
        let whole = had.apply(pages.read()).await.unwrap();
        assert_eq!(applied.submissions, whole.submissions);
        assert_eq!(applied.root, whole.root);
    });
}

#[test]
fn a_query_waits_at_each_blob_it_lacks_and_burns_and_reads_what_one_that_had_them_does() {
    deterministic::Runner::default().start(|context| async move {
        let pages = Pages::new();
        let [had_dir, lacked_dir] = [(); 2].map(|()| fixture_wasm::home());
        let had = pages
            .had_by(context.child("had"), "had", had_dir.path())
            .await;
        let lacked = pages
            .named_by(context.child("lacked"), "lacked", lacked_dir.path())
            .await;
        let carrier = Carrier::to(&lacked, pages.framed.clone());
        let (had, lacked) = (had.snapshot().unwrap(), lacked.snapshot().unwrap());
        let asked = script(pages.ids.map(|id| op(HostOp::BlobGet(id))).into());
        let origin = || Origin::External(SIGNER.to_vec());

        let (whole, whole_reads) = had
            .source()
            .recorded(Layer::Confirmed, TIME, origin(), "probe", asked.clone())
            .await
            .unwrap();
        let (waited, waited_reads) = lacked
            .source()
            .bringing(&*carrier)
            .recorded(Layer::Confirmed, TIME, origin(), "probe", asked)
            .await
            .unwrap();
        assert_eq!(carrier.asked(), pages.ids);
        assert!(whole.answer.is_ok(), "{:?}", whole.answer);
        assert_eq!(waited.answer, whole.answer);
        assert_eq!(waited.fuel, whole.fuel);
        assert_eq!(waited_reads, whole_reads);
    });
}

#[test]
fn a_failed_preconfirm_keeps_what_was_preconfirmed_before_it_and_nothing_of_its_own() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let lacking =
            blobs::Entry::of(&blob::frame("page", b"held, never gathered").unwrap()).unwrap();
        let lacked = lacking.id;
        let lacking = abi::encode(&blobs::Op::Put {
            blobs: vec![lacking],
        });
        let receipt = abi::encode(&blobs::Op::Receipt { bundle: 0 });
        host.apply(block(1, vec![submit("blobs", lacking)]))
            .await
            .unwrap();
        host.apply(block(
            2,
            vec![Submission {
                signer: b"v1".to_vec(),
                ..submit("blobs", receipt)
            }],
        ))
        .await
        .unwrap();

        let earlier = submit(
            "probe",
            script(vec![set(b"k", b"v"), put_blob("page", b"body")]),
        );
        let mut speculative = host.snapshot().unwrap();
        speculative
            .preconfirm(TIME, held(vec![earlier]))
            .await
            .unwrap();

        let beside = submit("probe", script(vec![set(b"m", b"y")]));
        let failing = submit(
            "probe",
            script(vec![
                set(b"j", b"x"),
                put_blob("note", b"lost"),
                op(HostOp::BlobGet(lacked)),
            ]),
        );
        let failed = speculative
            .preconfirm(TIME, held(vec![beside.clone(), failing.clone()]))
            .await;
        assert!(
            matches!(failed, Err(Error::BlobUnavailable(missing)) if missing == lacked),
            "{failed:?}"
        );

        let source = speculative.source();
        let preconfirmed = source.view(Layer::Preconfirmed);
        assert_eq!(
            preconfirmed.get("probe", b"k").unwrap(),
            Some(b"v".to_vec())
        );
        assert_eq!(preconfirmed.get("probe", b"j").unwrap(), None);
        assert_eq!(preconfirmed.get("probe", b"m").unwrap(), None);
        assert_eq!(
            ask_over(
                &speculative,
                Layer::Preconfirmed,
                "probe",
                read_blob(blob_id("page", b"body"))
            )
            .await,
            blob_reply("page", b"body")
        );
        assert_eq!(
            ask_over(
                &speculative,
                Layer::Preconfirmed,
                "probe",
                read_blob(blob_id("note", b"lost"))
            )
            .await,
            no_blob_reply()
        );

        let again = speculative.preconfirm(TIME, held(vec![failing])).await;
        assert!(
            matches!(again, Err(Error::BlobUnavailable(missing)) if missing == lacked),
            "{again:?}"
        );
        let predicted = speculative
            .preconfirm(TIME, held(vec![beside]))
            .await
            .unwrap();
        assert_eq!(
            replies(&predicted[0].receipt),
            vec![Reply::Host(HostReply::Done)]
        );
    });
}

#[test]
fn the_flushed_layer_holds_the_writes_of_only_the_frames_that_flush() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let host = found(context, "net", dir.path(), standard()).await;
        let mut speculative = host.snapshot().unwrap();
        let hidden = submit("probe", script(vec![set(b"a", b"1")]));
        let shown = submit("probe", script(vec![set(b"b", b"2")]));
        let predicted = speculative
            .preconfirm(TIME, vec![(hidden, Flush::Held), (shown, Flush::Shown)])
            .await
            .unwrap();
        assert!(predicted[0].flushed.is_empty());
        let flushed_b = predicted[1]
            .flushed
            .values()
            .any(|slots| slots.get(b"b".as_slice()) == Some(&Some(b"2".to_vec())));
        assert!(flushed_b, "{:?}", predicted[1].flushed);
        let flushed_a = predicted[1]
            .flushed
            .values()
            .any(|slots| slots.contains_key(b"a".as_slice()));
        assert!(!flushed_a);
        let source = speculative.source();
        let flushed = source.view(Layer::Flushed);
        assert_eq!(flushed.get("probe", b"b").unwrap(), Some(b"2".to_vec()));
        assert_eq!(flushed.get("probe", b"a").unwrap(), None);
        let preconfirmed = source.view(Layer::Preconfirmed);
        assert_eq!(
            preconfirmed.get("probe", b"a").unwrap(),
            Some(b"1".to_vec())
        );
    });
}

#[test]
fn sibling_queries_route_by_id_and_a_cycle_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let twins = genesis(vec![
            founding("ping", RELAY, Vec::new()),
            founding("probe", PROBE, script(Vec::new())),
            founding("twin", PROBE, script(Vec::new())),
        ]);
        let mut host = found(context, "net", dir.path(), twins).await;
        host.apply(block(
            1,
            vec![submit("probe", script(vec![set(b"k", b"v")]))],
        ))
        .await
        .unwrap();

        let query = |program: &str, steps: Vec<Step>| {
            op(HostOp::Query {
                program: program.to_owned(),
                request: script(steps),
            })
        };
        assert_eq!(
            ask(
                &host,
                Layer::Confirmed,
                "twin",
                vec![
                    query("probe", vec![get(b"k"), Step::Env]),
                    query("nobody", Vec::new()),
                    op(HostOp::Root("ping".into())),
                    op(HostOp::Root("nobody".into())),
                ]
            )
            .await,
            vec![
                Reply::Host(HostReply::Query(Ok(abi::encode(&vec![
                    Reply::Host(HostReply::Value(Some(b"v".to_vec()))),
                    Reply::Env(Env {
                        network: b"net".to_vec(),
                        height: 1,
                        time: TIME,
                        me: "probe".into(),
                        origin: Origin::Program("twin".into()),
                        sender: None,
                        roles: roles(),
                        cause: Cause::Direct,
                    }),
                ])))),
                Reply::Host(HostReply::Query(Err(Refusal::new(
                    reason::UNKNOWN_PROGRAM,
                    "nobody"
                )))),
                Reply::Host(HostReply::Root(host.store().root("ping").unwrap())),
                Reply::Host(HostReply::Root(None)),
            ]
        );

        let applied = host
            .apply(block(
                2,
                vec![submit(
                    "probe",
                    script(vec![
                        set(b"k2", b"v2"),
                        query(
                            "twin",
                            vec![query("probe", vec![get(b"k2"), query("twin", Vec::new())])],
                        ),
                    ]),
                )],
            ))
            .await
            .unwrap();
        let cycle = Refusal::new(
            reason::PROTOCOL,
            "twin is already answering a query on this stack",
        );
        let innermost = vec![
            Reply::Host(HostReply::Value(Some(b"v2".to_vec()))),
            Reply::Host(HostReply::Query(Err(cycle))),
        ];
        let twin = vec![Reply::Host(HostReply::Query(Ok(abi::encode(&innermost))))];
        assert_eq!(
            replies(&applied.submissions[0]),
            vec![
                Reply::Host(HostReply::Done),
                Reply::Host(HostReply::Query(Ok(abi::encode(&twin))))
            ]
        );
    });
}

#[test]
fn crypto_verifies_every_scheme() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let host = found(context, "net", dir.path(), standard()).await;
        let namespace = b"ducktape:test".to_vec();
        let message = b"the message".to_vec();

        let ed = ed25519::PrivateKey::from_seed(7);
        let ed_key = ed.public_key().as_ref().to_vec();
        let ed_sig = testkit::ed25519_proof(&ed, &namespace, &message);
        let eth = testkit::eth_key(7);
        let k_key = testkit::eth_pubkey(&eth);
        let k_sig = testkit::eth_proof(&eth, &namespace, &message);
        let passkey = testkit::passkey(7);
        let p_key = testkit::passkey_pubkey(&passkey);
        let p_sig = testkit::passkey_proof(&passkey, "ducktape.test", &namespace, &message, true);
        let mldsa = testkit::mldsa_key(7);
        let m_key = mldsa.public_key();
        let m_sig = mldsa.sign(&namespace, &message);
        let slhdsa = testkit::slhdsa_key(7);
        let s_key = slhdsa.public_key();
        let s_sig = slhdsa.sign(&namespace, &message);
        let (b_key, b_sig) = {
            let private = Private::new(Scalar::from_u64(7));
            let public = ops::compute_public::<MinPk>(&private);
            let signature = ops::sign_message::<MinPk>(&private, &namespace, &message);
            (public.encode().to_vec(), signature.encode().to_vec())
        };
        let verify = |scheme: Scheme, key: &[u8], message: &[u8], signature: &[u8]| {
            op(HostOp::Crypto(CryptoOp::Verify {
                scheme,
                key: key.to_vec(),
                namespace: namespace.clone(),
                message: message.to_vec(),
                signature: signature.to_vec(),
            }))
        };
        let steps = vec![
            op(HostOp::Crypto(CryptoOp::Sha256(b"abc".to_vec()))),
            verify(Scheme::Ed25519, &ed_key, &message, &ed_sig),
            verify(Scheme::Secp256k1, &k_key, &message, &k_sig),
            verify(Scheme::Secp256r1, &p_key, &message, &p_sig),
            verify(Scheme::Bls12381, &b_key, &message, &b_sig),
            verify(Scheme::Ed25519, &ed_key, b"other", &ed_sig),
            verify(Scheme::Secp256k1, &k_key, b"other", &k_sig),
            verify(Scheme::Secp256r1, &p_key, b"other", &p_sig),
            verify(Scheme::Bls12381, &b_key, b"other", &b_sig),
            verify(Scheme::Ed25519, b"short", &message, &ed_sig),
            verify(Scheme::Bls12381, &ed_key, &message, &b_sig),
            verify(Scheme::MlDsa65, &m_key, &message, &m_sig),
            verify(Scheme::MlDsa65, &m_key, b"other", &m_sig),
            verify(Scheme::MlDsa65, &ed_key, &message, &ed_sig),
            verify(Scheme::SlhDsaSha2_192s, &s_key, &message, &s_sig),
            verify(Scheme::SlhDsaSha2_192s, &s_key, b"other", &s_sig),
            verify(Scheme::SlhDsaSha2_192s, &ed_key, &message, &ed_sig),
        ];
        let verdicts = ask(&host, Layer::Confirmed, "probe", steps).await;
        let expected: Vec<Reply> = std::iter::once(HostReply::Crypto(CryptoReply::Digest(
            sha2::Sha256::digest(b"abc").into(),
        )))
        .chain(
            [
                true, true, true, true, false, false, false, false, false, false, true, false,
                false, true, false, false,
            ]
            .map(|valid| HostReply::Crypto(CryptoReply::Verified(valid))),
        )
        .map(Reply::Host)
        .collect();
        assert_eq!(verdicts, expected);
    });
}

async fn queried(host: &Host<Ctx>, steps: Vec<Step>) -> Queried {
    host.source()
        .queried(
            Layer::Confirmed,
            TIME,
            Origin::External(SIGNER.to_vec()),
            "probe",
            script(steps),
        )
        .await
        .unwrap()
}

#[derive(Default)]
struct Told(Mutex<Vec<Cost>>);

impl Hears for Told {
    fn cost(&self, cost: Cost) {
        self.0.lock().unwrap().push(cost);
    }
}

#[test]
fn whoever_hears_a_source_is_told_each_query_over_it_once_and_a_watched_one_tells_its_caller() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut genesis = standard();
        genesis
            .programs
            .push(founding("other", PROBE, script(Vec::new())));
        let host = found(context, "net", dir.path(), genesis).await;
        let told = Told::default();
        let source = host.source().heard_by(&told);
        let nested = HostOp::Query {
            program: "other".into(),
            request: script(vec![get(b"x")]),
        };
        let request = script(vec![op(nested)]);
        let work = Work::of("probe", &ProgramCall::Query(request.clone()));
        let origin = || Origin::External(SIGNER.to_vec());
        let queried = source
            .queried(Layer::Confirmed, TIME, origin(), "probe", request.clone())
            .await
            .unwrap();
        let heard = std::mem::take(&mut *told.0.lock().unwrap());
        assert_eq!(heard.len(), 1, "what it asked in turn is a part of it");
        assert_eq!((&heard[0].work, heard[0].fuel), (&work, queried.fuel));
        assert!(!heard[0].ran_out && !heard[0].spent.is_zero());

        let (answer, cost, _) = source
            .watch(Layer::Confirmed, TIME, origin(), "probe", request)
            .await
            .unwrap();
        assert!(answer.is_ok());
        assert_eq!((&cost.work, cost.fuel), (&work, queried.fuel));
        assert!(told.0.lock().unwrap().is_empty());
    });
}

#[test]
fn a_client_s_query_burns_the_node_s_query_fuel_and_a_program_s_read_or_a_frame_never_does() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut genesis = standard();
        genesis
            .programs
            .push(founding("other", PROBE, script(Vec::new())));
        let mut host = found(context, "net", dir.path(), genesis).await;
        let env = queried(&host, vec![Step::Env]).await;
        let grown = queried(&host, vec![Step::Grow(16)]).await;
        assert_eq!(answers(&env.answer.unwrap()).len(), 1);
        assert!(answers(&grown.answer.unwrap()).is_empty());
        assert!(
            env.fuel > 0 && grown.fuel > env.fuel,
            "env {} grown {}",
            env.fuel,
            grown.fuel
        );
        assert_eq!(queried(&host, vec![Step::Grow(16)]).await.fuel, grown.fuel);
        let cap = env.fuel + (grown.fuel - env.fuel) / 2;
        host.meter_queries(Some(cap));
        let starved = queried(&host, vec![Step::Grow(16)]).await;
        assert_eq!(starved.answer, Err(spent()));
        assert!(starved.ran_out);
        let read = host
            .source()
            .read_for_program(
                &blob::Stage::default(),
                Layer::Confirmed,
                TIME,
                Origin::Program("other".into()),
                "probe",
                script(vec![Step::Grow(16)]),
            )
            .await
            .unwrap();
        assert!(
            !read.ran_out && read.fuel > cap,
            "read {} cap {cap}",
            read.fuel
        );
        assert!(answers(&read.answer.unwrap()).is_empty());
        let spin = HostOp::Query {
            program: "other".into(),
            request: script(vec![Step::Spin]),
        };
        let nested = queried(&host, vec![op(spin)]).await;
        assert_eq!(nested.answer, Err(spent()));
        assert!(nested.ran_out);
        let still = queried(&host, vec![Step::Env]).await;
        assert!(!still.ran_out);
        assert_eq!(answers(&still.answer.unwrap()).len(), 1);
        let applied = host
            .apply(block(
                1,
                vec![submit("probe", script(vec![Step::Grow(16)]))],
            ))
            .await
            .unwrap();
        assert!(replies(&applied.submissions[0]).is_empty());
    });
}

#[test]
fn the_most_a_run_held_is_told_by_its_own_program_whatever_the_run_was_for() {
    const PAGE: u64 = 64 << 10;
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut genesis = standard();
        for program in ["asked", "read", "framed", "nested"] {
            let probe = founding(program, PROBE, script(Vec::new()));
            genesis.programs.push(probe);
        }
        let mut host = found(context, "net", dir.path(), genesis).await;
        let founded = host.source().most_held();
        let grows = |pages: u32| script(vec![Step::Grow(pages)]);
        for pages in [16, 1] {
            let asker = Origin::External(SIGNER.to_vec());
            let source = host.source();
            let query = source.queried(Layer::Confirmed, TIME, asker, "asked", grows(pages));
            assert!(query.await.unwrap().answer.is_ok());
        }
        let read = host
            .source()
            .read_for_program(
                &blob::Stage::default(),
                Layer::Confirmed,
                TIME,
                Origin::Program("asked".into()),
                "read",
                grows(32),
            )
            .await
            .unwrap();
        assert!(read.answer.is_ok());
        let asks_another = op(HostOp::Query {
            program: "nested".into(),
            request: grows(64),
        });
        let frame = submit("framed", script(vec![Step::Grow(48), asks_another]));
        host.apply(block(1, vec![frame])).await.unwrap();
        let most = host.source().most_held();
        for (program, pages) in [("asked", 16), ("read", 32), ("framed", 48), ("nested", 64)] {
            let grown = (most[program] - founded[program]) / PAGE;
            assert!((pages..pages + 2).contains(&grown), "{program}: {grown}");
        }
        let taken = host.snapshot().unwrap();
        assert_eq!(taken.source().most_held(), most);
    });
}

#[test]
fn a_query_pays_for_each_row_it_scans_and_each_piece_of_a_blob_it_reads() {
    const ROWS: u64 = 100;
    const TAIL: u64 = 4;
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let body = vec![b'b'; blob::FRAME_BYTES as usize + TAIL as usize];
        let id = blob::id_of(HashKind::Sha256, &blob::frame("page", &body).unwrap()).unwrap();
        let mut steps: Vec<Step> = (0..ROWS).map(|row| set(&row.to_be_bytes(), b"v")).collect();
        steps.push(op(HostOp::BlobPutAlone {
            hash: HashKind::Sha256,
            kind: "page".into(),
            body,
        }));
        let applied = host
            .apply(block(1, vec![submit("probe", script(steps))]))
            .await
            .unwrap();
        output(&applied.submissions[0]);
        let scan = |lo: u64| op(HostOp::Scan(Scan::range(lo.to_be_bytes().to_vec(), None)));
        let none = queried(&host, vec![scan(ROWS)]).await.fuel;
        let all = queried(&host, vec![scan(0)]).await.fuel;
        let row = runtime::price::scanned(&0u64.to_be_bytes(), b"v");
        assert!(all - none >= ROWS * row, "{all} {none}");
        let read = |offset| op(HostOp::BlobRead { id, offset, len: 4 });
        let full = runtime::price::BLOB_FRAME_READ;
        let tail = runtime::price::decoded(1, TAIL, blob::FRAME_BYTES);
        assert!(tail < full / 10, "{tail}");
        let nothing = queried(&host, Vec::new()).await.fuel;
        for (offset, piece) in [(0, full), (blob::FRAME_BYTES, tail)] {
            let once = queried(&host, vec![read(offset)]).await.fuel;
            let twice = queried(&host, vec![read(offset), read(offset)]).await.fuel;
            let cost = once - nothing;
            assert!((piece..piece + tail).contains(&cost), "{cost} {piece}");
            assert!(twice - once < tail, "{twice} {once}");
        }
        host.meter_queries(Some(all - row));
        let cut = queried(&host, vec![scan(0)]).await;
        assert_eq!(cut.answer, Err(spent()));
    });
}

#[test]
fn a_page_of_a_long_history_is_read_within_the_limits_a_network_founds_with() {
    const PAGE: usize = 1_024;
    const COMMIT_BYTES: usize = 1_400;
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let commits: Vec<Vec<u8>> = (0..PAGE)
            .map(|n| format!("{n:0COMMIT_BYTES$}").into_bytes())
            .collect();
        let puts = commits.iter().map(|body| {
            op(HostOp::BlobPutAlone {
                hash: HashKind::Sha1,
                kind: "commit".into(),
                body: body.clone(),
            })
        });
        let pushed = submit("probe", script(puts.collect()));
        let applied = host.apply(block(1, vec![pushed])).await.unwrap();
        output(&applied.submissions[0]);
        let ids: Vec<BlobId> = commits
            .iter()
            .map(|body| {
                let framed = blob::frame("commit", body).unwrap();
                blob::id_of(HashKind::Sha1, &framed).unwrap()
            })
            .collect();
        let read = || -> Vec<Step> {
            ids.iter()
                .flat_map(|id| [op(HostOp::BlobStat(*id)), op(HostOp::BlobGet(*id))])
                .collect()
        };
        let cloned = queried(&host, read()).await;
        assert_eq!(answers(&cloned.answer.unwrap()).len(), 2 * PAGE);
        let pushed = submit("probe", script(read()));
        let applied = host.apply(block(2, vec![pushed])).await.unwrap();
        assert_eq!(replies(&applied.submissions[0]).len(), 2 * PAGE);
    });
}

#[test]
fn frames_a_block_has_no_room_for_are_not_begun_and_run_whole_in_a_later_one() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), "net", dir.path(), tight()).await;
        let writes = |key: &[u8]| submit("probe", script(vec![set(key, b"v")]));
        let mut waiting = vec![writes(b"a"), writes(b"b"), writes(b"c")];
        for (height, key) in [(1, b"a"), (2, b"b"), (3, b"c")] {
            let applied = host.apply(block(height, waiting.clone())).await.unwrap();
            assert_eq!(applied.submissions.len(), 1);
            output(&applied.submissions[0]);
            assert_eq!(applied.unbegun, (1..waiting.len()).collect::<Vec<_>>());
            assert_eq!(stored(&host, "probe", key), Some(b"v".to_vec()));
            waiting.remove(0);
        }
        restart(context.child("restart"), dir.path(), host).await;
    });
}

#[test]
fn a_query_runs_in_the_block_after_its_program_s_code_is_set() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let code = blob::id_of(HashKind::Sha1, &blob::frame("program", PROBE).unwrap()).unwrap();
        let put = op(HostOp::BlobPutAlone {
            hash: HashKind::Sha1,
            kind: "program".into(),
            body: PROBE.to_vec(),
        });
        host.apply(block(
            1,
            vec![
                submit("probe", script(vec![put])),
                submit("programs", change("fresh", code, script(Vec::new()))),
            ],
        ))
        .await
        .unwrap();
        host.apply(block(2, Vec::new())).await.unwrap();
        assert_eq!(host.programs().unwrap()["fresh"], code);
        let snapshot = host.snapshot().unwrap();
        for layer in [Layer::Confirmed, Layer::Preconfirmed] {
            let queried = snapshot
                .source()
                .queried(
                    layer,
                    TIME,
                    Origin::External(SIGNER.to_vec()),
                    "fresh",
                    script(vec![Step::Env]),
                )
                .await
                .unwrap();
            assert_eq!(answers(&queried.answer.unwrap()).len(), 1, "{layer:?}");
        }
    });
}

#[test]
fn fuel_is_a_network_parameter() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut metered = standard();
        metered.limits = Some(Limits {
            fuel: 10,
            ..Limits::default()
        });
        let Err(Error::Genesis { program, refusal }) = Host::found(
            context.child("starved"),
            "starved",
            dir.path(),
            block_id(0),
            metered,
        )
        .await
        else {
            panic!("founding ran a program on ten fuel");
        };
        assert_eq!(program, "programs");
        assert_eq!(refusal.reason, reason::TRAP);

        let dir = fixture_wasm::home();
        let limits = Some(Limits {
            fuel: 50_000_000,
            memory_bytes: 64 << 20,
            ..Limits::default()
        });
        let mut roomy = standard();
        roomy.limits = limits;
        let mut host = found(context.child("roomy"), "roomy", dir.path(), roomy).await;
        assert_eq!(
            host.view(Layer::Confirmed).get(NETWORK, b"bounds").unwrap(),
            Some(abi::encode(&limits))
        );
        let applied = host
            .apply(block(
                1,
                vec![
                    submit("probe", script(vec![Step::Env])),
                    submit("probe", script(vec![Step::Spin])),
                    submit("probe", script(vec![Step::Grow(2048)])),
                ],
            ))
            .await
            .unwrap();
        assert_eq!(replies(&applied.submissions[0]).len(), 1);
        assert_eq!(rejected(&applied.submissions[1]).reason, reason::TRAP);
        assert_eq!(rejected(&applied.submissions[2]).reason, reason::TRAP);
    });
}

#[test]
fn a_joiner_adopts_synced_commitments_and_installs_the_blobs_it_lacks() {
    deterministic::Runner::default().start(|context| async move {
        let upstream_dir = fixture_wasm::home();
        let mut upstream = found(
            context.child("upstream"),
            "up",
            upstream_dir.path(),
            standard(),
        )
        .await;
        upstream
            .apply(block(
                1,
                vec![submit(
                    "probe",
                    script(vec![
                        set(b"k", b"v"),
                        op(HostOp::BlobPutAlone {
                            hash: HashKind::Sha256,
                            kind: "page".into(),
                            body: b"body".to_vec(),
                        }),
                    ]),
                )],
            ))
            .await
            .unwrap();
        let height = upstream.height().unwrap();
        let root = upstream.root().unwrap();
        let programs = upstream.programs().unwrap();
        let mut framed = BTreeMap::new();
        for entry in upstream
            .view(Layer::Confirmed)
            .scan(BLOBS, &Scan::prefix(b""))
            .unwrap()
        {
            let id: BlobId = abi::decode(&entry.key).unwrap();
            framed.insert(id, upstream.blob(&id, TIME).await.unwrap().unwrap());
        }
        assert_eq!(framed.len(), 10);
        let targets: BTreeMap<String, SyncTarget> = upstream
            .store()
            .programs()
            .map(|name| {
                let target = upstream.store().commitment(name).unwrap().target().unwrap();
                (name.clone(), target)
            })
            .collect();
        let (_, commitments) = upstream.into_store().into_parts();

        let mut synced = BTreeMap::new();
        for (name, commitment) in commitments {
            let target = targets[&name].clone();
            let source = commitment.serving();
            let commitment = Commitment::sync_from(
                context
                    .child("sync")
                    .with_attribute("program", name.as_str()),
                &commitment_name("join", &name),
                target,
                source,
            )
            .await
            .unwrap();
            synced.insert(name, commitment);
        }

        let joiner_dir = fixture_wasm::home();
        let mut joiner = Host::adopt_from(
            context.child("joiner"),
            "join",
            joiner_dir.path(),
            height,
            synced,
            &mut state::Adoption::default(),
        )
        .await
        .unwrap();
        assert_eq!(joiner.height().unwrap(), height);
        assert_eq!(joiner.root().unwrap(), root);
        assert_eq!(joiner.programs().unwrap(), programs);
        let reaches = joiner.blobs().retention().hold_until(0, 100).unwrap();
        assert_eq!(reaches, height, "earlier blocks' blobs never were here");
        let mut missing = joiner.missing_blobs().unwrap();
        missing.sort();
        let mut wanted: Vec<BlobId> = framed.keys().copied().collect();
        wanted.sort();
        assert_eq!(missing, wanted);
        let mut paged = Vec::new();
        let mut after = None;
        let mut pages = 0;
        loop {
            let (lacking, next) = joiner.source().missing_among(after, 1).unwrap();
            paged.extend(lacking);
            pages += 1;
            if next.is_none() {
                break;
            }
            after = next;
        }
        assert!(pages > 1, "one named blob a page");
        assert_eq!(paged, wanted);
        assert!(matches!(
            joiner.apply(block(2, Vec::new())).await,
            Err(Error::BlobUnavailable(_))
        ));
        assert!(matches!(
            joiner
                .query(Layer::Confirmed, TIME, Origin::System, "probe", Vec::new())
                .await,
            Err(Error::BlobUnavailable(_))
        ));

        let page = blob::id_of(HashKind::Sha256, &blob::frame("page", b"body").unwrap()).unwrap();
        let coming = joiner.coming_code().unwrap();
        assert!(matches!(
            coming.write(&page, b"page 4\0nope"),
            Err(Error::Blobs(blob::Error::Misnamed(_)))
        ));
        for (id, bytes) in &framed {
            coming.write(id, bytes).unwrap();
        }
        assert!(joiner.missing_blobs().unwrap().is_empty());
        let applied = joiner
            .apply(block(
                2,
                vec![submit(
                    "probe",
                    script(vec![get(b"k"), op(HostOp::BlobStat(page))]),
                )],
            ))
            .await
            .unwrap();
        assert_eq!(
            replies(&applied.submissions[0]),
            vec![
                Reply::Host(HostReply::Value(Some(b"v".to_vec()))),
                Reply::Host(HostReply::BlobHeader(Some(BlobHeader {
                    kind: "page".into(),
                    len: 4
                }))),
            ]
        );
    });
}

#[test]
fn a_block_runs_a_frame_once_and_a_rejected_run_spends_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let first = || submit("probe", script(vec![set(b"k", b"first")]));
        let fails = || submit("probe", script(vec![Step::Fail("no".into())]));
        let applied = host
            .apply(block(
                1,
                vec![
                    first(),
                    first(),
                    fails(),
                    fails(),
                    submit("probe", script(vec![set(b"k", b"second")])),
                ],
            ))
            .await
            .unwrap();
        assert_eq!(
            replies(&applied.submissions[0]),
            vec![Reply::Host(HostReply::Done)]
        );
        assert_eq!(rejected(&applied.submissions[1]).reason, reason::DUPLICATE);
        assert_eq!(rejected(&applied.submissions[2]).reason, "probe");
        assert_eq!(rejected(&applied.submissions[3]).reason, reason::DUPLICATE);
        assert_eq!(
            replies(&applied.submissions[4]),
            vec![Reply::Host(HostReply::Done)]
        );
        assert_eq!(stored(&host, "probe", b"k"), Some(b"second".to_vec()));

        let applied = host
            .apply(block(
                2,
                vec![
                    first(),
                    anchored(1, first()),
                    Submission {
                        salt: Some(1),
                        ..first()
                    },
                ],
            ))
            .await
            .unwrap();
        assert_eq!(rejected(&applied.submissions[0]).reason, reason::DUPLICATE);
        assert_eq!(
            replies(&applied.submissions[1]),
            vec![Reply::Host(HostReply::Done)]
        );
        assert_eq!(
            replies(&applied.submissions[2]),
            vec![Reply::Host(HostReply::Done)]
        );
        assert_eq!(stored(&host, "probe", b"k"), Some(b"first".to_vec()));
        assert_eq!(
            host.fresh(&first()).unwrap().unwrap_err().reason,
            reason::DUPLICATE
        );

        let fresh = || anchored(2, fails());
        let receipts = host
            .snapshot()
            .unwrap()
            .preconfirm(
                TIME,
                held(vec![
                    fresh(),
                    fresh(),
                    anchored(2, submit("probe", script(Vec::new()))),
                ]),
            )
            .await
            .unwrap();
        assert_eq!(rejected(&receipts[0].receipt).reason, "probe");
        assert_eq!(rejected(&receipts[1].receipt).reason, reason::DUPLICATE);
        assert!(matches!(
            receipts[2].receipt.outcome,
            Outcome::Applied { .. }
        ));
        assert_eq!(host.fresh(&fresh()).unwrap(), Ok(()));
    });
}

#[test]
fn a_frame_runs_only_while_its_anchor_is_one_of_the_recent_blocks() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let write = |key: &[u8]| submit("probe", script(vec![set(key, b"v")]));
        let forged = Submission {
            anchor: Tip {
                height: 0,
                id: block_id(9),
            },
            ..write(b"forged")
        };
        let applied = host
            .apply(block(
                1,
                vec![anchored(1, write(b"ahead")), forged, write(b"last")],
            ))
            .await
            .unwrap();
        assert_eq!(rejected(&applied.submissions[0]).reason, reason::ANCHOR);
        assert_eq!(rejected(&applied.submissions[1]).reason, reason::ANCHOR);
        assert_eq!(
            replies(&applied.submissions[2]),
            vec![Reply::Host(HostReply::Done)]
        );

        for height in 2..ANCHOR_WINDOW {
            host.apply(block(height, Vec::new())).await.unwrap();
        }
        assert_eq!(
            host.fresh(&write(b"last")).unwrap().unwrap_err().reason,
            reason::DUPLICATE
        );
        let applied = host
            .apply(block(ANCHOR_WINDOW, vec![write(b"oldest")]))
            .await
            .unwrap();
        assert_eq!(
            replies(&applied.submissions[0]),
            vec![Reply::Host(HostReply::Done)]
        );
        let view = host.view(Layer::Confirmed);
        assert_eq!(view.get(RECENT, &0u64.to_be_bytes()).unwrap(), None);
        assert_eq!(
            view.scan(SPENT, &Scan::prefix(0u64.to_be_bytes())).unwrap(),
            Vec::new()
        );
        assert_eq!(
            view.scan(RECENT, &Scan::prefix(b"")).unwrap().len() as u64,
            ANCHOR_WINDOW
        );

        let applied = host
            .apply(block(
                ANCHOR_WINDOW + 1,
                vec![write(b"late"), anchored(1, write(b"late"))],
            ))
            .await
            .unwrap();
        assert_eq!(rejected(&applied.submissions[0]).reason, reason::ANCHOR);
        assert_eq!(
            replies(&applied.submissions[1]),
            vec![Reply::Host(HostReply::Done)]
        );
        assert_eq!(stored(&host, "probe", b"late"), Some(b"v".to_vec()));
        assert_eq!(stored(&host, "probe", b"ahead"), None);
        assert_eq!(stored(&host, "probe", b"forged"), None);
    });
}

/// A dropped program's keys leave storage with its commitment: admitted
/// again under the same id it reads nothing, as a node that synced the
/// empty commitment would.
#[test]
fn a_program_admitted_again_under_its_id_starts_empty() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), "net", dir.path(), standard()).await;
        let probe = host.programs().unwrap()["probe"];
        let set = op(HostOp::Set {
            key: b"k".to_vec(),
            value: b"v".to_vec(),
        });
        host.apply(block(
            1,
            vec![submit("programs", change("echo", probe, script(vec![set])))],
        ))
        .await
        .unwrap();
        host.apply(block(2, Vec::new())).await.unwrap();
        assert_eq!(
            host.view(Layer::Confirmed).get("echo", b"k").unwrap(),
            Some(b"v".to_vec())
        );
        host.apply(block(
            3,
            vec![submit(
                "programs",
                abi::encode(&Change::Remove("echo".into())),
            )],
        ))
        .await
        .unwrap();
        host.apply(block(4, Vec::new())).await.unwrap();
        assert!(host.store().commitment("echo").is_none());
        assert_eq!(host.view(Layer::Confirmed).get("echo", b"k").unwrap(), None);
        let mut host = restart(context.child("restart"), dir.path(), host).await;
        host.apply(block(
            5,
            vec![submit(
                "programs",
                change("echo", probe, script(Vec::new())),
            )],
        ))
        .await
        .unwrap();
        host.apply(block(6, Vec::new())).await.unwrap();
        assert_eq!(host.view(Layer::Confirmed).get("echo", b"k").unwrap(), None);
        let entries = host
            .store()
            .commitment("echo")
            .unwrap()
            .entries()
            .await
            .unwrap();
        assert!(entries.is_empty());
    });
}

#[test]
fn a_block_that_drops_a_program_and_tears_leaves_it_nothing_once_reopened() {
    let dir = fixture_wasm::home();
    let runner = deterministic::Runner::default();
    let (probe, checkpoint) = runner.start_and_recover(|context| {
        let dir = &dir;
        async move {
            let mut host = found(context.child("found"), "net", dir.path(), standard()).await;
            let probe = host.programs().unwrap()["probe"];
            let set = op(HostOp::Set {
                key: b"k".to_vec(),
                value: b"v".to_vec(),
            });
            host.apply(block(
                1,
                vec![submit("programs", change("echo", probe, script(vec![set])))],
            ))
            .await
            .unwrap();
            host.apply(block(2, Vec::new())).await.unwrap();
            assert_eq!(stored(&host, "echo", b"k"), Some(b"v".to_vec()));
            host.apply(block(
                3,
                vec![submit(
                    "programs",
                    abi::encode(&Change::Remove("echo".into())),
                )],
            ))
            .await
            .unwrap();
            assert!(host.store().commitment("echo").is_some());
            *context.storage_fault_config().write() =
                deterministic::FaultConfig::default().sync(probability!(1.0));
            let torn = host.apply(block(4, Vec::new())).await;
            assert!(torn.is_err(), "the drop's block applied whole");
            assert!(host.store().commitment("echo").is_some());
            probe
        }
    });
    deterministic::Runner::from(checkpoint).start(|context| async move {
        *context.storage_fault_config().write() = deterministic::FaultConfig::default();
        let mut host = Host::open(context.child("reopened"), "net", dir.path(), TIME)
            .await
            .unwrap();
        assert_eq!(host.store().height().unwrap(), Some(4));
        assert!(!host.programs().unwrap().contains_key("echo"));
        assert!(host.store().commitment("echo").is_none());
        let left = host
            .store()
            .storage()
            .iter("echo", b"", None, false)
            .unwrap()
            .count();
        assert_eq!(left, 0, "the dropped program's keys left storage");
        host.apply(block(
            5,
            vec![submit(
                "programs",
                change("echo", probe, script(Vec::new())),
            )],
        ))
        .await
        .unwrap();
        host.apply(block(6, Vec::new())).await.unwrap();
        assert_eq!(stored(&host, "echo", b"k"), None);
        let entries = host
            .store()
            .commitment("echo")
            .unwrap()
            .entries()
            .await
            .unwrap();
        assert!(entries.is_empty());
    });
}

#[test]
fn an_epoch_seats_every_member_the_validators_program_answers() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founding = Genesis {
            validators: vec![member(&node_key(1), "v1:1")],
            member_cap: 2,
            ..standard()
        };
        let mut host = found(context, "net", dir.path(), founding).await;
        let (v2, r3) = (node_key(2), node_key(3));
        let past_the_founding_cap = vec![enroll(&v2, "v2:2"), enroll(&r3, "r3:3"), promote(&v2)];
        host.apply(block(1, past_the_founding_cap)).await.unwrap();
        for height in 2..EPOCH_LENGTH {
            host.apply(block(height, Vec::new())).await.unwrap();
        }
        assert_eq!(host.epoch_members(1).unwrap().unwrap().len(), 3);
    });
}

fn settings(voted: &[(&str, Vec<u8>)]) -> Submission {
    let named: BTreeMap<String, Vec<u8>> = voted
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();
    let motion = fixture_valset::Motion::Write {
        rows: vec![(fixture_valset::SETTINGS.to_vec(), abi::encode(&named))],
    };
    submit("valset", abi::encode(&fixture_valset::Op::Vote(motion)))
}

fn millis(host: &Host<Ctx>) -> u64 {
    host.block_time_ms().unwrap().unwrap().get()
}

#[test]
fn a_voted_block_time_is_in_force_once_its_epoch_closes_and_after_a_restart() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut founding = standard();
        founding.block_time_ms = std::num::NonZeroU64::new(1_000).unwrap();
        let mut host = found(context.child("found"), "net", dir.path(), founding).await;
        assert_eq!(millis(&host), 1_000);
        let vote = settings(&[(validators::BLOCK_TIME_MS, abi::encode(&250u64))]);
        host.apply(block(1, vec![vote])).await.unwrap();
        host.apply(block(2, Vec::new())).await.unwrap();
        assert_eq!(millis(&host), 1_000);
        assert_eq!(host.source().paced_since().unwrap(), 0);
        for height in 3..=2 * EPOCH_LENGTH {
            host.apply(block(height, Vec::new())).await.unwrap();
            assert_eq!(millis(&host), 250);
        }
        let host = restart(context.child("restart"), dir.path(), host).await;
        assert_eq!(millis(&host), 250);
        assert_eq!(
            host.source().paced_since().unwrap(),
            EPOCH_LENGTH,
            "the block the pace began at, which the epoch closed since then does not move"
        );
    });
}

#[test]
fn a_block_time_the_kernel_cannot_read_leaves_the_one_in_force() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let before = millis(&host);
        let unread = settings(&[
            ("a_later_setting", vec![9; 40]),
            (validators::BLOCK_TIME_MS, abi::encode(&0u64)),
        ]);
        host.apply(block(1, vec![unread])).await.unwrap();
        for height in 2..EPOCH_LENGTH {
            host.apply(block(height, Vec::new())).await.unwrap();
        }
        assert_eq!(millis(&host), before);
        let known = settings(&[
            ("a_later_setting", vec![9; 40]),
            (validators::BLOCK_TIME_MS, abi::encode(&30u64)),
        ]);
        host.apply(block(EPOCH_LENGTH, vec![known])).await.unwrap();
        for height in EPOCH_LENGTH + 1..2 * EPOCH_LENGTH {
            host.apply(block(height, Vec::new())).await.unwrap();
        }
        assert_eq!(millis(&host), 30);
    });
}

#[test]
fn an_epoch_seating_more_members_than_a_message_carries_keeps_the_seats_before_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let alone = vec![member(&node_key(1), "v1:1")];
        let founding = Genesis {
            validators: alone.clone(),
            ..standard()
        };
        let mut host = found(context, "net", dir.path(), founding).await;
        let one_too_many = (0..validators::MAX_MEMBERS)
            .map(|n| enroll(&n.to_be_bytes(), &format!("m{n}:1")))
            .collect();
        host.apply(block(1, one_too_many)).await.unwrap();
        for height in 2..EPOCH_LENGTH {
            host.apply(block(height, Vec::new())).await.unwrap();
        }
        assert_eq!(host.epoch_members(1).unwrap(), Some(alone));
    });
}

fn limits_of(host: &Host<Ctx>) -> Option<Limits> {
    let row = host.view(Layer::Confirmed).get(NETWORK, b"bounds").unwrap();
    row.and_then(|row| abi::decode(&row).unwrap())
}

#[test]
fn a_vote_on_the_limits_holds_from_the_next_epoch_on_and_after_a_restart() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), "net", dir.path(), standard()).await;
        let tight = Some(Limits {
            memory_bytes: Limits::LEAST.memory_bytes,
            ..Limits::default()
        });
        let votes = [(1, tight), (EPOCH_LENGTH, None)];
        let mut fits = Vec::new();
        for height in 1..=2 * EPOCH_LENGTH {
            let opened = votes
                .iter()
                .find(|(at, _)| at / EPOCH_LENGTH + 1 == height / EPOCH_LENGTH);
            if let (Some((_, voted)), true) = (opened, height.is_multiple_of(EPOCH_LENGTH)) {
                let label = if voted.is_some() {
                    "limited"
                } else {
                    "unlimited"
                };
                host = restart(context.child(label), dir.path(), host).await;
                assert_eq!(limits_of(&host), *voted);
            }
            let cast = votes.iter().filter(|(at, _)| *at == height);
            let mut frames: Vec<Submission> = cast
                .map(|(_, voted)| settings(&[(validators::LIMITS, abi::encode(voted))]))
                .collect();
            frames.push(Submission {
                salt: Some(height),
                ..submit("probe", script(vec![Step::Grow(1_024)]))
            });
            let applied = host.apply(block(height, frames)).await.unwrap();
            let grown = &applied.submissions.last().unwrap().outcome;
            fits.push(matches!(grown, Outcome::Applied { .. }));
        }
        assert_eq!(fits, [true, true, true, false, false, false, false, true]);
    });
}

#[test]
fn a_network_founded_without_limits_runs_what_the_default_ones_refuse() {
    deterministic::Runner::default().start(|context| async move {
        for (limits, label) in [(Some(Limits::default()), "limited"), (None, "unlimited")] {
            let dir = fixture_wasm::home();
            let genesis = Genesis {
                limits,
                ..standard()
            };
            let mut host = found(context.child(label), label, dir.path(), genesis).await;
            let past = Limits::default().memory_bytes / (64 << 10);
            let grow = submit("probe", script(vec![Step::Grow(past as u32)]));
            let applied = host.apply(block(1, vec![grow])).await.unwrap();
            let fits = matches!(applied.submissions[0].outcome, Outcome::Applied { .. });
            assert_eq!((fits, limits_of(&host)), (limits.is_none(), limits));
            let told = BTreeMap::from([
                (validators::LIMITS.to_owned(), abi::encode(&limits)),
                (
                    validators::BLOCK_TIME_MS.to_owned(),
                    abi::encode(&standard().block_time_ms),
                ),
            ]);
            let view = host.view(Layer::Confirmed);
            let kept = view.get("valset", fixture_valset::SETTINGS).unwrap();
            assert_eq!(kept, Some(abi::encode(&told)));
        }
    });
}

#[test]
fn a_setting_the_kernel_does_not_know_or_cannot_run_a_vote_on_leaves_the_rest_in_force() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let founded = Some(Limits::default());
        let short = Some(Limits {
            fuel: Limits::LEAST.fuel - 1,
            ..Limits::default()
        });
        let voted = Some(Limits::LEAST);
        let votes = [
            (vec![9; 3], founded),
            (abi::encode(&short), founded),
            (abi::encode(&voted), voted),
        ];
        for (epoch, (limits, in_force)) in (0..).zip(votes) {
            let first = epoch * EPOCH_LENGTH;
            let cast = settings(&[
                ("a_later_setting", vec![9; 40]),
                (validators::LIMITS, limits),
            ]);
            for height in first.max(1)..first + EPOCH_LENGTH {
                let votes_here = height == first.max(1);
                let frames = votes_here.then(|| cast.clone()).into_iter().collect();
                host.apply(block(height, frames)).await.unwrap();
            }
            assert_eq!(limits_of(&host), in_force, "voted in epoch {epoch}");
        }
    });
}

fn hooked(genesis: Genesis, hooks: &[&str]) -> Genesis {
    Genesis {
        hooks: hooks.iter().map(|hook| (*hook).to_owned()).collect(),
        ..genesis
    }
}

fn hook_runs(genesis: Genesis, steps: Vec<Step>) -> Genesis {
    let mut genesis = genesis;
    let probe = genesis
        .programs
        .iter_mut()
        .find(|founding| founding.program == "probe")
        .expect("the probe is founded");
    probe.params = script(vec![set(fixture_probe::HOOK, &script(steps))]);
    genesis
}

fn probe_code(mut genesis: Genesis, code: &[u8]) -> Genesis {
    let probe = genesis
        .programs
        .iter_mut()
        .find(|founding| founding.program == "probe")
        .expect("the probe is founded");
    probe.code = code.to_vec();
    genesis
}

fn peek(height: u64, position: u32) -> Submission {
    submit(
        "probe",
        script(vec![get(&fixture_probe::seen(height, position))]),
    )
}

fn peeked(record: Option<&hook::Record>) -> Vec<Reply> {
    vec![Reply::Host(HostReply::Value(record.map(abi::encode)))]
}

fn told(host: &Host<Ctx>, height: u64, position: u32) -> Option<hook::Record> {
    stored(host, "probe", &fixture_probe::seen(height, position))
        .map(|bytes| abi::decode(&bytes).unwrap())
}

fn hook_change(change: Change) -> Submission {
    submit("programs", abi::encode(&change))
}

fn told_of(target: &str, signer: &[u8], account: Option<u64>, applied: bool) -> hook::Record {
    hook::Record {
        height: 1,
        position: 0,
        signer: signer.to_vec(),
        account,
        target: target.to_owned(),
        applied,
    }
}

#[test]
fn a_hook_is_told_of_every_carried_frame_after_it_runs_and_changes_none() {
    deterministic::Runner::default().start(|context| async move {
        let frames = || {
            let first = submit("ping", abi::encode(&note(b"one")));
            vec![
                first.clone(),
                submit("ping", abi::encode(&fail(false))),
                first,
                Submission {
                    signer: b"nobody".to_vec(),
                    ..submit("ping", abi::encode(&note(b"two")))
                },
            ]
        };
        let plain_dir = fixture_wasm::home();
        let mut plain = found(
            context.child("plain"),
            "plain",
            plain_dir.path(),
            standard(),
        )
        .await;
        let unhooked = plain.apply(block(1, frames())).await.unwrap();

        let dir = fixture_wasm::home();
        let mut host = found(
            context.child("hooked"),
            "net",
            dir.path(),
            hooked(standard(), &["probe"]),
        )
        .await;
        let mut speculative = host.snapshot().unwrap();
        speculative.preconfirm(TIME, held(frames())).await.unwrap();
        let preconfirmed = speculative
            .source()
            .view(Layer::Preconfirmed)
            .get("probe", &fixture_probe::seen(1, 0))
            .unwrap();
        drop(speculative);
        assert_eq!(preconfirmed, None, "a preconfirmed frame is told nothing");
        let applied = host.apply(block(1, frames())).await.unwrap();
        assert_eq!(applied.submissions, unhooked.submissions);
        let records = vec![
            told_of("ping", SIGNER, Some(ACCOUNT), true),
            hook::Record {
                position: 1,
                ..told_of("ping", SIGNER, Some(ACCOUNT), false)
            },
            hook::Record {
                position: 3,
                ..told_of("ping", b"nobody", None, true)
            },
        ];
        assert_eq!(
            unhooked.records, records,
            "a block returns its records unhooked too"
        );
        assert_eq!(applied.records, records);
        assert_eq!(
            stored(&host, "ping", b"got/ping/0"),
            stored(&plain, "ping", b"got/ping/0")
        );
        assert_eq!(
            told(&host, 1, 0),
            Some(told_of("ping", SIGNER, Some(ACCOUNT), true))
        );
        assert_eq!(
            told(&host, 1, 1),
            Some(hook::Record {
                position: 1,
                ..told_of("ping", SIGNER, Some(ACCOUNT), false)
            })
        );
        assert_eq!(told(&host, 1, 2), None, "a frame carried already");
        assert_eq!(
            told(&host, 1, 3),
            Some(hook::Record {
                position: 3,
                ..told_of("ping", b"nobody", None, true)
            })
        );
        let host = restart(context.child("restart"), dir.path(), host).await;
        assert!(told(&host, 1, 0).is_some());
    });
}

#[test]
fn a_hook_that_fails_keeps_none_of_its_writes_and_the_block_goes_on() {
    let emit = HostOp::Emit(Message {
        target: "pong".into(),
        payload: abi::encode(&note(b"from a hook")),
        reply: false,
        acting: None,
    });
    let runs = || -> [(Vec<Step>, Option<&'static [u8]>); 4] {
        [
            (vec![set(b"k", b"v")], Some(b"v")),
            (vec![set(b"k", b"v"), Step::Fail("no".into())], None),
            (vec![set(b"k", b"v"), Step::Spin], None),
            (vec![set(b"k", b"v"), op(emit.clone())], None),
        ]
    };
    let each = [PROBE, PROBE_BATCH]
        .into_iter()
        .flat_map(|code| runs().into_iter().map(move |run| (code, run)));
    for (code, (steps, kept)) in each {
        deterministic::Runner::default().start(|context| async move {
            let dir = fixture_wasm::home();
            let genesis = hook_runs(probe_code(hooked(metered(), &["probe"]), code), steps);
            let mut host = found(context, "net", dir.path(), genesis).await;
            let applied = host
                .apply(block(
                    1,
                    vec![
                        submit("ping", abi::encode(&note(b"one"))),
                        submit("ping", abi::encode(&note(b"two"))),
                    ],
                ))
                .await
                .unwrap();
            assert_eq!(output(&applied.submissions[0]), b"eno");
            assert_eq!(output(&applied.submissions[1]), b"owt");
            assert_eq!(stored(&host, "probe", b"k").as_deref(), kept);
            assert_eq!(told(&host, 1, 1).is_some(), kept.is_some());
            assert_eq!(
                stored(&host, "pong", &fixture_relay::got(&item("probe", 0))),
                None
            );
        });
    }
}

#[test]
fn the_programs_role_hooks_and_unhooks_a_program_from_the_next_block() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let ping = |bytes: &[u8]| submit("ping", abi::encode(&note(bytes)));
        host.apply(block(
            1,
            vec![
                hook_change(Change::Hook("probe".into())),
                hook_change(Change::Hook("ghost".into())),
                ping(b"one"),
            ],
        ))
        .await
        .unwrap();
        assert_eq!(
            told(&host, 1, 2),
            None,
            "hooks are asked before a block's frames"
        );
        host.apply(block(2, vec![ping(b"two")])).await.unwrap();
        assert_eq!(
            told(&host, 2, 0).map(|record| (record.height, record.position)),
            Some((2, 0))
        );
        host.apply(block(3, vec![hook_change(Change::Unhook("probe".into()))]))
            .await
            .unwrap();
        host.apply(block(4, vec![ping(b"four")])).await.unwrap();
        assert_eq!(told(&host, 4, 0), None);
    });
}

#[test]
fn the_kernel_hooks_only_what_the_programs_role_answers() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut silent = hooked(standard(), &["probe"]);
        silent.programs[0].code = RELAY.to_vec();
        let mut host = found(context, "net", dir.path(), silent).await;
        host.apply(block(1, vec![submit("ping", abi::encode(&note(b"one")))]))
            .await
            .unwrap();
        assert_eq!(told(&host, 1, 0), None);
    });
}

#[test]
fn a_hook_that_takes_batches_is_told_once_after_the_frames_with_the_same_records() {
    deterministic::Runner::default().start(|context| async move {
        let frames = || {
            vec![
                submit("ping", abi::encode(&note(b"one"))),
                peek(1, 0),
                submit("ping", abi::encode(&fail(false))),
            ]
        };
        let mut seen = Vec::new();
        let mut rows = Vec::new();
        let mut records = Vec::new();
        for (name, code) in [("frames", PROBE), ("batch", PROBE_BATCH)] {
            let dir = fixture_wasm::home();
            let genesis = probe_code(hooked(standard(), &["probe"]), code);
            let mut host = found(context.child(name), name, dir.path(), genesis).await;
            let applied = host.apply(block(1, frames())).await.unwrap();
            seen.push(replies(&applied.submissions[1]));
            records.push(applied.records);
            rows.push((0..3).map(|at| told(&host, 1, at)).collect::<Vec<_>>());
        }
        let first = told_of("ping", SIGNER, Some(ACCOUNT), true);
        assert_eq!(
            seen[0],
            peeked(Some(&first)),
            "told a frame at a time, a frame reads what the hook wrote for the frames before it"
        );
        assert_eq!(seen[1], peeked(None), "a batch is told after every frame");
        assert_eq!(records[0], records[1]);
        assert_eq!(rows[0], rows[1]);
        assert_eq!(rows[1][0], Some(first));
        assert!(rows[1].iter().all(Option::is_some));
    });
}

#[test]
fn a_refused_batch_is_told_again_a_frame_at_a_time() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let genesis = probe_code(hooked(standard(), &["probe"]), PROBE_BATCH);
        let mut host = found(context, "net", dir.path(), genesis).await;
        let untold = Submission {
            signer: fixture_probe::UNTOLD.to_vec(),
            ..submit("ping", abi::encode(&note(b"two")))
        };
        let applied = host
            .apply(block(
                1,
                vec![
                    submit("ping", abi::encode(&note(b"one"))),
                    untold,
                    submit("ping", abi::encode(&note(b"three"))),
                ],
            ))
            .await
            .unwrap();
        assert_eq!(applied.records.len(), 3);
        assert!(told(&host, 1, 0).is_some());
        assert_eq!(told(&host, 1, 1), None);
        assert!(told(&host, 1, 2).is_some());
    });
}

#[test]
fn a_hook_is_told_a_frame_at_a_time_until_its_code_takes_batches() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let genesis = hooked(standard(), &["probe"]);
        let mut host = found(context, "net", dir.path(), genesis).await;
        let framed = blob::frame("program", PROBE_BATCH).unwrap();
        let code = blob::id_of(HashKind::Sha1, &framed).unwrap();
        let put = op(HostOp::BlobPutAlone {
            hash: HashKind::Sha1,
            kind: "program".into(),
            body: PROBE_BATCH.to_vec(),
        });
        let ping = |bytes: &[u8]| submit("ping", abi::encode(&note(bytes)));
        let applied = host
            .apply(block(
                1,
                vec![
                    ping(b"one"),
                    peek(1, 0),
                    submit("probe", script(vec![put])),
                    submit("programs", change("probe", code, script(Vec::new()))),
                ],
            ))
            .await
            .unwrap();
        let first = told_of("ping", SIGNER, Some(ACCOUNT), true);
        assert_eq!(replies(&applied.submissions[1]), peeked(Some(&first)));
        let applied = host
            .apply(block(2, vec![ping(b"two"), peek(2, 0)]))
            .await
            .unwrap();
        assert_eq!(host.programs().unwrap()["probe"], code);
        assert_eq!(replies(&applied.submissions[1]), peeked(None));
        assert!(told(&host, 2, 0).is_some());
    });
}

#[test]
fn founding_refuses_a_hook_it_does_not_found() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let refused = Host::found(
            context,
            "net",
            dir.path(),
            block_id(0),
            hooked(standard(), &["ghost"]),
        )
        .await
        .err();
        assert!(
            matches!(&refused, Some(Error::Unhooked(program)) if program == "ghost"),
            "{refused:?}"
        );
    });
}

#[test]
fn an_op_reads_the_client_its_frame_names_and_a_query_reads_none() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founded = genesis(vec![founding("probe", PROBE, script(Vec::new()))]);
        let mut host = found(context, "net", dir.path(), founded).await;
        let asked = || script(vec![op(HostOp::Client)]);
        let named = Submission {
            client: Some("ducktape-cli/1".into()),
            ..submit("probe", asked())
        };
        let unnamed = Submission {
            salt: Some(1),
            ..submit("probe", asked())
        };
        let applied = host.apply(block(1, vec![named, unnamed])).await.unwrap();
        assert_eq!(
            replies(&applied.submissions[0]),
            vec![Reply::Host(HostReply::Client(Some(
                "ducktape-cli/1".into()
            )))]
        );
        assert_eq!(
            replies(&applied.submissions[1]),
            vec![Reply::Host(HostReply::Client(None))]
        );
        assert_eq!(
            ask(&host, Layer::Confirmed, "probe", vec![op(HostOp::Client)]).await,
            vec![Reply::Host(HostReply::Client(None))]
        );
    });
}

#[test]
fn a_blob_is_released_once_no_program_that_put_it_holds_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founded = genesis(vec![
            founding("probe", PROBE, script(Vec::new())),
            founding("other", PROBE, script(Vec::new())),
        ]);
        let mut host = found(context, "net", dir.path(), founded).await;
        let run = |program: &str, steps: Vec<Step>, salt: u64| Submission {
            salt: Some(salt),
            ..submit(program, script(steps))
        };
        let row = |host: &Host<Ctx>, id: &BlobId| {
            host.view(Layer::Confirmed)
                .get(BLOBS, &abi::encode(id))
                .unwrap()
        };
        let holders = |host: &Host<Ctx>, id: &BlobId| {
            row(host, id).map(|value| {
                let held: BTreeMap<String, u8> = abi::decode(&value).unwrap();
                assert!(held.values().all(|alone| *alone == 0));
                held.into_keys().collect::<Vec<_>>()
            })
        };
        let id = blob_id("part", b"held twice");
        let put = || put_blob("part", b"held twice");
        let release = |id: BlobId| op(HostOp::BlobRelease(id));

        host.apply(block(1, vec![run("probe", vec![put()], 1)]))
            .await
            .unwrap();
        assert_eq!(holders(&host, &id), Some(vec!["probe".to_owned()]));
        assert!(host.blobs().has(&id).unwrap());

        let applied = host
            .apply(block(2, vec![run("probe", vec![put()], 2)]))
            .await
            .unwrap();
        assert!(!applied.writes.programs.contains_key(BLOBS));

        host.apply(block(3, vec![run("other", vec![put()], 3)]))
            .await
            .unwrap();
        assert_eq!(
            holders(&host, &id),
            Some(vec!["other".to_owned(), "probe".to_owned()])
        );

        host.apply(block(4, vec![run("probe", vec![release(id)], 4)]))
            .await
            .unwrap();
        assert_eq!(holders(&host, &id), Some(vec!["other".to_owned()]));
        assert!(swept(&host).has(&id).unwrap());

        host.apply(block(5, vec![run("other", vec![release(id)], 5)]))
            .await
            .unwrap();
        assert_eq!(row(&host, &id), None);
        assert!(!swept(&host).has(&id).unwrap());
        assert_eq!(host.blob(&id, TIME).await.unwrap(), None);
        assert_eq!(
            ask(&host, Layer::Confirmed, "probe", read_blob(id)).await,
            vec![Reply::Host(HostReply::Blob(None))]
        );

        let code = host.programs().unwrap()["probe"];
        host.apply(block(6, vec![run("probe", vec![release(code)], 6)]))
            .await
            .unwrap();
        assert_eq!(row(&host, &code), Some(Vec::new()));
        assert!(swept(&host).has(&code).unwrap());

        let fleeting = blob_id("part", b"fleeting");
        host.apply(block(
            7,
            vec![run(
                "probe",
                vec![put_blob("part", b"fleeting"), release(fleeting)],
                7,
            )],
        ))
        .await
        .unwrap();
        assert_eq!(row(&host, &fleeting), None);
        assert!(!host.blobs().has(&fleeting).unwrap());

        assert_eq!(
            ask(&host, Layer::Confirmed, "probe", vec![release(code)]).await,
            vec![Reply::Host(HostReply::Refused(Refusal::new(
                reason::UNSUPPORTED,
                "a query does not write"
            )))]
        );

        let framed = blob::frame("part", b"also bundled").unwrap();
        let entry = blobs::Entry::of(&framed).unwrap();
        let bundled = entry.id;
        let bundle = Submission {
            salt: Some(8),
            ..submit("blobs", abi::encode(&blobs::Op::Put { blobs: vec![entry] }))
        };
        let receipt = Submission {
            signer: b"v1".to_vec(),
            ..submit("blobs", abi::encode(&blobs::Op::Receipt { bundle: 0 }))
        };
        host.apply(block(
            8,
            vec![
                run("probe", vec![put_blob("part", b"also bundled")], 8),
                bundle,
            ],
        ))
        .await
        .unwrap();
        host.apply(block(9, vec![receipt])).await.unwrap();
        host.apply(block(10, vec![run("probe", vec![release(bundled)], 10)]))
            .await
            .unwrap();
        assert_eq!(row(&host, &bundled), None);
        assert!(swept(&host).has(&bundled).unwrap());
        assert!(host.readable(&bundled, TIME).await.unwrap());
    });
}

#[test]
fn what_an_ended_hold_kept_is_deleted_unless_a_later_block_named_it_again() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founded = genesis(vec![founding("probe", PROBE, script(Vec::new()))]);
        let mut host = found(context, "net", dir.path(), founded).await;
        let run = |steps: Vec<Step>, salt: u64| Submission {
            salt: Some(salt),
            ..submit("probe", script(steps))
        };
        let release = |id: BlobId| op(HostOp::BlobRelease(id));
        let let_go = blob_id("part", b"let go");
        let named_again = blob_id("part", b"named again");

        host.apply(block(
            1,
            vec![run(
                vec![
                    put_blob("part", b"let go"),
                    put_blob("part", b"named again"),
                ],
                1,
            )],
        ))
        .await
        .unwrap();
        let snapshot = host.snapshot().unwrap();
        host.apply(block(
            2,
            vec![run(vec![release(let_go), release(named_again)], 2)],
        ))
        .await
        .unwrap();
        assert!(swept(&host).has(&let_go).unwrap());
        host.apply(block(
            3,
            vec![run(vec![put_blob("part", b"named again")], 3)],
        ))
        .await
        .unwrap();
        drop(snapshot);

        host.apply(block(4, Vec::new())).await.unwrap();
        assert!(!swept(&host).has(&let_go).unwrap());
        assert!(
            host.blobs().has(&named_again).unwrap(),
            "a blob a later block named again keeps its bytes"
        );
    });
}

/// Blocks delete nothing (orthory, engineering 15541 and 19977): a block marks what it releases, and
/// the store's own thread deletes it whatever blocks do meanwhile.
#[test]
fn a_block_deletes_nothing_it_releases_and_waits_on_nothing_that_does() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founded = genesis(vec![founding("probe", PROBE, script(Vec::new()))]);
        let mut host = found(context, "net", dir.path(), founded).await;
        let run = |steps: Vec<Step>, salt: u64| Submission {
            salt: Some(salt),
            ..submit("probe", script(steps))
        };
        let id = blob_id("part", b"released");
        let other = blob_id("part", b"put meanwhile");
        host.apply(block(1, vec![run(vec![put_blob("part", b"released")], 1)]))
            .await
            .unwrap();

        let gate = host.blobs().gate_sweeps();
        host.apply(block(2, vec![run(vec![op(HostOp::BlobRelease(id))], 2)]))
            .await
            .unwrap();
        gate.reached();
        assert!(
            host.blobs().has(&id).unwrap(),
            "no hold keeps it, and the block that released it left its bytes"
        );
        host.apply(block(
            3,
            vec![run(vec![put_blob("part", b"put meanwhile")], 3)],
        ))
        .await
        .unwrap();
        assert!(
            host.blobs().has(&other).unwrap(),
            "a block is applied while the store's thread stands still"
        );
        assert!(host.blobs().has(&id).unwrap());

        drop(gate);
        assert!(!swept(&host).has(&id).unwrap());
        assert!(host.blobs().has(&other).unwrap());
    });
}

#[test]
fn a_put_holds_its_blob_on_its_line_until_a_newer_put_there_lets_it_go() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founded = genesis(vec![
            founding("probe", PROBE, script(Vec::new())),
            founding("other", PROBE, script(Vec::new())),
        ]);
        let mut host = found(context, "net", dir.path(), founded).await;
        let run = |program: &str, steps: Vec<Step>, salt: u64| Submission {
            salt: Some(salt),
            ..submit(program, script(steps))
        };
        let kept = |host: &Host<Ctx>, body: &[u8]| {
            let id = blob_id("file", body);
            let rostered = host
                .view(Layer::Confirmed)
                .get(BLOBS, &abi::encode(&id))
                .unwrap()
                .is_some();
            assert_eq!(rostered, swept(host).has(&id).unwrap(), "{body:?}");
            rostered
        };
        let keep = |body: &[u8], line: &[u8]| {
            op(HostOp::put(
                HashKind::Sha256,
                "file".to_owned(),
                body.to_vec(),
                Some(line.to_vec()),
            ))
        };

        host.apply(block(1, vec![run("probe", vec![keep(b"v1", b"a")], 1)]))
            .await
            .unwrap();
        assert!(kept(&host, b"v1"));
        host.apply(block(2, vec![run("probe", vec![keep(b"v2", b"a")], 2)]))
            .await
            .unwrap();
        assert_eq!((kept(&host, b"v1"), kept(&host, b"v2")), (false, true));
        let indexed = |host: &Host<Ctx>, prefix: &[u8]| {
            host.view(Layer::Confirmed)
                .scan(BLOBS, &abi::Scan::prefix(prefix))
                .unwrap()
                .len()
        };
        assert_eq!(
            (indexed(&host, b"line/"), indexed(&host, b"on/")),
            (1, 1),
            "a newer put leaves no index key for the blob it let go of"
        );

        host.apply(block(3, vec![run("probe", vec![keep(b"v2", b"b")], 3)]))
            .await
            .unwrap();
        host.apply(block(4, vec![run("probe", vec![keep(b"v3", b"a")], 4)]))
            .await
            .unwrap();
        assert!(
            kept(&host, b"v2"),
            "line b still holds what line a let go of"
        );
        host.apply(block(5, vec![run("probe", vec![keep(b"v4", b"b")], 5)]))
            .await
            .unwrap();
        assert!(!kept(&host, b"v2"));

        host.apply(block(
            6,
            vec![run("other", vec![put_blob("file", b"v3")], 6)],
        ))
        .await
        .unwrap();
        host.apply(block(7, vec![run("probe", vec![keep(b"v5", b"a")], 7)]))
            .await
            .unwrap();
        assert!(kept(&host, b"v3"), "other still holds it");

        host.apply(block(8, vec![run("probe", vec![keep(b"w1", b"c")], 8)]))
            .await
            .unwrap();
        let applied = host
            .apply(block(9, vec![run("probe", vec![keep(b"w1", b"c")], 9)]))
            .await
            .unwrap();
        assert!(!applied.writes.programs.contains_key(BLOBS));
        assert!(kept(&host, b"w1"));

        assert_eq!(
            ask(&host, Layer::Confirmed, "probe", vec![keep(b"w2", b"c")]).await,
            vec![Reply::Host(HostReply::Refused(Refusal::new(
                reason::UNSUPPORTED,
                "a query does not write"
            )))]
        );
    });
}

#[test]
fn a_list_of_lacked_blobs_an_older_release_wrote_past_is_read_from_the_roster_again() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), "net", dir.path(), standard()).await;
        assert!(host.missing_blobs().unwrap().is_empty());
        let entry = blobs::Entry::of(&blob::frame("file", b"held, never gathered").unwrap());
        let entry = entry.unwrap();
        let named = entry.id;
        let put = blobs::Op::Put { blobs: vec![entry] };
        let receipt = Submission {
            signer: b"v1".to_vec(),
            ..submit("blobs", abi::encode(&blobs::Op::Receipt { bundle: 0 }))
        };
        let hold = op(HostOp::BlobHold {
            id: named,
            line: b"file/y".to_vec(),
        });
        let blocks = [
            submit("blobs", abi::encode(&put)),
            receipt,
            submit("probe", script(vec![hold])),
        ];
        for (height, run) in (1..).zip(blocks) {
            let applied = host.apply(block(height, vec![run])).await.unwrap();
            let outcome = &applied.submissions[0].outcome;
            assert!(matches!(outcome, Outcome::Applied { .. }), "{outcome:?}");
        }
        assert_eq!(host.missing_blobs().unwrap(), [named]);
        host.blobs()
            .renamed(&[], &[named], &blob::Told::new())
            .unwrap();

        let host = restart(context.child("listed"), dir.path(), host).await;
        let believed = host.missing_blobs().unwrap();
        assert!(believed.is_empty(), "a list at the store's height is read");

        let listed_at = (host::LACKED_AT.to_vec(), Some(0u64.to_be_bytes().to_vec()));
        host.store().storage().write_local([listed_at]).unwrap();
        let host = restart(context.child("written_past"), dir.path(), host).await;
        assert_eq!(host.missing_blobs().unwrap(), [named]);
        let host = restart(context.child("listed_again"), dir.path(), host).await;
        assert_eq!(host.missing_blobs().unwrap(), [named]);
    });
}

#[test]
fn the_lacked_blobs_beside_one_are_those_on_its_holders_lines_around_it_the_nearest_first() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founded = genesis(vec![
            founding("probe", PROBE, script(Vec::new())),
            founding("other", PROBE, script(Vec::new())),
        ]);
        let mut host = found(context, "net", dir.path(), founded).await;
        let framed = |line: u8| blob::frame("file", &[line]).unwrap();
        let id = |line: u8| blob_id("file", &[line]);
        let lacked = [1, 2, 4, 5, 6, 7, 8];
        let entries = lacked.map(|line| blobs::Entry::of(&framed(line)).unwrap());
        let put = blobs::Op::Put {
            blobs: entries.into(),
        };
        let receipt = Submission {
            signer: b"v1".to_vec(),
            ..submit("blobs", abi::encode(&blobs::Op::Receipt { bundle: 0 }))
        };
        let hold = |line: u8| {
            op(HostOp::BlobHold {
                id: id(line),
                line: vec![line],
            })
        };
        let here = op(HostOp::put(
            HashKind::Sha256,
            "file".to_owned(),
            vec![3],
            Some(vec![3]),
        ));
        let held = [1, 2, 4, 5, 6, 7].map(hold);
        let blocks = [
            submit("blobs", abi::encode(&put)),
            receipt,
            submit("probe", script(held.into_iter().chain([here]).collect())),
            submit("other", script(vec![hold(8)])),
        ];
        for (height, run) in (1..).zip(blocks) {
            let applied = host.apply(block(height, vec![run])).await.unwrap();
            let outcome = &applied.submissions[0].outcome;
            assert!(matches!(outcome, Outcome::Applied { .. }), "{outcome:?}");
        }

        let beside = |host: &Host<Ctx>, line: u8, most: u64| {
            host.source()
                .lacked_on_lines_beside(&id(line), most)
                .unwrap()
        };
        assert_eq!(beside(&host, 4, 1), [id(5)], "line 3 is here");
        assert_eq!(beside(&host, 4, 2), [id(5), id(6), id(2)]);
        assert_eq!(beside(&host, 3, 1), [id(4), id(2)]);
        let all = [5, 6, 2, 7, 1].map(id);
        assert_eq!(beside(&host, 4, 100), all, "line 8 is another program's");
        host.blobs().write(&id(6), &framed(6)).unwrap();
        assert_eq!(beside(&host, 4, 2), [id(5), id(2)]);
        assert_eq!(beside(&host, 9, 100), [], "no line has it");
    });
}

#[test]
fn a_blob_held_for_several_reasons_stays_until_the_last_one_goes_or_a_release() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founded = genesis(vec![founding("probe", PROBE, script(Vec::new()))]);
        let mut host = found(context, "net", dir.path(), founded).await;
        let run = |steps: Vec<Step>, salt: u64| Submission {
            salt: Some(salt),
            ..submit("probe", script(steps))
        };
        let kept = |host: &Host<Ctx>, body: &[u8]| {
            let id = blob_id("file", body);
            let rostered = host
                .view(Layer::Confirmed)
                .get(BLOBS, &abi::encode(&id))
                .unwrap()
                .is_some();
            assert_eq!(rostered, swept(host).has(&id).unwrap(), "{body:?}");
            rostered
        };
        let keep = |body: &[u8], line: &[u8]| {
            op(HostOp::put(
                HashKind::Sha256,
                "file".to_owned(),
                body.to_vec(),
                Some(line.to_vec()),
            ))
        };
        let release = |body: &[u8]| op(HostOp::BlobRelease(blob_id("file", body)));

        host.apply(block(
            1,
            vec![run(vec![keep(b"x", b"a"), keep(b"x", b"b")], 1)],
        ))
        .await
        .unwrap();
        host.apply(block(2, vec![run(vec![keep(b"x2", b"a")], 2)]))
            .await
            .unwrap();
        assert!(
            kept(&host, b"x"),
            "line b still holds what line a let go of"
        );
        assert!(host.missing_blobs().unwrap().is_empty());
        host.apply(block(3, vec![run(vec![keep(b"x3", b"b")], 3)]))
            .await
            .unwrap();
        assert!(!kept(&host, b"x"));

        host.apply(block(
            4,
            vec![run(vec![put_blob("file", b"y"), keep(b"y", b"c")], 4)],
        ))
        .await
        .unwrap();
        host.apply(block(5, vec![run(vec![keep(b"y2", b"c")], 5)]))
            .await
            .unwrap();
        assert!(
            kept(&host, b"y"),
            "its own line still holds what line c let go of"
        );
        host.apply(block(6, vec![run(vec![release(b"y")], 6)]))
            .await
            .unwrap();
        assert!(!kept(&host, b"y"));

        host.apply(block(
            7,
            vec![run(
                vec![keep(b"z", b"d"), keep(b"z", b"e"), put_blob("file", b"z")],
                7,
            )],
        ))
        .await
        .unwrap();
        host.apply(block(8, vec![run(vec![release(b"z")], 8)]))
            .await
            .unwrap();
        assert!(!kept(&host, b"z"), "a release lets go on every line");
        assert!(host.missing_blobs().unwrap().is_empty());
        host.apply(block(9, vec![run(vec![keep(b"z2", b"d")], 9)]))
            .await
            .unwrap();
        assert!(kept(&host, b"z2"));
        host.apply(block(10, vec![run(vec![keep(b"z", b"d")], 10)]))
            .await
            .unwrap();
        assert_eq!((kept(&host, b"z"), kept(&host, b"z2")), (true, false));
    });
}

#[test]
fn a_release_leaves_no_line_behind_and_a_put_keeps_a_blobs_lines() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founded = genesis(vec![founding("probe", PROBE, script(Vec::new()))]);
        let mut host = found(context, "net", dir.path(), founded).await;
        let run = |steps: Vec<Step>, salt: u64| Submission {
            salt: Some(salt),
            ..submit("probe", script(steps))
        };
        let keep = |body: &[u8], line: &[u8]| {
            op(HostOp::put(
                HashKind::Sha256,
                "file".to_owned(),
                body.to_vec(),
                Some(line.to_vec()),
            ))
        };
        let id = blob_id("file", b"x");
        let indexed = |host: &Host<Ctx>| {
            let view = host.view(Layer::Confirmed);
            let lines = view.scan(BLOBS, &abi::Scan::prefix(b"line/")).unwrap();
            let on = view.scan(BLOBS, &abi::Scan::prefix(b"on/")).unwrap();
            lines.len() + on.len()
        };

        host.apply(block(
            1,
            vec![run(
                vec![keep(b"x", b"a"), keep(b"x", b"b"), put_blob("file", b"x")],
                1,
            )],
        ))
        .await
        .unwrap();
        let row = host
            .view(Layer::Confirmed)
            .get(BLOBS, &abi::encode(&id))
            .unwrap()
            .unwrap();
        let held: BTreeMap<String, (u8, bool, u32)> = abi::decode(&row).unwrap();
        assert_eq!(
            held,
            BTreeMap::from([("probe".to_owned(), (1, true, 2))]),
            "a put alone keeps the blob's two lines"
        );
        assert_eq!(indexed(&host), 4);

        host.apply(block(2, vec![run(vec![op(HostOp::BlobRelease(id))], 2)]))
            .await
            .unwrap();
        assert_eq!(
            host.view(Layer::Confirmed)
                .get(BLOBS, &abi::encode(&id))
                .unwrap(),
            None
        );
        assert_eq!(
            indexed(&host),
            0,
            "a release leaves no line row or index key"
        );
        assert!(!swept(&host).has(&id).unwrap());
    });
}

#[test]
fn a_release_by_line_prefix_lets_go_of_the_callers_lines_under_it_and_no_others() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founded = genesis(vec![
            founding("probe", PROBE, script(Vec::new())),
            founding("other", PROBE, script(Vec::new())),
        ]);
        let mut host = found(context, "net", dir.path(), founded).await;
        let run = |program: &str, steps: Vec<Step>, salt: u64| Submission {
            salt: Some(salt),
            ..submit(program, script(steps))
        };
        let kept = |host: &Host<Ctx>, body: &[u8]| {
            let id = blob_id("file", body);
            let rostered = host
                .view(Layer::Confirmed)
                .get(BLOBS, &abi::encode(&id))
                .unwrap()
                .is_some();
            assert_eq!(rostered, swept(host).has(&id).unwrap(), "{body:?}");
            rostered
        };
        let keep = |body: &[u8], line: &[u8]| {
            op(HostOp::put(
                HashKind::Sha256,
                "file".to_owned(),
                body.to_vec(),
                Some(line.to_vec()),
            ))
        };
        let release_lines = |prefix: &[u8]| {
            op(HostOp::BlobReleaseLines {
                prefix: prefix.to_vec(),
            })
        };
        let indexed = |host: &Host<Ctx>| {
            let view = host.view(Layer::Confirmed);
            let lines = view.scan(BLOBS, &abi::Scan::prefix(b"line/")).unwrap();
            let on = view.scan(BLOBS, &abi::Scan::prefix(b"on/")).unwrap();
            lines.len() + on.len()
        };

        host.apply(block(
            1,
            vec![
                run(
                    "probe",
                    vec![
                        keep(b"a", b"scratch/b/1"),
                        keep(b"b", b"scratch/b/2"),
                        keep(b"c", b"scratch/b/2/deep"),
                        keep(b"c", b"scratch/b/3"),
                        keep(b"d", b"scratch/bc"),
                        keep(b"j", b"scratch/b0"),
                        keep(b"e", b"scratch/b/4"),
                        keep(b"e", b"kept/e"),
                        keep(b"f", b"scratch/b/5"),
                        put_blob("file", b"f"),
                    ],
                    1,
                ),
                run("other", vec![keep(b"g", b"scratch/b/1")], 2),
            ],
        ))
        .await
        .unwrap();
        assert_eq!(indexed(&host), 2 * 10);

        host.apply(block(
            2,
            vec![run("probe", vec![release_lines(b"scratch/b/")], 3)],
        ))
        .await
        .unwrap();
        assert_eq!(
            [b"a", b"b", b"c", b"d", b"j", b"e", b"f", b"g"].map(|body| kept(&host, &body[..])),
            [false, false, false, true, true, true, true, true],
            "a b c go; d and j (the first key past the range) are outside the prefix, e has a line outside it, f is held alone, g is other's"
        );
        assert_eq!(indexed(&host), 2 * 4);

        let applied = host
            .apply(block(
                3,
                vec![run("probe", vec![release_lines(b"scratch/b/")], 4)],
            ))
            .await
            .unwrap();
        assert!(
            !applied.writes.programs.contains_key(BLOBS),
            "a prefix no line is under writes nothing"
        );

        host.apply(block(
            4,
            vec![run("probe", vec![keep(b"a", b"scratch/b/1")], 5)],
        ))
        .await
        .unwrap();
        assert!(kept(&host, b"a"), "a released line takes a new put");

        host.apply(block(
            5,
            vec![run(
                "probe",
                vec![keep(b"h", b"scratch/bx/1"), release_lines(b"scratch/b")],
                6,
            )],
        ))
        .await
        .unwrap();
        assert_eq!(
            [b"a", b"d", b"j", b"h", b"e"].map(|body| kept(&host, &body[..])),
            [false, false, false, false, true],
            "a prefix with no trailing / is bytes: scratch/b covers scratch/bc and scratch/bx/1"
        );

        host.apply(block(6, vec![run("probe", vec![release_lines(b"")], 7)]))
            .await
            .unwrap();
        assert_eq!(
            [b"e", b"f", b"g"].map(|body| kept(&host, &body[..])),
            [false, true, true],
            "an empty prefix lets go of every line, and a blob held alone stays"
        );
        assert_eq!(indexed(&host), 2);

        assert_eq!(
            ask(&host, Layer::Confirmed, "probe", vec![release_lines(b"")]).await,
            vec![Reply::Host(HostReply::Refused(Refusal::new(
                reason::UNSUPPORTED,
                "a query does not write"
            )))]
        );
    });
}

#[test]
fn a_released_blob_whose_file_will_not_go_leaves_its_block_applied() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founded = genesis(vec![founding("probe", PROBE, script(Vec::new()))]);
        let mut host = found(context, "net", dir.path(), founded).await;
        let run = |steps: Vec<Step>, salt: u64| Submission {
            salt: Some(salt),
            ..submit("probe", script(steps))
        };
        let id = blob_id("part", b"stuck on disk");
        host.apply(block(
            1,
            vec![run(vec![put_blob("part", b"stuck on disk")], 1)],
        ))
        .await
        .unwrap();
        let file = dir.path().join("blobs/big").join(blob::name_of(&id));
        std::fs::create_dir(&file).unwrap();
        std::fs::write(file.join("inside"), b"no remove_file takes a directory").unwrap();

        host.apply(block(2, vec![run(vec![op(HostOp::BlobRelease(id))], 2)]))
            .await
            .unwrap();
        assert_eq!(host.tip().unwrap().height, 2);
        assert_eq!(
            host.view(Layer::Confirmed)
                .get(BLOBS, &abi::encode(&id))
                .unwrap(),
            None
        );
        assert!(file.is_dir());
    });
}

const METERED_WITH_FUEL_ENOUGH_FOR_ANY_TEST_QUERY: u64 = u64::MAX;

fn wrote_one(program: &str, key: &str) -> host::Written {
    let keys = [key.as_bytes().to_vec()].into();
    host::Written::from([(program.to_owned(), keys)])
}

async fn answered(host: &Host<Ctx>, steps: Vec<Step>) -> (Vec<u8>, host::ReadSet) {
    let snapshot = host.snapshot().unwrap();
    let source = snapshot.source();
    let origin = Origin::External(SIGNER.to_vec());
    let (answer, _, reads) = source
        .watch(Layer::Confirmed, TIME, origin, "probe", script(steps))
        .await
        .unwrap();
    (answer.unwrap(), reads)
}

async fn watched(host: &Host<Ctx>, steps: Vec<Step>) -> host::ReadSet {
    answered(host, steps).await.1
}

#[test]
fn a_watched_query_records_each_key_it_read_each_range_its_scans_covered_and_the_code_it_ran() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut genesis = standard();
        genesis
            .programs
            .push(founding("other", PROBE, script(Vec::new())));
        let mut host = found(context, "net", dir.path(), genesis).await;
        host.meter_queries(Some(METERED_WITH_FUEL_ENOUGH_FOR_ANY_TEST_QUERY));
        let setting = vec![
            set(b"a", b"1"),
            set(b"k/1", b"v"),
            set(b"k/2", b"v"),
            set(b"k/3", b"v"),
        ];
        host.apply(block(1, vec![submit("probe", script(setting))]))
            .await
            .unwrap();
        let nested = HostOp::Query {
            program: "other".into(),
            request: script(vec![get(b"x")]),
        };
        let steps = vec![
            get(b"a"),
            get(b"missing"),
            op(HostOp::CommittedGet(b"c".to_vec())),
            op(HostOp::CommittedScan(Scan::prefix(b"y/"))),
            op(HostOp::Scan(Scan::prefix(b"k/").limit(2))),
            op(HostOp::Scan(Scan::prefix(b"z/").limit(2))),
            op(HostOp::Root("ping".into())),
            op(nested),
        ];
        let reads = watched(&host, steps).await;
        let moved = [
            ("probe", "a"),
            ("probe", "missing"),
            ("probe", "c"),
            ("probe", "y/1"),
            ("probe", "k/0"),
            ("probe", "k/2"),
            ("probe", "z/9"),
            ("ping", "any"),
            ("other", "x"),
            (host::PROGRAMS, "probe"),
            (host::PROGRAMS, "other"),
        ];
        for (program, key) in moved {
            let written = wrote_one(program, key);
            assert!(reads.touched(&written), "{program} {key} moved nothing");
        }
        let unmoved = [
            ("probe", "b"),
            ("probe", "k/3"),
            ("probe", "j"),
            ("other", "y"),
            ("pong", "x"),
            (host::PROGRAMS, "pong"),
        ];
        for (program, key) in unmoved {
            let written = wrote_one(program, key);
            assert!(!reads.touched(&written), "{program} {key} moved the answer");
        }
        let newest = op(HostOp::Scan(Scan::prefix(b"k/").reverse().limit(1)));
        let reversed = watched(&host, vec![newest]).await;
        assert!(reversed.touched(&wrote_one("probe", "k/4")));
        assert!(reversed.touched(&wrote_one("probe", "k/3")));
        assert!(!reversed.touched(&wrote_one("probe", "k/2")));
    });
}

#[test]
fn a_block_changes_a_row_a_query_read_where_its_answer_moves_and_nowhere_else() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let delete = |key: &[u8]| op(HostOp::Delete(key.to_vec()));
        let asked = || {
            let first_two = op(HostOp::Scan(Scan::prefix(b"k/").limit(2)));
            vec![get(b"a"), get(b"missing"), first_two]
        };
        let held = vec![set(b"a", b"1"), set(b"k/1", b"v"), set(b"k/3", b"v")];
        host.apply(block(1, vec![submit("probe", script(held))]))
            .await
            .unwrap();
        let blocks = [
            (false, "as it was", vec![set(b"a", b"1")]),
            (
                false,
                "changed and put back",
                vec![set(b"a", b"2"), set(b"a", b"1")],
            ),
            (
                false,
                "deleted and made again as it was",
                vec![delete(b"a"), set(b"a", b"1")],
            ),
            (
                true,
                "as it was and then changed",
                vec![set(b"a", b"1"), set(b"a", b"2")],
            ),
            (
                true,
                "deleted and made again otherwise",
                vec![delete(b"a"), set(b"a", b"3")],
            ),
            (true, "deleted", vec![delete(b"a")]),
            (true, "made again a block later", vec![set(b"a", b"3")]),
            (false, "deleted, never there", vec![delete(b"missing")]),
            (
                false,
                "made and deleted",
                vec![set(b"missing", b"1"), delete(b"missing")],
            ),
            (true, "a range gains a row", vec![set(b"k/2", b"v")]),
            (
                false,
                "a row past the last of a full range",
                vec![set(b"k/4", b"v")],
            ),
            (true, "a range loses a row", vec![delete(b"k/1")]),
            (
                false,
                "a range gains and loses a row",
                vec![set(b"k/2a", b"v"), delete(b"k/2a")],
            ),
        ];
        let (mut said, mut reads) = answered(&host, asked()).await;
        for (height, (moves, what, steps)) in (2..).zip(blocks) {
            let applied = host
                .apply(block(height, vec![submit("probe", script(steps))]))
                .await
                .unwrap();
            assert_eq!(reads.touched(&applied.changed), moves, "{what}");
            let (says, read) = answered(&host, asked()).await;
            assert_eq!(says != said, moves, "{what}");
            (said, reads) = (says, read);
        }
    });
}

#[test]
fn a_query_stands_and_an_endless_one_is_spent_whether_or_not_a_budget_is_named() {
    deterministic::Runner::default().start(|context| async move {
        let uncapped = || Genesis {
            limits: None,
            ..standard()
        };
        for (capped_by, genesis, query_fuel) in [
            ("neither", uncapped(), None),
            ("node", uncapped(), Some(FRAME_FUEL)),
            ("network", metered(), None),
        ] {
            let dir = fixture_wasm::home();
            let mut host = found(context.child(capped_by), "net", dir.path(), genesis).await;
            host.meter_queries(query_fuel);
            let snapshot = host.snapshot().unwrap();
            let source = snapshot.source();
            let watch = |steps| {
                let origin = Origin::External(SIGNER.to_vec());
                source.watch(Layer::Confirmed, TIME, origin, "probe", script(steps))
            };
            let (answer, _, reads) = watch(vec![get(b"a")]).await.unwrap();
            assert!(answer.is_ok(), "capped by {capped_by}: {answer:?}");
            assert!(reads.touched(&wrote_one("probe", "a")));
            let (answer, cost, reads) = watch(vec![get(b"a"), Step::Spin]).await.unwrap();
            assert!(cost.ran_out && cost.fuel > 0, "capped by {capped_by}");
            assert_eq!(answer, Err(spent()), "capped by {capped_by}");
            assert!(reads.touched(&wrote_one("probe", "a")));
        }
    });
}

#[test]
fn a_blob_marked_released_is_not_found_unnamed_a_second_time() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let framed = blob::frame("part", b"fetched and named no more").unwrap();
        let id = blob::id_of(abi::HashKind::Sha256, &framed).unwrap();
        host.blobs().write(&id, &framed).unwrap();
        let ids = std::collections::BTreeSet::from([id]);
        let unnamed = host.source().unnamed(&ids, TIME).await.unwrap();
        assert_eq!(unnamed, vec![id]);
        host.mark_unnamed(&ids, TIME).await.unwrap();
        let again = host.source().unnamed(&ids, TIME).await.unwrap();
        assert!(again.is_empty());
        host.apply(block(1, Vec::new())).await.unwrap();
        assert!(!swept(&host).has(&id).unwrap());
    });
}

#[test]
fn a_blob_that_lands_behind_the_sweep_is_marked_though_its_old_mark_still_stands() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        let framed = blob::frame("part", b"fetched as the sweep passes").unwrap();
        let id = blob::id_of(abi::HashKind::Sha256, &framed).unwrap();
        let ids = std::collections::BTreeSet::from([id]);
        host.blobs().write(&id, &framed).unwrap();
        host.mark_unnamed(&ids, TIME).await.unwrap();
        let gate = host.blobs().gate_unmarks();
        host.apply(block(1, Vec::new())).await.unwrap();
        gate.reached();
        assert!(!host.blobs().has(&id).unwrap());
        host.blobs().write(&id, &framed).unwrap();
        host.mark_unnamed(&ids, TIME).await.unwrap();
        drop(gate);
        assert!(!swept(&host).has(&id).unwrap(), "it stays for good");
    });
}

#[test]
fn a_host_opens_again_while_something_else_still_has_its_blob_store() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), "net", dir.path(), standard()).await;
        host.apply(block(1, Vec::new())).await.unwrap();
        let blobs = host.blobs().clone();
        drop(host);
        let reopened = Host::open(context.child("reopen"), "net", dir.path(), TIME)
            .await
            .unwrap();
        assert_eq!(reopened.height().unwrap(), 1);
        drop(blobs);
    });
}

#[path = "host/blob_hold.rs"]
mod blob_hold;
#[path = "host/blob_stow.rs"]
mod blob_stow;

#[test]
fn a_blob_released_again_past_a_lapsed_release_keeps_its_bytes_for_the_newer_hold() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founded = genesis(vec![founding("probe", PROBE, script(Vec::new()))]);
        let mut host = found(context, "net", dir.path(), founded).await;
        let run = |steps: Vec<Step>, salt: u64| Submission {
            salt: Some(salt),
            ..submit("probe", script(steps))
        };
        let body = b"released twice";
        let id = blob_id("part", body);
        let blobs = host.blobs().clone();
        let retention = blobs.retention();
        let first = blobs.hold(0, u64::MAX);
        host.apply(block(1, vec![run(vec![put_blob("part", body)], 1)]))
            .await
            .unwrap();
        host.apply(block(2, vec![run(vec![op(HostOp::BlobRelease(id))], 2)]))
            .await
            .unwrap();
        assert!(retention.kept(&id).unwrap());
        host.apply(block(3, vec![run(vec![put_blob("part", body)], 3)]))
            .await
            .unwrap();
        let second = blobs.hold(3, u64::MAX);
        drop(first);

        host.apply(block(4, vec![run(vec![op(HostOp::BlobRelease(id))], 4)]))
            .await
            .unwrap();
        retention.swept();
        assert!(
            retention.kept(&id).unwrap(),
            "the release at 4 is kept for the hold from 3"
        );
        assert!(
            host.blobs().has(&id).unwrap(),
            "the lapse of the release at 2 takes no bytes the release at 4 keeps"
        );
        drop(second);
    });
}

#[test]
fn a_blob_a_snapshot_names_keeps_its_bytes_until_the_snapshot_drops() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founded = genesis(vec![founding("probe", PROBE, script(Vec::new()))]);
        let mut host = found(context, "net", dir.path(), founded).await;
        let run = |steps: Vec<Step>, salt: u64| Submission {
            salt: Some(salt),
            ..submit("probe", script(steps))
        };
        let body = b"read while released";
        let id = blob_id("part", body);
        host.apply(block(1, vec![run(vec![put_blob("part", body)], 1)]))
            .await
            .unwrap();
        let reading = host.snapshot().unwrap();
        host.apply(block(2, vec![run(vec![op(HostOp::BlobRelease(id))], 2)]))
            .await
            .unwrap();
        assert!(
            reading.source().blob(&id, TIME).await.unwrap().is_some(),
            "the snapshot at 1 names the blob, so its bytes outlive the release at 2"
        );
        drop(reading);
        host.apply(block(3, Vec::new())).await.unwrap();
        assert!(
            !swept(&host).has(&id).unwrap(),
            "once no snapshot names it, the sweep the next block wakes deletes its bytes"
        );
    });
}

fn recoded(code: &[u8]) -> (Step, BlobId) {
    let id = blob::id_of(HashKind::Sha1, &blob::frame("program", code).unwrap()).unwrap();
    let put = op(HostOp::BlobPutAlone {
        hash: HashKind::Sha1,
        kind: "program".into(),
        body: code.to_vec(),
    });
    (put, id)
}

fn endless(program: &str, name: &str) -> Vec<Submission> {
    let (put, code) = recoded(PROBE);
    vec![
        submit(program, script(vec![put])),
        submit("programs", change(name, code, script(vec![Step::Spin]))),
    ]
}

fn at_once(steps: Vec<Submission>) -> Submission {
    let steps = steps
        .into_iter()
        .map(|step| bulk::Step {
            target: step.target,
            payload: step.payload,
            fills: Vec::new(),
        })
        .collect();
    submit(bulk::PROGRAM, abi::encode(&bulk::Bulk { steps }))
}

fn tight() -> Genesis {
    Genesis {
        limits: Some(Limits {
            block_fuel: 0,
            ..Limits::default()
        }),
        ..standard()
    }
}

const FRAMES_PAST_A_BLOCK: u64 = 400;

fn restarted(height: u64) -> &'static str {
    Box::leak(format!("restarted_{height}").into_boxed_str())
}

fn kept_rows(host: &Host<Ctx>, prefix: &[u8]) -> usize {
    let view = host.view(Layer::Confirmed);
    view.scan(NETWORK, &Scan::prefix(prefix)).unwrap().len()
}

#[test]
fn a_role_waits_for_its_program_and_no_later_change_goes_before_the_ones_that_wait() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), "net", dir.path(), tight()).await;
        let (put_probe, probe) = recoded(PROBE);
        let (put_relay, relay) = recoded(RELAY);
        let puts = submit("probe", script(vec![put_probe, put_relay]));
        host.apply(block(1, vec![puts])).await.unwrap();
        let asked = at_once(vec![
            submit("programs", change("probe", probe, Vec::new())),
            submit("programs", change("courier", relay, Vec::new())),
            submit("programs", change("tracer", relay, Vec::new())),
            fill(role::EGRESS, Some("courier")),
            fill(role::APPROVALS, Some("tracer")),
        ]);
        host.apply(block(2, vec![asked])).await.unwrap();
        let later = submit("programs", change("a-later-one", relay, Vec::new()));
        let mut sent = vec![Vec::new(), vec![later]];
        let mut landed = Vec::new();
        let mut waits = Vec::new();
        for height in 3..=6 {
            let frames = sent.pop().unwrap_or_default();
            host.apply(block(height, frames)).await.unwrap();
            let programs = host.programs().unwrap();
            let filled = |role: &str| host.roles().get(role).is_some();
            landed.push([
                programs.contains_key("courier") && filled(role::EGRESS),
                programs.contains_key("tracer") && filled(role::APPROVALS),
                programs["probe"] == probe,
                programs.contains_key("a-later-one"),
            ]);
            for (role, program) in [(role::EGRESS, "courier"), (role::APPROVALS, "tracer")] {
                assert_eq!(
                    filled(role),
                    programs.contains_key(program),
                    "block {height}"
                );
            }
            waits.push(told_to_wait(&host, height).unwrap());
            host = restart(context.child(restarted(height)), dir.path(), host).await;
        }
        let expected = [
            [true, false, false, false],
            [true, true, false, false],
            [true, true, true, false],
            [true, true, true, true],
        ];
        assert_eq!(landed, expected);
        let told: [&[&str]; 4] = [
            &["tracer", "probe"],
            &["probe", "a-later-one"],
            &["a-later-one"],
            &[],
        ];
        assert_eq!(waits, told);
        assert_eq!(kept_rows(&host, b"waiting/"), 0);
    });
}

#[test]
fn a_program_that_is_removed_runs_on_while_the_one_that_takes_its_role_waits() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), tight()).await;
        let relay = host.programs().unwrap()["ping"];
        let filled = fill(role::EGRESS, Some("ping"));
        host.apply(block(1, vec![filled])).await.unwrap();
        host.apply(block(2, Vec::new())).await.unwrap();
        let removed = Change::Remove("ping".to_owned());
        let asked = at_once(vec![
            submit("programs", change("courier", relay, Vec::new())),
            submit("programs", change("tracer", relay, Vec::new())),
            submit("programs", abi::encode(&removed)),
            fill(role::APPROVALS, Some("courier")),
            fill(role::EGRESS, Some("tracer")),
        ]);
        host.apply(block(3, vec![asked])).await.unwrap();
        host.apply(block(4, Vec::new())).await.unwrap();
        let filling = |host: &Host<Ctx>| host.roles().get(role::EGRESS).cloned();
        assert_eq!(told_to_wait(&host, 4).unwrap(), ["tracer", "ping"]);
        assert_eq!(filling(&host).as_deref(), Some("ping"));
        assert!(host.programs().unwrap().contains_key("ping"));
        host.apply(block(5, Vec::new())).await.unwrap();
        assert!(told_to_wait(&host, 5).unwrap().is_empty());
        assert_eq!(filling(&host).as_deref(), Some("tracer"));
        assert!(!host.programs().unwrap().contains_key("ping"));
    });
}

#[test]
fn what_a_block_has_no_room_for_lands_in_the_order_it_came_renames_included() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), tight()).await;
        let relay = host.programs().unwrap()["ping"];
        let listed = |name: &str| submit("programs", change(name, relay, Vec::new()));
        let rename = Change::Rename {
            from: "probe".into(),
            to: "owner/probe".into(),
        };
        let sent = [
            vec![at_once(vec![listed("last"), listed("middle")])],
            vec![submit("programs", abi::encode(&rename))],
            vec![listed("first")],
            Vec::new(),
            Vec::new(),
        ];
        let mut landed = Vec::new();
        for (height, frames) in (1..).zip(sent) {
            host.apply(block(height, frames)).await.unwrap();
            let programs = host.programs().unwrap();
            let names = ["last", "middle", "owner/probe", "first"];
            landed.push(names.map(|name| programs.contains_key(name)));
        }
        let expected = [
            [false, false, false, false],
            [true, false, false, false],
            [true, true, false, false],
            [true, true, true, false],
            [true, true, true, true],
        ];
        assert_eq!(landed, expected);
        assert_eq!(kept_rows(&host, b"waiting/"), 0);
    });
}

fn told_to_wait(host: &Host<Ctx>, height: u64) -> Option<Vec<String>> {
    let key = fixture_programs::told_key(height);
    let kept = host.view(Layer::Confirmed).get("programs", &key).unwrap()?;
    let programs::Ask::Landed {
        refused,
        roles,
        waits,
    } = abi::decode(&kept).unwrap()
    else {
        panic!("the roster was refused at {height}");
    };
    assert!(refused.is_empty() && roles.is_empty(), "block {height}");
    Some(waits)
}

#[test]
fn programs_is_told_at_each_block_what_still_waits_and_at_the_one_that_ends_the_last_wait() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), "net", dir.path(), tight()).await;
        let relay = host.programs().unwrap()["ping"];
        let listed = |name: &str| submit("programs", change(name, relay, Vec::new()));
        let rename = Change::Rename {
            from: "probe".into(),
            to: "owner/probe".into(),
        };
        let mut sent = vec![
            vec![at_once(vec![listed("last"), listed("middle")])],
            vec![submit("programs", abi::encode(&rename))],
            vec![listed("first")],
        ]
        .into_iter();
        let mut waits = Vec::new();
        for height in 1..=6 {
            let frames = sent.next().unwrap_or_default();
            host.apply(block(height, frames)).await.unwrap();
            waits.push(told_to_wait(&host, height));
            host = restart(context.child(restarted(height)), dir.path(), host).await;
        }
        let one = |name: &str| Some(vec![name.to_owned()]);
        let expected = [
            None,
            one("middle"),
            one("probe"),
            one("first"),
            Some(Vec::new()),
            None,
        ];
        assert_eq!(waits, expected);
        let programs = host.programs().unwrap();
        assert!(programs.contains_key("first") && programs.contains_key("owner/probe"));
    });
}

async fn unbegun(context: Ctx, restarts: bool) -> (Vec<usize>, [u8; 32]) {
    let dir = fixture_wasm::home();
    let mut genesis = standard();
    genesis.limits = Some(Limits {
        block_fuel: 200_000_000,
        ..Limits::default()
    });
    let mut host = found(context.child("found"), "net", dir.path(), genesis).await;
    host.apply(block(1, Vec::new())).await.unwrap();
    if restarts {
        host = restart(context.child("restarted"), dir.path(), host).await;
    }
    let frames = (0..FRAMES_PAST_A_BLOCK)
        .map(|salt| Submission {
            salt: Some(salt),
            ..submit("probe", script(vec![Step::Env]))
        })
        .collect();
    let applied = host.apply(block(2, frames)).await.unwrap();
    (applied.unbegun, applied.root.0)
}

#[test]
fn a_node_that_restarted_finds_the_room_in_a_block_the_others_find() {
    let unbroken = deterministic::Runner::default().start(|context| unbegun(context, false));
    let restarted = deterministic::Runner::default().start(|context| unbegun(context, true));
    assert!((1..FRAMES_PAST_A_BLOCK as usize).contains(&unbroken.0.len()));
    assert_eq!(unbroken, restarted);
}

#[test]
fn a_program_whose_first_run_never_ends_does_not_stop_the_network() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, "net", dir.path(), standard()).await;
        host.apply(block(1, endless("probe", "endless")))
            .await
            .unwrap();
        host.apply(block(2, Vec::new())).await.unwrap();
        assert!(!host.programs().unwrap().contains_key("endless"));
        host.apply(block(3, vec![submit("probe", script(vec![Step::Env]))]))
            .await
            .unwrap();
    });
}
