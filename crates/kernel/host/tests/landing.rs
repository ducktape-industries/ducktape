//! The kernel reads the roster from the programs role only where it can have changed: at the
//! height the role says a change lands, and at the block after one that wrote the role's state.
use abi::kernel::validators;
use abi::role;
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_probe::Step;
use fixture_programs::Change;
use fixture_wasm::{
    ACCESS, AWAITS, BLOBS as BLOBS_PROGRAM, HALO, IDENTITY, PROBE, PROGRAMS, VALSET,
};
use halo_contract as halo;
use host::{Block, BlockId, Founding, Genesis, Host, Limits, Submission, Tip};

const SIGNER: &[u8] = b"signer";
const TIME: u64 = 1_700_000_000;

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
            founding("probe", PROBE, abi::encode(&Vec::<Step>::new())),
            founding(
                "halo",
                HALO,
                abi::encode(&halo::Genesis {
                    lanes: Vec::new(),
                    grants: Vec::new(),
                }),
            ),
            founding("access", ACCESS, Vec::new()),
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

fn leave(program: &str, height: u64, told: bool) -> (&'static str, Vec<u8>) {
    let change = Change::Leave {
        program: program.into(),
        height,
        told,
    };
    ("programs", abi::encode(&change))
}

async fn found(context: Ctx, dir: &std::path::Path) -> Host<Ctx> {
    Host::found(context, "net", dir, block_id(0), genesis())
        .await
        .unwrap()
        .0
}

fn runs(host: &Host<Ctx>, program: &str) -> bool {
    host.programs().unwrap().contains_key(program)
}

#[test]
fn a_change_the_programs_role_says_lands_is_taken_at_its_height() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;

        host.apply(block(1, vec![leave("probe", 4, true)]))
            .await
            .unwrap();
        host.apply(block(2, Vec::new())).await.unwrap();
        host.apply(block(3, Vec::new())).await.unwrap();
        assert!(runs(&host, "probe"), "probe runs before its change lands");

        host.apply(block(4, Vec::new())).await.unwrap();
        assert!(
            !runs(&host, "probe"),
            "probe leaves at the height the role named"
        );
    });
}

#[test]
fn a_change_the_programs_role_does_not_say_lands_waits_for_the_roles_next_write() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path()).await;

        host.apply(block(1, vec![leave("probe", 3, false)]))
            .await
            .unwrap();
        for height in 2..=5 {
            host.apply(block(height, Vec::new())).await.unwrap();
        }
        assert!(runs(&host, "probe"), "no quiet block read the roster again");

        host.apply(block(6, vec![leave("elsewhere", 1_000, false)]))
            .await
            .unwrap();
        host.apply(block(7, Vec::new())).await.unwrap();
        assert!(
            !runs(&host, "probe"),
            "the role's write made the next block read it"
        );
    });
}
