//! The kernel's asks of its roles: from `KERNEL_FROM` they go as `ProgramCall::Kernel` and
//! `KernelRead`, below it as the `Execute` and `Query` bytes the roles' interfaces carried, and a
//! block applies to the same state either way.
use abi::carrier;
use abi::kernel::validators;
use abi::role;
use abi::{Outcome, Receipt, Root};
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_wasm::{AWAITS, BLOBS as BLOBS_PROGRAM, HALO, IDENTITY, PROGRAMS, VALSET};
use halo_contract as halo;
use host::{Block, BlockId, Founding, Genesis, Host, Limits, Submission, Tip};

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
    let halo = halo::Genesis {
        lanes: Vec::new(),
        codes: Vec::new(),
        grants: Vec::new(),
    };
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
        ],
        views: Vec::new(),
        hooks: Vec::new(),
        limits: Limits::default(),
        epoch_length: 1_000,
        time: TIME,
        member_cap: 16,
        namespaces: Vec::new(),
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
            height: height - 1,
            id: block_id(height - 1),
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

async fn found(context: Ctx, dir: &std::path::Path) -> Host<Ctx> {
    Host::found(context, "net", dir, block_id(0), genesis())
        .await
        .unwrap()
        .0
}

async fn applied(host: &mut Host<Ctx>) -> Vec<Receipt> {
    let register = abi::encode(&halo::Op::Register { owner: ACCOUNT });
    let first = host.apply(block(1, "halo", register)).await.unwrap();
    let act = carrier::Act::Halo(carrier::halo::Act::Register { owner: ACCOUNT });
    let second = host
        .apply(block(2, carrier::PROGRAM, abi::encode(&act)))
        .await
        .unwrap();
    [first.submissions, second.submissions].concat()
}

fn run(kernel_from: Option<u64>) -> (Vec<Receipt>, Root) {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;
        if let Some(height) = kernel_from {
            host.set_kernel_from(height);
        }
        let receipts = applied(&mut host).await;
        (receipts, host.root().unwrap())
    })
}

#[test]
fn a_block_applies_alike_below_and_from_the_kernel_activation() {
    let below = run(Some(u64::MAX));
    let from = run(None);
    assert!(
        matches!(from.0[1].outcome, Outcome::Applied { .. }),
        "{:?}",
        from.0[1]
    );
    assert_eq!(below, from);
}
