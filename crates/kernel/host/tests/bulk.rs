//! `$bulk`: steps run in order on one frame as one signer, an earlier step's output fills a later
//! step's payload, and a refused step leaves nothing of the bulk behind.
use std::path::Path;

use abi::bulk::{self, Bulk, Fill, Step};
use abi::kernel::validators;
use abi::{HostOp, Outcome, Receipt, carrier, reason, role};
use commonware_runtime::{Runner as _, deterministic};
use fixture_halo as halo;
use fixture_probe::Step as Script;
use fixture_wasm::{AWAITS, BLOBS as BLOBS_PROGRAM, HALO, IDENTITY, PROBE, PROGRAMS, VALSET};
use host::{Applied, Block, BlockId, Founding, Genesis, Host, Layer, Limits, Submission, Tip};

const SIGNER: &[u8] = b"signer";
const ACCOUNT: u64 = 1;
const TIME: u64 = 1_700_000_000;

type Ctx = deterministic::Context;

fn founding(program: &str, code: &[u8], params: Vec<u8>, roles: &[&str]) -> Founding {
    Founding {
        program: program.to_owned(),
        code: code.to_vec(),
        params,
        roles: roles.iter().map(|role| (*role).to_owned()).collect(),
    }
}

fn genesis() -> Genesis {
    let halo = halo::Genesis { lanes: Vec::new() };
    Genesis {
        network: b"net".to_vec(),
        validators: vec![validators::Member {
            key: b"v1".to_vec(),
            address: Some("v1:1".into()),
            halo: "v1:1".into(),
        }],
        programs: vec![
            founding("programs", PROGRAMS, Vec::new(), &[role::PROGRAMS]),
            founding("valset", VALSET, Vec::new(), &[role::VALIDATORS]),
            founding(
                "identity",
                IDENTITY,
                abi::encode(&vec![(SIGNER.to_vec(), ACCOUNT)]),
                &[role::IDENTITY],
            ),
            founding("blobs", BLOBS_PROGRAM, Vec::new(), &[role::BLOBS]),
            founding("awaits", AWAITS, Vec::new(), &[role::AWAITS]),
            founding("halo", HALO, abi::encode(&halo), &[role::HALO]),
            founding("probe", PROBE, abi::encode(&Vec::<Script>::new()), &[]),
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

fn block(height: u64, target: &str, payload: Vec<u8>) -> Block {
    let submission = Submission {
        signer: SIGNER.to_vec(),
        anchor: Tip {
            height: 0,
            id: block_id(0),
        },
        salt: Some(height),
        target: target.to_owned(),
        payload,
        client: None,
    };
    Block {
        height,
        id: block_id(height),
        time: TIME + height,
        submissions: vec![submission],
    }
}

fn set(key: &[u8], value: Vec<u8>) -> Vec<u8> {
    abi::encode(&vec![Script::Op(HostOp::Set {
        key: key.to_vec(),
        value,
    })])
}

fn step(payload: Vec<u8>, fills: Vec<Fill>) -> Step {
    Step {
        target: "probe".to_owned(),
        payload,
        fills,
    }
}

fn stored(host: &Host<Ctx>, key: &[u8]) -> Option<Vec<u8>> {
    host.view(Layer::Confirmed).get("probe", key).unwrap()
}

fn only(applied: &Applied) -> &Receipt {
    assert_eq!(applied.submissions.len(), 1);
    &applied.submissions[0]
}

async fn found(context: Ctx, dir: &Path) -> Host<Ctx> {
    Host::found(context, "net", dir, block_id(0), genesis())
        .await
        .unwrap()
        .0
}

#[test]
fn a_later_step_takes_an_earlier_steps_whole_output_where_its_fill_says() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path()).await;
        let first = set(b"first", b"one".to_vec());
        let alone = host
            .apply(block(1, "probe", first.clone()))
            .await
            .unwrap();
        let output = match &only(&alone).outcome {
            Outcome::Applied { output } => output.clone(),
            refused => panic!("the probe refused its set: {refused:?}"),
        };
        let low = set(b"copied", vec![0x00; output.len()]);
        let high = set(b"copied", vec![0xff; output.len()]);
        let at = low.iter().zip(&high).position(|(a, b)| a != b).unwrap();
        let fill = Fill {
            step: 0,
            len: output.len() as u32,
            at: at as u32,
        };
        let bulked = Bulk {
            steps: vec![step(first, Vec::new()), step(low, vec![fill])],
        };
        let applied = host
            .apply(block(2, bulk::PROGRAM, abi::encode(&bulked)))
            .await
            .unwrap();
        let receipt = only(&applied);
        assert_eq!(receipt.program, bulk::PROGRAM);
        assert_eq!(receipt.nested.len(), 2);
        let outputs: Vec<Vec<u8>> = match &receipt.outcome {
            Outcome::Applied { output } => abi::decode(output).unwrap(),
            refused => panic!("the bulk was refused: {refused:?}"),
        };
        assert_eq!(outputs, vec![output.clone(), output.clone()]);
        assert_eq!(stored(&host, b"copied"), Some(output));
    });
}

#[test]
fn a_refused_step_leaves_nothing_of_the_bulk_and_names_itself() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path()).await;
        let refusing = abi::encode(&vec![Script::Fail("no".into())]);
        let bulked = Bulk {
            steps: vec![
                step(set(b"kept", b"yes".to_vec()), Vec::new()),
                step(refusing, Vec::new()),
            ],
        };
        let applied = host
            .apply(block(1, bulk::PROGRAM, abi::encode(&bulked)))
            .await
            .unwrap();
        let receipt = only(&applied);
        assert_eq!(receipt.nested.len(), 2);
        let Outcome::Rejected(refusal) = &receipt.outcome else {
            panic!("a refused step applied the bulk: {:?}", receipt.outcome);
        };
        assert!(refusal.sentence.starts_with("step 1"), "{refusal}");
        assert_eq!(stored(&host, b"kept"), None);
    });
}

#[test]
fn a_step_naming_the_kernel_is_refused_before_any_program_runs() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path()).await;
        let bulked = Bulk {
            steps: vec![
                step(set(b"kept", b"yes".to_vec()), Vec::new()),
                Step {
                    target: carrier::PROGRAM.to_owned(),
                    payload: Vec::new(),
                    fills: Vec::new(),
                },
            ],
        };
        let applied = host
            .apply(block(1, bulk::PROGRAM, abi::encode(&bulked)))
            .await
            .unwrap();
        let receipt = only(&applied);
        let Outcome::Rejected(refusal) = &receipt.outcome else {
            panic!("a kernel step applied: {:?}", receipt.outcome);
        };
        assert_eq!(refusal.reason, reason::INVALID_INPUT);
        assert_eq!(stored(&host, b"kept"), None);
    });
}
