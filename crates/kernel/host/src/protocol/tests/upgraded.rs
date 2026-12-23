//! As the version that tells new code of its upgrade begins, every program that runs is told, once,
//! restarted or not: its code may have landed while an older version governed. One that refuses
//! keeps its code and its rows, and one the block has no room for is told in a later one. A network
//! founded at the version tells nobody.
use abi::version::Version;
use abi::{HostOp, Outcome, Receipt, Scan};
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_probe::{Step, UPGRADED_FROM, UPGRADES};
use fixture_wasm::PROBE;

use super::untried::apply;
use super::upgrade::{
    ACTIVE, Ctx, VOTED, code_of, founded, founded_at, genesis, reopened, upgrade,
};
use crate::protocol::OLDEST;
use crate::{Applied, Host, Layer, Limits, NETWORK, namespace};

const MOVED: &[u8] = b"moved";
const ONE_PIECE_A_STEP: u64 = 0;

fn write(key: &[u8], value: Vec<u8>) -> Step {
    Step::Op(HostOp::Set {
        key: key.to_vec(),
        value,
    })
}

fn when_told(steps: Vec<Step>) -> Vec<u8> {
    abi::encode(&vec![write(UPGRADES, abi::encode(&steps))])
}

fn row(host: &Host<Ctx>, program: &str, key: &[u8]) -> Option<Vec<u8>> {
    host.view(Layer::Confirmed).get(program, key).unwrap()
}

fn told<'a>(applied: &'a Applied, program: &str) -> Vec<&'a Receipt> {
    let receipts = applied.admissions.iter();
    receipts.filter(|told| told.program == program).collect()
}

async fn begun(context: Ctx, restarts: bool) -> Vec<[u8; 32]> {
    let dir = tempfile::tempdir().unwrap();
    let mut host = founded(context.child("founded"), dir.path()).await;
    let half = vec![write(MOVED, b"half".to_vec()), Step::Fail("no room".into())];
    let sent = vec![
        ("valset", upgrade(OLDEST)),
        ("probe", when_told(vec![write(MOVED, b"whole".to_vec())])),
        ("spare", when_told(half)),
    ];
    apply(&mut host, VOTED, sent).await.unwrap();
    for height in VOTED + 1..ACTIVE {
        apply(&mut host, height, Vec::new()).await.unwrap();
        assert_eq!(row(&host, "probe", MOVED), None);
    }
    if restarts {
        drop(host);
        host = reopened(context.child("before"), dir.path()).await;
    }
    let begins = apply(&mut host, ACTIVE, Vec::new()).await.unwrap();
    assert!(matches!(
        told(&begins, "probe")[..],
        [Receipt {
            outcome: Outcome::Applied { .. },
            ..
        }]
    ));
    assert!(matches!(
        told(&begins, "spare")[..],
        [Receipt {
            outcome: Outcome::Rejected(_),
            ..
        }]
    ));
    let runs = code_of(PROBE);
    assert_eq!(row(&host, "probe", MOVED), Some(b"whole".to_vec()));
    assert_eq!(row(&host, "probe", UPGRADED_FROM), Some(abi::encode(&runs)));
    assert_eq!(row(&host, "spare", MOVED), None);
    assert_eq!(row(&host, "spare", UPGRADED_FROM), None);
    assert_eq!(host.programs().unwrap()["spare"], runs);
    if restarts {
        drop(host);
        host = reopened(context.child("after"), dir.path()).await;
    }
    let kept = abi::encode(&vec![write(MOVED, b"kept".to_vec())]);
    let mut roots = vec![begins.root.0];
    for (height, sent) in [
        (ACTIVE + 1, vec![("probe", kept)]),
        (ACTIVE + 2, Vec::new()),
    ] {
        let later = apply(&mut host, height, sent).await.unwrap();
        assert!(told(&later, "probe").is_empty());
        assert!(told(&later, "spare").is_empty());
        roots.push(later.root.0);
    }
    assert_eq!(row(&host, "probe", MOVED), Some(b"kept".to_vec()));
    roots
}

#[test]
fn every_program_that_runs_is_told_once_as_the_version_begins_restarted_or_not() {
    let unbroken = deterministic::Runner::default().start(|context| begun(context, false));
    let restarted = deterministic::Runner::default().start(|context| begun(context, true));
    assert_eq!(unbroken, restarted);
}

#[test]
fn a_network_founded_at_the_version_tells_nobody() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let founding = founded_at(
            context.child("founded"),
            dir.path(),
            genesis(),
            Version::Upgraded,
        );
        let mut host = founding.await;
        for height in 1..3 {
            let applied = apply(&mut host, height, Vec::new()).await.unwrap();
            assert!(told(&applied, "probe").is_empty(), "block {height}");
        }
    });
}

#[test]
fn a_program_the_block_has_no_room_for_is_told_in_the_next_one() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut genesis = genesis();
        genesis.limits = Some(Limits {
            block_fuel: ONE_PIECE_A_STEP,
            ..Limits::default()
        });
        let founding = founded_at(context.child("founded"), dir.path(), genesis, Version::Told);
        let mut host = founding.await;
        let moves = || when_told(vec![write(MOVED, b"whole".to_vec())]);
        let sent = [
            ("valset", upgrade(Version::Told as u64)),
            ("probe", moves()),
            ("spare", moves()),
        ];
        for (height, op) in (VOTED..).zip(sent) {
            apply(&mut host, height, vec![op]).await.unwrap();
        }
        apply(&mut host, ACTIVE - 1, Vec::new()).await.unwrap();
        let mut whom = Vec::new();
        for height in ACTIVE..ACTIVE + 3 {
            let applied = apply(&mut host, height, Vec::new()).await.unwrap();
            let told = ["probe", "spare"]
                .into_iter()
                .filter(|program| !told(&applied, program).is_empty());
            whom.push(told.collect::<Vec<_>>());
        }
        assert_eq!(whom, [vec!["probe"], vec!["spare"], vec![]]);
        assert_eq!(row(&host, "spare", MOVED), Some(b"whole".to_vec()));
        let view = host.view(Layer::Confirmed);
        let untold = view.scan(NETWORK, &Scan::prefix(namespace::UNTOLD));
        assert!(untold.unwrap().is_empty());
    });
}
