//! `$carrier`: a node's act reaches the role's program with the frame's own signer and account,
//! a payload that is no act is refused before any program runs, and a carrier read answers in
//! query mode.
use std::collections::BTreeSet;
use std::sync::Mutex;

use abi::Origin;
use abi::carrier::{self, halo::Listed};
use abi::kernel::validators;
use abi::role;
use abi::{Outcome, Receipt, reason};
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_halo as halo;
use fixture_wasm::{ACCESS, AWAITS, BLOBS as BLOBS_PROGRAM, HALO, IDENTITY, PROGRAMS, VALSET};
use host::{
    Applied, Block, BlockId, Cost, Founding, Genesis, Hears, Host, Layer, Limits, Submission, Tip,
    Written, written,
};

const SIGNER: &[u8] = b"signer";
const ACCOUNT: u64 = 1;
const TIME: u64 = 1_700_000_000;

type Ctx = deterministic::Context;

#[derive(Default)]
struct Told(Mutex<Vec<Cost>>);

impl Hears for Told {
    fn cost(&self, cost: Cost) {
        self.0.lock().unwrap().push(cost);
    }
}

fn founding(program: &str, code: &[u8], params: Vec<u8>, roles: &[&str]) -> Founding {
    Founding {
        program: program.to_owned(),
        code: code.to_vec(),
        params,
        roles: roles.iter().map(|role| (*role).to_owned()).collect(),
    }
}

fn genesis() -> Genesis {
    genesis_with(Vec::new())
}

fn genesis_with(more: Vec<Founding>) -> Genesis {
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
        ]
        .into_iter()
        .chain(more)
        .collect(),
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

fn register(owner: u64) -> Vec<u8> {
    abi::encode(&carrier::Act::Halo(carrier::halo::Act::Register { owner }))
}

fn node_row() -> Vec<u8> {
    [b"n/".as_slice(), SIGNER].concat()
}

fn listed(host: &Host<Ctx>) -> Option<Listed> {
    host.view(Layer::Confirmed)
        .get("halo", &node_row())
        .unwrap()
        .map(|bytes| abi::decode(&bytes).unwrap())
}

async fn found(context: Ctx, dir: &std::path::Path) -> Host<Ctx> {
    found_with(context, dir, genesis()).await
}

async fn found_with(context: Ctx, dir: &std::path::Path, genesis: Genesis) -> Host<Ctx> {
    Host::found(context, "net", dir, block_id(0), genesis)
        .await
        .unwrap()
        .0
}

fn only(applied: &Applied) -> &Receipt {
    let [receipt] = applied.submissions.as_slice() else {
        panic!("one submission, one receipt: {:?}", applied.submissions);
    };
    receipt
}

fn refused_by(receipt: &Receipt) -> (&str, &str) {
    let Outcome::Rejected(refusal) = &receipt.outcome else {
        panic!("applied where a refusal was expected: {receipt:?}");
    };
    (receipt.program.as_str(), refusal.reason.as_str())
}

#[test]
fn a_carrier_read_reaches_the_program_its_role_names_and_any_other_read_its_target() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let host = found(context.child("found"), dir.path()).await;
        let source = host.source();
        let account = carrier::Read::Identity(carrier::identity::Read::Account(SIGNER.to_vec()));
        let reached = source
            .reached(carrier::PROGRAM, &abi::encode(&account))
            .unwrap();
        assert_eq!(reached.program(), "identity");
        let direct = source.reached("identity", b"any payload").unwrap();
        assert_eq!(direct.program(), "identity");
        let link = carrier::Read::Crosspond(carrier::crosspond::Read::Link { link: 1 });
        let unfilled = source.reached(carrier::PROGRAM, &abi::encode(&link)).err();
        assert_eq!(
            unfilled.map(|refusal| refusal.reason),
            Some(reason::UNSUPPORTED.into())
        );
        let undecoded = source.reached(carrier::PROGRAM, &[0xff]).err();
        assert!(undecoded.is_some());
    });
}

async fn read(host: &Host<Ctx>, request: Vec<u8>) -> Result<carrier::Answer, String> {
    host.query(
        Layer::Confirmed,
        TIME,
        Origin::System,
        carrier::PROGRAM,
        request,
    )
    .await
    .unwrap()
    .map(|bytes| abi::decode(&bytes).unwrap())
    .map_err(|refusal| refusal.reason)
}

#[test]
fn a_carried_act_reaches_the_role_program_as_the_frame_s_own_signer() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        host.apply(block(1, carrier::PROGRAM, register(ACCOUNT)))
            .await
            .unwrap();
        let expected = Listed {
            owner: None,
            asks: Some(ACCOUNT),
        };
        assert_eq!(listed(&host), Some(expected));
    });
}

#[test]
fn a_carried_act_for_an_account_the_signer_does_not_hold_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let applied = host
            .apply(block(1, carrier::PROGRAM, register(ACCOUNT + 1)))
            .await
            .unwrap();
        assert_eq!(refused_by(only(&applied)), ("halo", reason::UNAUTHORIZED));
        assert_eq!(listed(&host), None);
    });
}

#[test]
fn a_payload_that_is_no_carrier_act_runs_no_program() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let root = host.store().root("halo").unwrap();
        let applied = host
            .apply(block(1, carrier::PROGRAM, vec![0xff, 0xff]))
            .await
            .unwrap();
        assert_eq!(refused_by(only(&applied)).0, carrier::PROGRAM);
        assert_eq!(host.store().root("halo").unwrap(), root);
    });
}

#[test]
fn a_carried_act_goes_through_the_access_check_as_an_op_does() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let access = founding("access", ACCESS, Vec::new(), &[role::ACCESS]);
        let genesis = genesis_with(vec![access]);
        let mut host = found_with(context.child("found"), dir.path(), genesis).await;
        let applied = host
            .apply(block(1, carrier::PROGRAM, register(ACCOUNT)))
            .await
            .unwrap();
        assert_eq!(refused_by(only(&applied)), ("halo", reason::UNSUPPORTED));
        assert_eq!(listed(&host), None);
    });
}

#[test]
fn the_role_program_s_own_op_bytes_are_not_a_carrier_act() {
    let op = abi::encode(&halo::Op::Register { owner: ACCOUNT });
    assert!(abi::decode::<carrier::Act>(&op).is_err());
}

#[test]
fn a_carrier_read_answers_from_the_role_program() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        host.apply(block(1, carrier::PROGRAM, register(ACCOUNT)))
            .await
            .unwrap();
        let asked = carrier::Read::Halo(carrier::halo::Read::Node {
            key: SIGNER.to_vec(),
        });
        let answer = read(&host, abi::encode(&asked)).await.unwrap();
        let expected = carrier::halo::Answer::Node(Some(Listed {
            owner: None,
            asks: Some(ACCOUNT),
        }));
        assert_eq!(answer, carrier::Answer::Halo(expected));
        assert!(read(&host, vec![0xff]).await.is_err());
    });
}

#[test]
fn what_a_role_answers_the_node_is_moved_by_the_rows_it_read_and_by_no_other() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let asked = carrier::Read::Halo(carrier::halo::Read::Node {
            key: SIGNER.to_vec(),
        });
        let told = Told::default();
        let answered = host.source().heard_by(&told).carried(TIME, asked).await;
        let (answer, reads) = answered.unwrap();
        assert!(answer.is_ok());
        let heard = std::mem::take(&mut *told.0.lock().unwrap());
        let of: Vec<&str> = heard
            .iter()
            .map(|cost| cost.work.program.as_str())
            .collect();
        assert_eq!(
            of,
            ["halo"],
            "the node's own ask is told as the role's program ran it"
        );
        assert!(heard[0].fuel > 0);
        let unread = BTreeSet::from([b"unread".to_vec()]);
        assert!(!reads.touched(&Written::from([("halo".to_owned(), unread)])));
        let applied = host
            .apply(block(1, carrier::PROGRAM, register(ACCOUNT)))
            .await
            .unwrap();
        assert!(reads.touched(&written(&applied.writes)));
    });
}
