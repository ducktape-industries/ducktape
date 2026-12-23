//! A branch of a network's state: the same rows at the same tip under a network id of its own,
//! every commitment empty, the first parent named, its layout kept and its own protocol record.
use std::collections::BTreeSet;
use std::path::Path;

use abi::kernel::validators;
use abi::role;
use abi::{Entry, Message, Outcome, Scan};
use commonware_cryptography::Digestible as _;
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_probe::Step;
use fixture_relay::Script;
use fixture_wasm::{
    ACCESS, AWAITS, BLOBS as BLOBS_PROGRAM, HALO, IDENTITY, PROBE, PROGRAMS, RELAY, VALSET,
};
use halo_contract as halo;
use host::protocol::{CURRENT, Recovery};
use host::{Block, BlockId, Error, Founding, Genesis, Host, Layer, Limits, SPENT, Submission, Tip};

const SIGNER: &[u8] = b"signer";
const TIME: u64 = 1_700_000_000;
const EPOCH: u64 = 1_000;
const FORKED: u64 = 3;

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

fn genesis(network: &[u8]) -> Genesis {
    Genesis {
        network: network.to_vec(),
        queries: validators::QueryPolicy::Signed,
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
            founding("ping", RELAY, Vec::new()),
            founding("pong", RELAY, Vec::new()),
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
        epoch_length: EPOCH,
        time: TIME,
        member_cap: 16,
        namespaces: Vec::new(),
    }
}

fn genesis_id(network: &[u8]) -> BlockId {
    chain_frame::block::Block::founded(network, TIME, CURRENT, EPOCH)
        .digest()
        .0
}

fn record(network: &str) -> Recovery {
    let network = network.as_bytes();
    Recovery::founding(&genesis(network), genesis_id(network)).unwrap()
}

fn block_id(network: &[u8], height: u64) -> BlockId {
    if height == 0 {
        return genesis_id(network);
    }
    let mut id = [0u8; 32];
    id[..8].copy_from_slice(&height.to_be_bytes());
    id
}

fn frame(network: &[u8], height: u64) -> Submission {
    let anchored = height - 1;
    Submission {
        signer: SIGNER.to_vec(),
        anchor: Tip {
            height: anchored,
            id: block_id(network, anchored),
        },
        salt: Some(height),
        target: "probe".to_owned(),
        payload: abi::encode(&Vec::<Step>::new()),
        client: None,
    }
}

fn block(network: &[u8], height: u64) -> Block {
    Block {
        height,
        id: block_id(network, height),
        time: TIME + height,
        submissions: vec![frame(network, height)],
    }
}

async fn founded(context: Ctx, network: &str, dir: &Path) -> Host<Ctx> {
    let (mut host, _) = Host::found(
        context,
        network,
        dir,
        genesis_id(network.as_bytes()),
        genesis(network.as_bytes()),
    )
    .await
    .unwrap();
    for height in 1..=FORKED {
        applied(&mut host, height).await;
    }
    host
}

async fn reopened(context: Ctx, network: &str, dir: &Path) -> Host<Ctx> {
    let proof = Recovery::read(dir).unwrap().verify().unwrap();
    Host::recover(context, network, dir, Some(proof), TIME)
        .await
        .unwrap()
}

async fn applied(host: &mut Host<Ctx>, height: u64) {
    let next = block(host.network(), height);
    let applied = host.apply(next).await.unwrap();
    let outcomes: Vec<&Outcome> = applied.submissions.iter().map(|r| &r.outcome).collect();
    let all_applied = outcomes
        .iter()
        .all(|outcome| matches!(outcome, Outcome::Applied { .. }));
    assert!(all_applied, "{outcomes:?}");
}

fn chain(depth: u32) -> Script {
    if depth == 0 {
        return Script::Note(b"end".to_vec());
    }
    let target = match depth % 2 {
        0 => "ping",
        _ => "pong",
    };
    Script::Send(vec![Message {
        target: target.into(),
        payload: abi::encode(&chain(depth - 1)),
        reply: false,
        acting: None,
    }])
}

fn rows(host: &Host<Ctx>, program: &str) -> Vec<Entry> {
    host.view(Layer::Confirmed)
        .scan(program, &Scan::prefix(b""))
        .unwrap()
}

fn spent_shapes(host: &Host<Ctx>) -> BTreeSet<usize> {
    rows(host, SPENT)
        .iter()
        .map(|entry| entry.key.len())
        .collect()
}

#[test]
fn a_fork_keeps_the_rows_and_the_tip_under_its_own_id_with_every_commitment_empty() {
    let dir = tempfile::tempdir().unwrap();
    let child = tempfile::tempdir().unwrap();
    let from = dir.path();
    let (parent, tip, identity) = deterministic::Runner::default().start(|context| async move {
        let host = founded(context, "net", from).await;
        let parent = host.fork_parent(record("net")).unwrap();
        (parent, host.tip().unwrap(), rows(&host, "identity"))
    });
    assert!(!identity.is_empty());
    deterministic::Runner::default().start(|context| async move {
        parent
            .branch(context.child("branch"), child.path(), "net-fork-3-a", TIME)
            .await
            .unwrap();

        let mut forked = reopened(context.child("forked"), "net-fork-3-a", child.path()).await;
        assert_eq!(forked.network(), b"net-fork-3-a");
        assert_eq!(forked.parent(), Some(b"net".as_slice()));
        assert_eq!(forked.tip().unwrap(), tip);
        assert_eq!(rows(&forked, "identity"), identity);
        let held = forked
            .store()
            .commitment("identity")
            .unwrap()
            .entries()
            .await
            .unwrap();
        assert!(held.is_empty(), "{held:?}");
        applied(&mut forked, FORKED + 1).await;
        assert_eq!(forked.height().unwrap(), FORKED + 1);
    });
}

#[test]
fn the_parent_name_cannot_override_the_inherited_layout() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let child = tempfile::tempdir().unwrap();
        let host = founded(context.child("found"), "duckpond", dir.path()).await;
        assert_eq!(spent_shapes(&host), BTreeSet::from([8]));
        host.fork_parent(record("duckpond"))
            .unwrap()
            .branch(
                context.child("branch"),
                child.path(),
                "duckpond-fork-3-a",
                TIME,
            )
            .await
            .unwrap();
        drop(host);

        let mut forked = reopened(context.child("forked"), "duckpond-fork-3-a", child.path()).await;
        applied(&mut forked, FORKED + 1).await;
        assert_eq!(spent_shapes(&forked), BTreeSet::from([8]));
    });
}

#[test]
fn a_fork_of_a_fork_names_the_first_parent_and_a_fork_under_its_own_id_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let again = tempfile::tempdir().unwrap();
        let host = founded(context.child("found"), "net", dir.path()).await;
        host.fork_parent(record("net"))
            .unwrap()
            .branch(context.child("first"), first.path(), "net-fork-3-a", TIME)
            .await
            .unwrap();
        drop(host);
        let forked = reopened(context.child("forked"), "net-fork-3-a", first.path()).await;
        let parent = Recovery::read(first.path()).unwrap();
        forked
            .fork_parent(parent)
            .unwrap()
            .branch(context.child("second"), second.path(), "net-fork-3-b", TIME)
            .await
            .unwrap();
        drop(forked);

        let twice = reopened(context.child("twice"), "net-fork-3-b", second.path()).await;
        assert_eq!(twice.network(), b"net-fork-3-b");
        assert_eq!(twice.parent(), Some(b"net".as_slice()));
        let own = Recovery::read(second.path()).unwrap();
        let refused = twice
            .fork_parent(own)
            .unwrap()
            .branch(context.child("again"), again.path(), "net-fork-3-b", TIME)
            .await;
        let unrenamed = matches!(refused, Err(Error::Unrenamed(ref id)) if id == "net-fork-3-b");
        assert!(unrenamed);
    });
}

#[test]
fn a_fork_inherits_the_new_foundings_measured_depth() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let child = tempfile::tempdir().unwrap();
        let host = founded(context.child("found"), "duckpond", dir.path()).await;
        host.fork_parent(record("duckpond"))
            .unwrap()
            .branch(
                context.child("branch"),
                child.path(),
                "duckpond-fork-3-a",
                TIME,
            )
            .await
            .unwrap();
        drop(host);
        let mut forked = reopened(context.child("forked"), "duckpond-fork-3-a", child.path()).await;
        let network = b"duckpond-fork-3-a";
        let height = FORKED + 1;
        let nine_deep = Submission {
            target: "ping".to_owned(),
            payload: abi::encode(&chain(9)),
            ..frame(network, height)
        };
        let nine_deep_block = Block {
            submissions: vec![nine_deep],
            ..block(network, height)
        };
        let applied = forked.apply(nine_deep_block).await.unwrap();
        assert!(matches!(applied.submissions[0].outcome, Outcome::Applied { .. }));
    });
}
