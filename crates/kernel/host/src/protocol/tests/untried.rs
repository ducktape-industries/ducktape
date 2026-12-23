//! Below the version that changed it, a block does what it did when it was first applied: a
//! validators build that answers nothing lands and stops the epoch's close, a program that refuses
//! to follow a rename holds it, and a rename ends the frames the program had parked.
use abi::kernel::programs::Entry;
use abi::{HashKind, HostOp, Scan, role};
use blob::contract as blobs;
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_awaiter::Plan;
use fixture_oracle::Ask;
use fixture_probe::{RENAMES, Step};
use fixture_programs::Change;

use super::upgrade::{Ctx, TIME, block_id, founded, submission};
use crate::{Applied, Block, Error, Host, Layer, PARKED, Result};

async fn apply(host: &mut Host<Ctx>, height: u64, sent: Vec<(&str, Vec<u8>)>) -> Result<Applied> {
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
        let dir = tempfile::tempdir().unwrap();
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
        let dir = tempfile::tempdir().unwrap();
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
        let dir = tempfile::tempdir().unwrap();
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
        let dir = tempfile::tempdir().unwrap();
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
