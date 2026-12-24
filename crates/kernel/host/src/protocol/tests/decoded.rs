//! Below the version that has a run pay for a blob by the bytes a node decodes, a block still charges
//! every piece as a full one, so nodes of either build agree on it. A query pays by the bytes at any
//! version.
use abi::version::Version;
use abi::{HashKind, HostOp, Origin, Outcome};
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_probe::Step;

use super::untried::apply;
use super::upgrade::{Ctx, TIME, founded_at, genesis};
use crate::{Layer, Limits};

const MORE_THAN_THE_FUEL_FOR_FULL_PIECES: u64 = 1_001;

fn script(ops: Vec<HostOp>) -> Vec<u8> {
    abi::encode(&ops.into_iter().map(Step::Op).collect::<Vec<_>>())
}

async fn read_in_a_block(context: Ctx, version: Version) -> Outcome {
    let dir = tempfile::tempdir().unwrap();
    let mut genesis = genesis();
    genesis.limits = Some(Limits::default());
    let mut host = founded_at(context, dir.path(), genesis, version).await;
    let bodies = (0..MORE_THAN_THE_FUEL_FOR_FULL_PIECES).map(|n| n.to_be_bytes().to_vec());
    let puts = bodies.clone().map(|body| HostOp::BlobPutAlone {
        hash: HashKind::Sha256,
        kind: "page".into(),
        body,
    });
    let gets = bodies.map(|body| {
        let framed = blob::frame("page", &body).unwrap();
        HostOp::BlobGet(blob::id_of(HashKind::Sha256, &framed).unwrap())
    });
    let (puts, gets) = (script(puts.collect()), script(gets.collect()));
    apply(&mut host, 1, vec![("probe", puts)]).await.unwrap();
    let client = Origin::External(b"signer".to_vec());
    let queried = host
        .source()
        .queried(Layer::Confirmed, TIME, client, "probe", gets.clone())
        .await
        .unwrap();
    assert!(queried.answer.is_ok(), "{version:?}");
    let applied = apply(&mut host, 2, vec![("probe", gets)]).await.unwrap();
    applied.submissions[0].outcome.clone()
}

#[test]
fn a_block_charges_every_piece_as_a_full_one_until_the_version_that_counts_its_bytes() {
    deterministic::Runner::default().start(|context| async move {
        let before = read_in_a_block(context.child("before"), Version::Prepared).await;
        let Outcome::Rejected(refusal) = before else {
            panic!("{before:?}");
        };
        assert_eq!(refusal.sentence, runtime::OUT_OF_FUEL);
        let from = read_in_a_block(context.child("from"), Version::BytesDecoded).await;
        assert!(matches!(from, Outcome::Applied { .. }), "{from:?}");
    });
}
