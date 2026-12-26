//! Below the version that changed it, a block does what it did when it was first applied: a
//! validators build that answers nothing lands and stops the epoch's close, a program that refuses
//! to follow a rename holds it, a rename ends the frames the program had parked, new code is not told
//! of its upgrade, and programs that need each other land one by one.
use abi::kernel::programs::Entry;
use abi::version::Version;
use abi::{HashKind, HostOp, Scan, role};
use blob::contract as blobs;
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_awaiter::Plan;
use fixture_oracle::Ask;
use fixture_probe::{RENAMES, Step, UPGRADED_FROM, UPGRADES};
use fixture_programs::Change;
use fixture_wasm::PROBE_BATCH;

use super::upgrade::{Ctx, TIME, block_id, founded, founded_at, genesis, submission};
use crate::{Applied, Block, CODE_KIND, Error, Host, Layer, PARKED, Result};

pub(super) async fn apply(
    host: &mut Host<Ctx>,
    height: u64,
    sent: Vec<(&str, Vec<u8>)>,
) -> Result<Applied> {
    let submissions = sent
        .into_iter()
        .map(|(target, payload)| submission(height, target, payload))
        .collect();
    let block = Block {
        height,
        id: block_id(height),
        time: TIME + height,
        submissions,
    };
    host.apply(block).await
}

#[test]
fn a_validators_build_that_answers_nothing_lands_and_no_block_closes_the_epoch() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = founded(context.child("founded"), dir.path()).await;
        let probe = host.programs().unwrap()["probe"];
        let set = Change::Set(Entry {
            program: "valset".into(),
            code: probe,
            params: Vec::new(),
        });
        apply(&mut host, 1, vec![("programs", abi::encode(&set))])
            .await
            .unwrap();
        apply(&mut host, 2, Vec::new()).await.unwrap();
        assert_eq!(host.programs().unwrap()["valset"], probe);
        let closing = apply(&mut host, 3, Vec::new()).await;
        assert!(matches!(closing, Err(Error::Corrupt(_))), "{closing:?}");
    });
}

fn refuse_renames() -> Step {
    Step::Op(HostOp::Set {
        key: RENAMES.to_vec(),
        value: abi::encode(&vec![Step::Fail("not yet".into())]),
    })
}

#[test]
fn a_blob_the_blobs_program_claims_stays_while_the_role_names_the_id_its_rename_waits_for() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = founded(context.child("founded"), dir.path()).await;
        let body = b"uploaded".to_vec();
        let upload = blobs::Entry::of(&blob::frame("chunk", &body).unwrap()).unwrap();
        let id = upload.id;
        let keep = Step::Op(HostOp::put(HashKind::Sha256, "chunk".into(), body, None));
        let put = blobs::Op::Put {
            blobs: vec![upload],
        };
        let sent = vec![
            ("probe", abi::encode(&vec![keep])),
            ("blobs", abi::encode(&put)),
        ];
        apply(&mut host, 1, sent).await.unwrap();
        let rename = Change::Rename {
            from: "blobs".into(),
            to: "owner/blobs".into(),
        };
        let fill = Change::Fill {
            role: role::BLOBS.into(),
            program: Some("owner/blobs".into()),
        };
        let sent = vec![
            ("probe", abi::encode(&vec![refuse_renames()])),
            ("programs", abi::encode(&rename)),
            ("programs", abi::encode(&fill)),
        ];
        apply(&mut host, 2, sent).await.unwrap();
        apply(&mut host, 3, Vec::new()).await.unwrap();
        assert_eq!(host.role(role::BLOBS).unwrap(), "owner/blobs");
        assert!(host.programs().unwrap().contains_key("blobs"));
        let let_go = vec![Step::Op(HostOp::BlobRelease(id))];
        apply(&mut host, 4, vec![("probe", abi::encode(&let_go))])
            .await
            .unwrap();
        assert!(host.blobs().has(&id).unwrap());
    });
}

#[test]
fn a_rename_ends_the_frames_the_program_had_parked() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = founded(context.child("founded"), dir.path()).await;
        let waits = Plan {
            target: "oracle".into(),
            acting: None,
            carried: false,
            asks: vec![abi::encode(&Ask::Later)],
            together: false,
            kept: 0,
            fail: false,
            spin: false,
        };
        let rename = Change::Rename {
            from: "awaiter".into(),
            to: "owner/awaiter".into(),
        };
        let parked = |host: &Host<Ctx>| {
            host.view(Layer::Confirmed)
                .scan(PARKED, &Scan::prefix(b"frame/"))
                .unwrap()
                .len()
        };
        apply(&mut host, 1, vec![("awaiter", abi::encode(&waits))])
            .await
            .unwrap();
        assert_eq!(parked(&host), 1);
        apply(&mut host, 2, vec![("programs", abi::encode(&rename))])
            .await
            .unwrap();
        apply(&mut host, 3, Vec::new()).await.unwrap();
        assert!(host.programs().unwrap().contains_key("owner/awaiter"));
        assert_eq!(parked(&host), 0);
    });
}

#[test]
fn a_program_that_refuses_to_follow_a_rename_holds_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = founded(context.child("founded"), dir.path()).await;
        let rename = Change::Rename {
            from: "probe".into(),
            to: "owner/probe".into(),
        };
        let sent = vec![
            ("probe", abi::encode(&vec![refuse_renames()])),
            ("programs", abi::encode(&rename)),
        ];
        apply(&mut host, 1, sent).await.unwrap();
        for height in 2..4 {
            apply(&mut host, height, Vec::new()).await.unwrap();
            assert!(host.programs().unwrap().contains_key("probe"));
        }
    });
}

#[test]
fn new_code_is_told_of_its_upgrade_only_from_the_version_that_tells_it() {
    deterministic::Runner::default().start(|context| async move {
        for (label, version, told) in [
            ("untold", Version::Told, false),
            ("told", Version::Upgraded, true),
        ] {
            let dir = fixture_wasm::home();
            let founding = founded_at(context.child(label), dir.path(), genesis(), version);
            let mut host = founding.await;
            let steps = vec![
                Step::Op(HostOp::BlobPutAlone {
                    hash: HashKind::Sha256,
                    kind: CODE_KIND.to_owned(),
                    body: PROBE_BATCH.to_vec(),
                }),
                Step::Op(HostOp::Set {
                    key: UPGRADES.to_vec(),
                    value: abi::encode(&Vec::<Step>::new()),
                }),
            ];
            let framed = blob::frame(CODE_KIND, PROBE_BATCH).unwrap();
            let code = blob::id_of(HashKind::Sha256, &framed).unwrap();
            let set = Change::Set(Entry {
                program: "probe".into(),
                code,
                params: Vec::new(),
            });
            let sent = vec![
                ("probe", abi::encode(&steps)),
                ("programs", abi::encode(&set)),
            ];
            apply(&mut host, 1, sent).await.unwrap();
            apply(&mut host, 2, Vec::new()).await.unwrap();
            assert_eq!(host.programs().unwrap()["probe"], code, "{label}");
            let view = host.view(Layer::Confirmed);
            let from = view.get("probe", UPGRADED_FROM).unwrap();
            assert_eq!(from.is_some(), told, "{label}");
        }
    });
}

#[test]
fn programs_said_to_need_each_other_land_as_one_only_from_the_version_that_asks() {
    deterministic::Runner::default().start(|context| async move {
        for (label, version, as_one) in [
            ("alone", Version::Rooted, false),
            ("as_one", Version::AsOne, true),
        ] {
            let dir = fixture_wasm::home();
            let founding = founded_at(context.child(label), dir.path(), genesis(), version);
            let mut host = founding.await;
            let before = host.programs().unwrap()["awaiter"];
            let probe = host.programs().unwrap()["probe"];
            let held_by_nobody = blob::id_of(HashKind::Sha256, b"held by nobody").unwrap();
            let set = |program: &str, code| {
                Change::Set(Entry {
                    program: program.into(),
                    code,
                    params: Vec::new(),
                })
            };
            let both = vec!["awaiter".to_owned(), "oracle".to_owned()];
            let changes = [
                set("awaiter", probe),
                set("oracle", held_by_nobody),
                Change::LandAsOne(vec![both]),
            ];
            let sent = changes.map(|change| ("programs", abi::encode(&change)));
            apply(&mut host, 1, sent.into()).await.unwrap();
            apply(&mut host, 2, Vec::new()).await.unwrap();
            let runs = if as_one { before } else { probe };
            assert_eq!(host.programs().unwrap()["awaiter"], runs, "{label}");
        }
    });
}
