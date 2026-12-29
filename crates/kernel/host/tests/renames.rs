//! A rename at the roster fold: the program answers under its new id over the same state, its
//! account moves with it, identity's refusal holds both ids where they are and says why each
//! height, and a later admission under a live place gets a place of its own. Whoever reads a
//! renamed program's rows, the kernel's own blob claims included, finds them where they stayed.
use std::collections::BTreeMap;
use std::sync::Mutex;

use abi::kernel::{identity, validators};
use abi::role;
use abi::{HashKind, HostOp, HostReply, Origin, Outcome, Receipt, Scan};
use blob::contract as blobs;
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_halo as halo;
use fixture_probe::{RENAMED_AS, RENAMES, Reply, Step};
use fixture_programs::Change;
use fixture_wasm::{
    ACCESS, AWAITS, BLOBS as BLOBS_PROGRAM, HALO, IDENTITY, PROBE, PROGRAMS, VALSET,
};
use host::{
    Applied, Block, BlockId, Cost, Founding, Genesis, Hears, Host, Layer, Limits, NETWORK,
    OUT_OF_FUEL, Places, Submission, Tip,
};

const SIGNER: &[u8] = b"signer";
const TIME: u64 = 1_700_000_000;
const RENAMED: &str = "owner/probe";
const BLOBS_RENAMED: &str = "owner/blobs";

type Ctx = deterministic::Context;

fn founding(program: &str, code: &[u8], params: Vec<u8>) -> Founding {
    let roles: &[&str] = match program {
        "programs" => &[role::PROGRAMS],
        "valset" => &[role::VALIDATORS],
        "identity" => &[role::IDENTITY],
        "blobs" => &[role::BLOBS],
        "awaits" => &[role::AWAITS],
        "halo" => &[role::HALO],
        "access" => &[role::ACCESS],
        _ => &[],
    };
    Founding {
        program: program.to_owned(),
        code: code.to_vec(),
        params,
        roles: roles.iter().map(|role| (*role).to_owned()).collect(),
    }
}

fn set(key: &[u8], value: &[u8]) -> Step {
    Step::Op(HostOp::Set {
        key: key.to_vec(),
        value: value.to_vec(),
    })
}

fn get(key: &[u8]) -> Step {
    Step::Op(HostOp::Get(key.to_vec()))
}

fn genesis() -> Genesis {
    Genesis {
        network: b"net".to_vec(),
        validators: vec![validators::Member {
            key: b"v1".to_vec(),
            address: Some("v1:1".into()),
            halo: "v1:1".into(),
        }],
        programs: vec![
            founding("programs", PROGRAMS, Vec::new()),
            founding("valset", VALSET, Vec::new()),
            founding(
                "identity",
                IDENTITY,
                abi::encode(&vec![(SIGNER.to_vec(), 1u64)]),
            ),
            founding("blobs", BLOBS_PROGRAM, Vec::new()),
            founding("awaits", AWAITS, Vec::new()),
            founding("probe", PROBE, abi::encode(&vec![set(b"k", b"v")])),
            founding(
                "halo",
                HALO,
                abi::encode(&halo::Genesis { lanes: Vec::new() }),
            ),
            founding("access", ACCESS, Vec::new()),
        ],
        blobs: Vec::new(),
        hooks: Vec::new(),
        limits: Some(Limits::default()),
        epoch_length: 1_000,
        time: TIME,
        member_cap: 16,
        block_time_ms: std::num::NonZeroU64::MIN,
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
    let submissions = sent
        .into_iter()
        .enumerate()
        .map(|(n, (target, payload))| Submission {
            signer: SIGNER.to_vec(),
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

fn changed(change: &Change) -> (&'static str, Vec<u8>) {
    ("programs", abi::encode(change))
}

fn moved(from: &str, to: &str) -> (&'static str, Vec<u8>) {
    changed(&Change::Rename {
        from: from.into(),
        to: to.into(),
    })
}

fn rename() -> (&'static str, Vec<u8>) {
    moved("probe", RENAMED)
}

const UPLOAD: &[u8] = b"uploaded";

fn upload() -> blobs::Entry {
    blobs::Entry::of(&blob::frame("chunk", UPLOAD).unwrap()).unwrap()
}

async fn rename_the_blobs_program(
    host: &mut Host<Ctx>,
    beside: Vec<(&str, Vec<u8>)>,
    runs_as: &str,
) {
    let body = UPLOAD.to_vec();
    let keep = Step::Op(HostOp::put(HashKind::Sha256, "chunk".into(), body, None));
    let put = blobs::Op::Put {
        blobs: vec![upload()],
    };
    let sent = vec![
        ("probe", abi::encode(&vec![keep])),
        ("blobs", abi::encode(&put)),
    ];
    host.apply(block(1, sent)).await.unwrap();
    let mut changes = beside;
    changes.push(moved("blobs", BLOBS_RENAMED));
    changes.push(filled(role::BLOBS, BLOBS_RENAMED));
    host.apply(block(2, changes)).await.unwrap();
    host.apply(block(3, Vec::new())).await.unwrap();
    assert_eq!(host.role(role::BLOBS).unwrap(), runs_as);
    assert!(host.blobs().has(&upload().id).unwrap());
}

fn bundle_by(host: &Host<Ctx>, program: &str) -> Option<Vec<u8>> {
    let row = blobs::bundle_key(0);
    host.source().get(Layer::Confirmed, program, &row).unwrap()
}

fn let_go() -> (&'static str, Vec<u8>) {
    let release = Step::Op(HostOp::BlobRelease(upload().id));
    ("probe", abi::encode(&vec![release]))
}

fn unclaimed() -> (&'static str, Vec<u8>) {
    let release = blobs::Op::Release {
        from: 0,
        to: 1,
        kind: "chunk".into(),
    };
    (BLOBS_RENAMED, abi::encode(&release))
}

fn follow(steps: Vec<Step>) -> (&'static str, Vec<u8>) {
    (
        "probe",
        abi::encode(&vec![set(RENAMES, &abi::encode(&steps))]),
    )
}

fn filled(role: &str, program: &str) -> (&'static str, Vec<u8>) {
    changed(&Change::Fill {
        role: role.into(),
        program: Some(program.into()),
    })
}

fn closes(program: &str, number: u64) -> (&'static str, Vec<u8>) {
    let key = format!("#closed/{program}").into_bytes();
    ("identity", abi::encode(&(key, number)))
}

fn closed(number: u64) -> (&'static str, Vec<u8>) {
    closes("probe", number)
}

async fn found(context: Ctx, dir: &std::path::Path) -> Host<Ctx> {
    Host::found(context, "net", dir, block_id(0), genesis())
        .await
        .unwrap()
        .0
}

async fn ask(host: &Host<Ctx>, program: &str, steps: Vec<Step>) -> Result<Vec<Reply>, String> {
    let answer = host
        .query(
            Layer::Confirmed,
            TIME,
            Origin::System,
            program,
            abi::encode(&steps),
        )
        .await
        .unwrap();
    answer
        .map(|bytes| abi::decode(&bytes).unwrap())
        .map_err(|refusal| refusal.reason)
}

async fn account(host: &Host<Ctx>, program: &str) -> Option<u64> {
    let asked = identity::Read::OfProgram(program.to_owned());
    let answer = host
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
    let identity::Reply::Account(number) = abi::decode(&answer).unwrap();
    number
}

fn value(replies: &[Reply]) -> Option<Vec<u8>> {
    match replies {
        [Reply::Host(HostReply::Value(value))] => value.clone(),
        other => panic!("{other:?}"),
    }
}

fn renamings(applied: &Applied) -> Vec<&Receipt> {
    applied
        .admissions
        .iter()
        .filter(|receipt| receipt.program == "identity")
        .collect()
}

#[test]
fn a_renamed_program_answers_under_its_new_id_over_the_same_state_and_account() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let number = account(&host, "probe").await;
        assert!(number.is_some(), "probe has an account before the rename");
        let root = host.store().root("probe").unwrap();
        let code = host.programs().unwrap()["probe"];

        host.apply(block(1, vec![rename()])).await.unwrap();
        let applied = host.apply(block(2, Vec::new())).await.unwrap();

        let told = renamings(&applied);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(matches!(told[0].outcome, Outcome::Applied { .. }));
        let programs = host.programs().unwrap();
        assert_eq!(programs.get(RENAMED), Some(&code));
        assert!(!programs.contains_key("probe"));
        assert_eq!(
            value(&ask(&host, RENAMED, vec![get(b"k")]).await.unwrap()),
            Some(b"v".to_vec())
        );
        assert_eq!(
            value(&ask(&host, "probe", vec![get(b"k")]).await.unwrap()),
            Some(b"v".to_vec())
        );
        assert_eq!(account(&host, RENAMED).await, number);
        assert_eq!(account(&host, "probe").await, None);
        assert_eq!(host.store().root("probe").unwrap(), root);
        assert_eq!(host.store().root(RENAMED).unwrap(), None);
        let place = host
            .view(Layer::Confirmed)
            .get(NETWORK, format!("place/{RENAMED}").as_bytes())
            .unwrap();
        assert_eq!(place, Some(b"probe".to_vec()));

        let write = (RENAMED, abi::encode(&vec![set(b"k2", b"w")]));
        host.apply(block(3, vec![write])).await.unwrap();
        let landed = host.view(Layer::Confirmed).get("probe", b"k2").unwrap();
        assert_eq!(landed, Some(b"w".to_vec()), "a write lands in the place");
        assert_ne!(host.store().root("probe").unwrap(), root);

        let root = host.root().unwrap();
        drop(host);
        let reopened = Host::open(context.child("reopen"), "net", dir.path(), TIME)
            .await
            .unwrap();
        assert_eq!(reopened.root().unwrap(), root);
        assert_eq!(
            value(&ask(&reopened, RENAMED, vec![get(b"k2")]).await.unwrap()),
            Some(b"w".to_vec())
        );
    });
}

#[test]
fn a_blob_the_renamed_blobs_program_claims_outlives_the_last_program_that_held_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, dir.path()).await;
        rename_the_blobs_program(&mut host, Vec::new(), BLOBS_RENAMED).await;
        host.apply(block(4, vec![let_go()])).await.unwrap();
        host.blobs().retention().swept();
        assert!(host.blobs().has(&upload().id).unwrap());
    });
}

#[test]
fn a_blob_the_blobs_program_claims_stays_while_its_rename_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        rename_the_blobs_program(&mut host, vec![closes("blobs", 1)], "blobs").await;
        assert!(host.programs().unwrap().contains_key("blobs"));
        let next = host
            .source()
            .get(Layer::Confirmed, BLOBS_RENAMED, blobs::NEXT);
        assert_eq!(next.unwrap(), Some(abi::encode(&1u64)));

        let applied = host.apply(block(4, vec![let_go()])).await.unwrap();
        host.blobs().retention().swept();
        assert!(host.blobs().has(&upload().id).unwrap());
        assert_eq!(applied.places.of(BLOBS_RENAMED), Some("blobs"));

        host.apply(block(5, vec![closes("blobs", 0)]))
            .await
            .unwrap();
        host.apply(block(6, vec![unclaimed()])).await.unwrap();
        assert!(host.programs().unwrap().contains_key(BLOBS_RENAMED));
        host.blobs().retention().swept();
        assert!(!host.blobs().has(&upload().id).unwrap());
    });
}

#[test]
fn a_host_reopened_while_a_rename_is_refused_finds_the_rows_and_keeps_a_claimed_blob_due() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let body = UPLOAD.to_vec();
        let keep = Step::Op(HostOp::put(HashKind::Sha256, "chunk".into(), body, None));
        let kept = ("probe", abi::encode(&vec![keep]));
        host.apply(block(1, vec![kept])).await.unwrap();
        let snapshot = host.snapshot().unwrap();
        host.apply(block(2, vec![let_go()])).await.unwrap();
        let put = blobs::Op::Put {
            blobs: vec![upload()],
        };
        let sent = vec![
            ("blobs", abi::encode(&put)),
            closes("blobs", 1),
            moved("blobs", BLOBS_RENAMED),
            filled(role::BLOBS, BLOBS_RENAMED),
        ];
        host.apply(block(3, sent)).await.unwrap();
        host.apply(block(4, Vec::new())).await.unwrap();
        drop(host);
        drop(snapshot);

        let mut host = Host::open(context.child("reopen"), "net", dir.path(), TIME)
            .await
            .unwrap();
        assert_eq!(host.role(role::BLOBS).unwrap(), "blobs");
        assert!(bundle_by(&host, BLOBS_RENAMED).is_some());
        assert!(host.blobs().retention().kept(&upload().id).unwrap());
        host.apply(block(5, Vec::new())).await.unwrap();
        host.blobs().retention().swept();
        assert!(!host.blobs().retention().kept(&upload().id).unwrap());
        assert!(host.blobs().has(&upload().id).unwrap());
    });
}

#[test]
fn the_last_claim_the_renamed_blobs_program_drops_takes_the_blob_with_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, dir.path()).await;
        rename_the_blobs_program(&mut host, vec![let_go()], BLOBS_RENAMED).await;
        host.apply(block(4, vec![unclaimed()])).await.unwrap();
        host.blobs().retention().swept();
        assert!(!host.blobs().has(&upload().id).unwrap());
    });
}

#[test]
fn a_renamed_programs_rows_and_writes_are_read_by_its_id() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, dir.path()).await;
        host.apply(block(1, vec![rename()])).await.unwrap();
        host.apply(block(2, Vec::new())).await.unwrap();
        let write = (RENAMED, abi::encode(&vec![set(b"k2", b"w")]));
        let applied = host.apply(block(3, vec![write])).await.unwrap();

        for id in [RENAMED, "probe"] {
            let read = host.source().get(Layer::Confirmed, id, b"k2").unwrap();
            assert_eq!(read, Some(b"w".to_vec()), "{id}");
            assert!(applied.wrote(id).unwrap().contains_key(b"k2".as_slice()));
        }
        let ids: Vec<&str> = applied.places.ids("probe").collect();
        assert!(ids.contains(&RENAMED) && ids.contains(&"probe"), "{ids:?}");
    });
}

#[test]
fn identity_refusing_a_rename_holds_both_ids_and_says_why_at_each_height() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, dir.path()).await;
        host.apply(block(1, vec![closed(1), rename()]))
            .await
            .unwrap();
        for height in 2..4 {
            let applied = host.apply(block(height, Vec::new())).await.unwrap();
            let told = renamings(&applied);
            assert_eq!(told.len(), 1, "height {height}: {told:?}");
            let Outcome::Rejected(refusal) = &told[0].outcome else {
                panic!("height {height}: {:?}", told[0]);
            };
            assert_eq!(refusal.reason, "closed");
            let programs = host.programs().unwrap();
            assert!(programs.contains_key("probe"), "height {height}");
            assert!(!programs.contains_key(RENAMED), "height {height}");
            assert_eq!(
                value(&ask(&host, "probe", vec![get(b"k")]).await.unwrap()),
                Some(b"v".to_vec())
            );
        }
        host.apply(block(4, vec![closed(0)])).await.unwrap();
        host.apply(block(5, Vec::new())).await.unwrap();
        let programs = host.programs().unwrap();
        assert!(programs.contains_key(RENAMED));
        assert!(!programs.contains_key("probe"));
    });
}

#[test]
fn a_role_names_the_id_its_program_runs_under_while_the_rename_is_held() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let genesis = Genesis {
            epoch_length: 4,
            ..genesis()
        };
        let founding = Host::found(
            context.child("found"),
            "net",
            dir.path(),
            block_id(0),
            genesis,
        );
        let (mut host, _) = founding.await.unwrap();
        let before = host.roles().clone();
        let filling = [
            (role::VALIDATORS, "valset", "owner/valset"),
            (role::ACCESS, "access", "owner/access"),
        ];
        let sent = filling
            .iter()
            .flat_map(|(role, from, to)| [closes(from, 1), moved(from, to), filled(role, to)]);
        host.apply(block(1, sent.collect())).await.unwrap();
        for height in 2..6 {
            host.apply(block(height, Vec::new())).await.unwrap();
            assert_eq!(host.roles(), &before, "height {height}");
        }
        drop(host);
        let mut host = Host::open(context.child("reopen"), "net", dir.path(), TIME)
            .await
            .unwrap();
        assert_eq!(host.roles(), &before);

        let opened = filling.iter().map(|(_, from, _)| closes(from, 0));
        host.apply(block(6, opened.collect())).await.unwrap();
        host.apply(block(7, Vec::new())).await.unwrap();
        for (role, from, to) in filling {
            assert_eq!(host.roles().get(role).map(String::as_str), Some(to));
            assert!(!host.programs().unwrap().contains_key(from));
        }
    });
}

#[test]
fn an_admission_under_a_live_place_gets_a_place_of_its_own() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context, dir.path()).await;
        host.apply(block(1, vec![rename()])).await.unwrap();
        host.apply(block(2, Vec::new())).await.unwrap();
        let code = host.programs().unwrap()[RENAMED];
        let again = Change::Set(abi::kernel::programs::Entry {
            program: "probe".into(),
            code,
            params: abi::encode(&vec![get(b"k"), set(b"k", b"fresh")]),
        });
        host.apply(block(3, vec![("programs", abi::encode(&again))]))
            .await
            .unwrap();
        host.apply(block(4, Vec::new())).await.unwrap();

        let place = host
            .view(Layer::Confirmed)
            .get(NETWORK, b"place/probe")
            .unwrap();
        assert_eq!(place, Some(b"probe@4".to_vec()));
        assert_eq!(
            value(&ask(&host, "probe", vec![get(b"k")]).await.unwrap()),
            Some(b"fresh".to_vec())
        );
        assert_eq!(
            value(&ask(&host, RENAMED, vec![get(b"k")]).await.unwrap()),
            Some(b"v".to_vec())
        );
        let source = host.source();
        let scanned = |named: &str| {
            let rows = source.scan(Layer::Confirmed, named, &Scan::prefix(b"k"));
            let rows = rows.unwrap().into_iter();
            rows.map(|entry| entry.value).collect::<Vec<_>>()
        };
        assert_eq!(scanned("probe"), [b"fresh".to_vec()]);
        assert_eq!(scanned(RENAMED), [b"v".to_vec()]);
        assert!(scanned("probe@4").is_empty());
    });
}

#[test]
fn an_old_id_another_program_now_holds_as_its_place_answers_nothing() {
    let places = Places::new(BTreeMap::from([(RENAMED.to_owned(), "probe".to_owned())]));
    assert_eq!(places.of(RENAMED), Some("probe"));
    assert_eq!(places.of("probe"), None);
    assert_eq!(places.of("chat"), Some("chat"));
}

#[test]
fn the_old_id_of_a_followed_rename_reads_the_renamed_programs_place() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        host.apply(block(1, vec![rename()])).await.unwrap();
        let applied = host.apply(block(2, Vec::new())).await.unwrap();

        assert_eq!(applied.places.of(RENAMED), Some("probe"));
        assert_eq!(applied.places.of("probe"), Some("probe"));
        assert_eq!(applied.places.of("valset"), Some("valset"));
    });
}

#[test]
fn a_program_that_follows_renames_is_told_in_the_rename_block() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;

        host.apply(block(1, vec![follow(Vec::new()), rename()]))
            .await
            .unwrap();
        let applied = host.apply(block(2, Vec::new())).await.unwrap();

        let told: Vec<_> = applied
            .admissions
            .iter()
            .filter(|receipt| receipt.program == "probe")
            .collect();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(matches!(told[0].outcome, Outcome::Applied { .. }));
        assert!(host.programs().unwrap().contains_key(RENAMED));
        assert_eq!(
            value(&ask(&host, RENAMED, vec![get(RENAMED_AS)]).await.unwrap()),
            Some(abi::encode(&("probe".to_owned(), RENAMED.to_owned())))
        );
    });
}

#[test]
fn a_follower_refusing_loses_its_own_writes_and_the_rename_lands() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let number = account(&host, "probe").await;

        let refuse = follow(vec![set(b"k", b"lost"), Step::Fail("not yet".into())]);
        host.apply(block(1, vec![refuse, rename()])).await.unwrap();
        let applied = host.apply(block(2, Vec::new())).await.unwrap();

        let refusals: Vec<&str> = applied
            .admissions
            .iter()
            .filter(|receipt| matches!(receipt.outcome, Outcome::Rejected(_)))
            .map(|receipt| receipt.program.as_str())
            .collect();
        assert_eq!(refusals, ["probe"]);
        assert!(host.programs().unwrap().contains_key(RENAMED));
        assert_eq!(account(&host, RENAMED).await, number);
        assert_eq!(account(&host, "probe").await, None);
        assert_eq!(
            value(&ask(&host, RENAMED, vec![get(b"k")]).await.unwrap()),
            Some(b"v".to_vec())
        );

        let quiet = host.apply(block(3, Vec::new())).await.unwrap();
        assert!(quiet.admissions.is_empty(), "{:?}", quiet.admissions);
    });
}

#[test]
fn a_program_that_fills_a_role_holds_a_rename_it_refuses_and_one_that_fills_none_does_not() {
    const VALSET_RENAMED: &str = "owner/valset";
    deterministic::Runner::default().start(|context| async move {
        for (label, role) in [
            ("access", Some(role::ACCESS)),
            ("egress", Some(role::EGRESS)),
            ("none", None),
        ] {
            let dir = fixture_wasm::home();
            let mut host = found(context.child(label), dir.path()).await;
            let refuse = follow(vec![Step::Fail("not yet".into())]);
            let bind = role.map(|role| filled(role, "probe"));
            let sent = [refuse].into_iter().chain(bind).collect();
            host.apply(block(1, sent)).await.unwrap();
            let sent = vec![
                moved("valset", VALSET_RENAMED),
                filled(role::VALIDATORS, VALSET_RENAMED),
            ];
            host.apply(block(2, sent)).await.unwrap();
            host.apply(block(3, Vec::new())).await.unwrap();
            let programs = host.programs().unwrap();
            let holds = role.is_some();
            assert_eq!(programs.contains_key("valset"), holds, "{label}");
            assert_eq!(programs.contains_key(VALSET_RENAMED), !holds, "{label}");

            host.apply(block(4, vec![follow(Vec::new())]))
                .await
                .unwrap();
            host.apply(block(5, Vec::new())).await.unwrap();
            let programs = host.programs().unwrap();
            assert!(programs.contains_key(VALSET_RENAMED), "{label}");
        }
    });
}

#[test]
fn a_follower_that_never_ends_spends_neither_the_block_nor_what_another_follows_on() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut genesis = genesis();
        genesis
            .programs
            .push(founding("other", PROBE, abi::encode(&Vec::<Step>::new())));
        let mut host = Host::found(context, "net", dir.path(), block_id(0), genesis)
            .await
            .unwrap()
            .0;
        let (_, spins) = follow(vec![Step::Spin]);

        host.apply(block(
            1,
            vec![("other", spins), follow(Vec::new()), rename()],
        ))
        .await
        .unwrap();
        let applied = host.apply(block(2, Vec::new())).await.unwrap();

        let told: Vec<_> = ["other", "probe"]
            .iter()
            .flat_map(|name| applied.admissions.iter().filter(|told| told.program == *name))
            .collect();
        assert!(
            matches!(&told[0].outcome, Outcome::Rejected(refusal) if refusal.sentence == OUT_OF_FUEL),
            "{told:?}"
        );
        assert!(matches!(told[1].outcome, Outcome::Applied { .. }), "{told:?}");
        assert_eq!(
            value(&ask(&host, RENAMED, vec![get(RENAMED_AS)]).await.unwrap()),
            Some(abi::encode(&("probe".to_owned(), RENAMED.to_owned())))
        );
    });
}

#[test]
fn a_frame_and_a_query_to_the_old_id_reach_the_renamed_program() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        host.apply(block(1, vec![rename()])).await.unwrap();
        host.apply(block(2, Vec::new())).await.unwrap();

        let write = ("probe", abi::encode(&vec![set(b"k2", b"w")]));
        host.apply(block(3, vec![write])).await.unwrap();

        assert_eq!(
            value(&ask(&host, RENAMED, vec![get(b"k2")]).await.unwrap()),
            Some(b"w".to_vec())
        );
        assert_eq!(
            value(&ask(&host, "probe", vec![get(b"k2")]).await.unwrap()),
            Some(b"w".to_vec())
        );
    });
}

#[derive(Default)]
struct Told(Mutex<Vec<Cost>>);

impl Hears for Told {
    fn cost(&self, cost: Cost) {
        self.0.lock().unwrap().push(cost);
    }
}

#[test]
fn a_query_asked_under_the_old_id_is_counted_under_the_new_one() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        host.apply(block(1, vec![rename()])).await.unwrap();
        host.apply(block(2, Vec::new())).await.unwrap();

        let told = Told::default();
        let source = host.source().heard_by(&told);
        let request = abi::encode(&vec![get(b"k2")]);
        let origin = || Origin::External(SIGNER.to_vec());
        for asked in ["probe", RENAMED] {
            let once = source.queried(Layer::Confirmed, TIME, origin(), asked, request.clone());
            once.await.unwrap().answer.unwrap();
            let standing = source.watch(Layer::Confirmed, TIME, origin(), asked, request.clone());
            let (_, watched, _) = standing.await.unwrap();
            assert_eq!(watched.work.program, RENAMED, "standing, asked as {asked}");
        }
        let heard = told.0.into_inner().unwrap();
        let named: Vec<&str> = heard
            .iter()
            .map(|cost| cost.work.program.as_str())
            .collect();
        assert_eq!(named, [RENAMED, RENAMED]);
    });
}
