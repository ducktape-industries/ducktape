//! A one-validator network founded at the oldest version applies every block through the vote
//! that adopts the current version and past later epoch closes, restarted or not. Before that
//! version it reads every scheme the last stable does, and is given code that does not load.
use std::path::Path;

use abi::bulk::{self, Bulk};
use abi::kernel::programs::Entry;
use abi::kernel::validators;
use abi::session::{Event, Input, Log, Sent, Session, Tick};
use abi::{BlobId, CryptoOp, HashKind, HostOp, Outcome, Scheme, carrier, reason, role};
use commonware_cryptography::Digestible as _;
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_probe::Step;
use fixture_programs::Change;
use fixture_wasm::{AWAITS, BLOBS as BLOBS_PROGRAM, HALO, IDENTITY, PROBE, PROGRAMS, VALSET};
use halo_contract as halo;
use valset_contract::protocol::{Adoption, CHANGES, LATEST, Upgrade};

use crate::protocol::{
    self, Activation, CURRENT, Execution, OLDEST, Recovery, RulesBundle, governing,
};
use crate::{
    Block, BlockId, CODE_KIND, Founding, Genesis, Host, Layer, Limits, Submission, Tip, namespace,
};

const NETWORK: &str = "net";
const SIGNER: &[u8] = b"signer";
pub(super) const TIME: u64 = 1_700_000_000;
const EPOCH: u64 = 4;
const VOTED: u64 = 1;
const UNLOADABLE_SET: u64 = 3;
const ACTIVE: u64 = 5;
const LAST: u64 = 13;
const PLAIN: &[u8] = b"plain";
const BULKED: &[u8] = b"bulked";
const NO_WASM: &[u8] = b"no wasm";
const VERIFIED: &[u8] = b"verified";

const RESTARTS: [(u64, &str); 6] = [
    (VOTED, "voted"),
    (3, "epoch_closed"),
    (4, "epoch_opened"),
    (ACTIVE, "active"),
    (7, "active_epoch_closed"),
    (12, "later_epoch_opened"),
];

pub(super) type Ctx = deterministic::Context;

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
        grants: Vec::new(),
    };
    Genesis {
        network: NETWORK.as_bytes().to_vec(),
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
                abi::encode(&vec![(SIGNER.to_vec(), 1u64)]),
                &[role::IDENTITY],
            ),
            founding("blobs", BLOBS_PROGRAM, Vec::new(), &[role::BLOBS]),
            founding("awaits", AWAITS, Vec::new(), &[role::AWAITS]),
            founding("halo", HALO, abi::encode(&halo), &[role::HALO]),
            founding("probe", PROBE, abi::encode(&Vec::<Step>::new()), &[]),
            founding("spare", PROBE, abi::encode(&Vec::<Step>::new()), &[]),
        ],
        views: Vec::new(),
        hooks: Vec::new(),
        limits: Limits::default(),
        epoch_length: EPOCH,
        time: TIME,
        member_cap: 16,
        namespaces: Vec::new(),
        queries: validators::QueryPolicy::Signed,
    }
}

fn genesis_id() -> BlockId {
    chain_frame::block::Block::founded(NETWORK.as_bytes(), TIME, OLDEST, EPOCH)
        .digest()
        .0
}

fn recovery() -> Recovery {
    let mut recovery = Recovery::founding(&genesis(), genesis_id()).unwrap();
    recovery.bundle = RulesBundle::Created(protocol::Founding {
        genesis: genesis_id(),
        epoch_length: EPOCH,
        version: OLDEST,
    });
    recovery
}

pub(super) fn block_id(height: u64) -> BlockId {
    if height == 0 {
        return genesis_id();
    }
    let mut id = [0u8; 32];
    id[..8].copy_from_slice(&height.to_be_bytes());
    id
}

pub(super) fn submission(height: u64, target: &str, payload: Vec<u8>) -> Submission {
    let anchored = height - 1;
    Submission {
        signer: SIGNER.to_vec(),
        anchor: Tip {
            height: anchored,
            id: block_id(anchored),
        },
        salt: Some(height),
        target: target.to_owned(),
        payload,
        client: None,
    }
}

fn set(key: &[u8], height: u64) -> Vec<u8> {
    abi::encode(&vec![Step::Op(HostOp::Set {
        key: key.to_vec(),
        value: abi::encode(&height),
    })])
}

fn verify_slh_dsa(height: u64) -> Vec<u8> {
    abi::encode(&vec![
        Step::Op(HostOp::Set {
            key: VERIFIED.to_vec(),
            value: abi::encode(&height),
        }),
        Step::Op(HostOp::Crypto(CryptoOp::Verify {
            scheme: Scheme::SlhDsaSha2_192s,
            key: vec![1; 48],
            namespace: Vec::new(),
            message: Vec::new(),
            signature: Vec::new(),
        })),
    ])
}

fn commit_with_slh_dsa() -> Vec<u8> {
    let sent = Sent {
        seq: 0,
        body: Vec::new(),
        scheme: Scheme::SlhDsaSha2_192s,
        key: vec![1; 48],
        proof: Vec::new(),
    };
    let log = Log {
        session: Session {
            program: "probe".into(),
            room: "room".into(),
        },
        code: BlobId::Sha256([1; 32]),
        from: 1,
        to: 1,
        snapshot: Vec::new(),
        present: Vec::new(),
        ticks: vec![Tick {
            tick: 1,
            inputs: vec![Input {
                account: 1,
                event: Event::Sent(sent),
            }],
            root: abi::Root([0; 32]),
        }],
    };
    abi::encode(&carrier::Act::Sessions(carrier::sessions::Act::Commit(log)))
}

fn upgrade() -> Vec<u8> {
    let adoption = Adoption {
        at: VOTED,
        upgrade: Upgrade {
            previous: Activation {
                version: OLDEST,
                from: 0,
            },
            next: Activation {
                version: CURRENT,
                from: ACTIVE,
            },
        },
    };
    let motion = fixture_valset::Motion::Write {
        rows: vec![
            (CHANGES.key(&ACTIVE), abi::encode(&adoption)),
            (LATEST.key(), abi::encode(&ACTIVE)),
        ],
    };
    abi::encode(&fixture_valset::Op::Vote(motion))
}

fn code_of(body: &[u8]) -> BlobId {
    let framed = blob::frame(CODE_KIND, body).unwrap();
    blob::id_of(HashKind::Sha256, &framed).unwrap()
}

fn put_unloadable() -> Vec<u8> {
    abi::encode(&vec![Step::Op(HostOp::BlobPutAlone {
        hash: HashKind::Sha256,
        kind: CODE_KIND.to_owned(),
        body: NO_WASM.to_vec(),
    })])
}

fn set_unloadable() -> Vec<u8> {
    abi::encode(&Change::Set(Entry {
        program: "spare".into(),
        code: code_of(NO_WASM),
        params: Vec::new(),
    }))
}

fn block(height: u64) -> Block {
    let bulk = Bulk {
        steps: vec![bulk::Step {
            target: "probe".to_owned(),
            payload: set(BULKED, height),
            fills: Vec::new(),
        }],
    };
    let mut submissions = vec![
        submission(height, "probe", set(PLAIN, height)),
        submission(height, bulk::PROGRAM, abi::encode(&bulk)),
        submission(height, "probe", verify_slh_dsa(height)),
        submission(height, carrier::PROGRAM, commit_with_slh_dsa()),
    ];
    if height == VOTED {
        submissions.push(submission(height, "valset", upgrade()));
        submissions.push(submission(height, "probe", put_unloadable()));
    }
    if height == UNLOADABLE_SET {
        submissions.push(submission(height, "programs", set_unloadable()));
    }
    Block {
        height,
        id: block_id(height),
        time: TIME + height,
        submissions,
    }
}

fn stored(host: &Host<Ctx>, key: &[u8]) -> Option<u64> {
    host.view(Layer::Confirmed)
        .get("probe", key)
        .unwrap()
        .map(|value| abi::decode(&value).unwrap())
}

fn runs_every_height_its_decisions_govern(host: &Host<Ctx>) {
    let tip = host.height().unwrap();
    let governed = (tip + 1..)
        .take_while(|height| governing(*height, EPOCH).is_none_or(|decided| decided <= tip));
    for height in governed {
        let version = if height < ACTIVE { OLDEST } else { CURRENT };
        assert_eq!(
            host.schedule().execution(height).unwrap(),
            Execution::Version(version),
            "height {height} at tip {tip}"
        );
    }
}

async fn applied(host: &mut Host<Ctx>, height: u64) -> [u8; 32] {
    let applied = host.apply(block(height)).await.unwrap();
    let [plain, bulked, verified, committed, others @ ..] = applied.submissions.as_slice() else {
        panic!("block {height} dropped a submission");
    };
    for receipt in others.iter().chain([plain, verified]) {
        let ran = matches!(receipt.outcome, Outcome::Applied { .. });
        assert!(ran, "block {height}: {receipt:?}");
    }
    assert_eq!(stored(host, PLAIN), Some(height));
    assert_eq!(stored(host, VERIFIED), Some(height));
    match &bulked.outcome {
        Outcome::Rejected(refusal) => {
            assert!(height < ACTIVE, "block {height}: {refusal}");
            assert_eq!(refusal.reason, reason::UNKNOWN_PROGRAM);
            assert_eq!(stored(host, BULKED), None);
        }
        Outcome::Applied { .. } => {
            assert!(height >= ACTIVE, "block {height} ran a bulk");
            assert_eq!(stored(host, BULKED), Some(height));
        }
    }
    let Outcome::Rejected(refusal) = &committed.outcome else {
        panic!("block {height} committed a session no program holds");
    };
    let unread = refusal.sentence.starts_with("Unexpected variant tag");
    assert!(!unread, "block {height}: {refusal}");
    applied.root.0
}

pub(super) async fn founded(context: Ctx, dir: &Path) -> Host<Ctx> {
    let founding = Host::found_in(context, NETWORK, dir, genesis_id(), genesis(), OLDEST);
    let (host, _) = Box::pin(founding).await.unwrap();
    recovery().install(dir).unwrap();
    host
}

async fn reopened(context: Ctx, dir: &Path) -> Host<Ctx> {
    let proof = Recovery::read(dir).unwrap().verify().unwrap();
    Host::recover(context, NETWORK, dir, Some(proof), TIME)
        .await
        .unwrap()
}

async fn chain(context: Ctx, restarts: &[(u64, &'static str)]) -> Vec<[u8; 32]> {
    let dir = tempfile::tempdir().unwrap();
    let mut host = founded(context.child("founded"), dir.path()).await;
    runs_every_height_its_decisions_govern(&host);
    let mut roots = Vec::new();
    for height in 1..=LAST {
        roots.push(applied(&mut host, height).await);
        let restart = restarts.iter().find(|(at, _)| *at == height);
        if let Some((_, label)) = restart {
            drop(host);
            host = reopened(context.child(label), dir.path()).await;
        }
        runs_every_height_its_decisions_govern(&host);
    }
    assert_eq!(host.programs().unwrap()["spare"], code_of(PROBE));
    let kept = host
        .view(Layer::Confirmed)
        .get(crate::NETWORK, &namespace::unadmitted("spare"))
        .unwrap();
    assert!(kept.is_some());
    let seated = host.epoch_validators(LAST / EPOCH).unwrap();
    assert_eq!(seated, Some(vec![b"v1".to_vec()]));
    roots
}

#[test]
fn a_network_founded_at_the_oldest_version_runs_on_past_its_upgrade_restarted_or_not() {
    let unbroken = deterministic::Runner::default().start(|context| chain(context, &[]));
    let restarted = deterministic::Runner::default().start(|context| chain(context, &RESTARTS));
    assert_eq!(unbroken.len() as u64, LAST);
    assert_eq!(unbroken, restarted);
}
