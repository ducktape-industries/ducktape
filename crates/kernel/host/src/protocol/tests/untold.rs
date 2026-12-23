//! Below the version that tells the programs role what became of its roster, the role is told
//! nothing, and a scheduler that refuses a receipt is not told again with less.
use abi::kernel::awaits::Answer;
use abi::kernel::scheduler::{EntryId, Read, Reply};
use abi::version::Version;
use abi::{HostOp, Origin, role};
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_awaiter::{ANSWERS, Plan};
use fixture_probe::Step;
use fixture_scheduler::MOST_KEPT;
use fixture_wasm::{PROBE, SCHEDULER};

use super::untried::apply;
use super::upgrade::{
    Ctx, TIME, code_of, founded_at, founding, genesis, put_unloadable, set_unloadable,
};
use crate::{Host, Layer};

const LONG: &[u8] = b"long";

fn stored(host: &Host<Ctx>, program: &str, key: &[u8]) -> Option<Vec<u8>> {
    host.view(Layer::Confirmed).get(program, key).unwrap()
}

#[test]
fn programs_is_told_nothing_when_its_change_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let founded = founded_at(
            context.child("founded"),
            dir.path(),
            genesis(),
            Version::Growth,
        );
        let mut host = founded.await;
        let sent = vec![("probe", put_unloadable()), ("programs", set_unloadable())];
        apply(&mut host, 1, sent).await.unwrap();
        apply(&mut host, 2, Vec::new()).await.unwrap();
        assert_eq!(host.programs().unwrap()["spare"], code_of(PROBE));
        let told = stored(&host, "programs", &fixture_programs::told_key(2));
        assert_eq!(told, None);
    });
}

#[test]
fn a_scheduler_that_refuses_a_receipt_keeps_the_entry_without_one() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut genesis = genesis();
        let scheduler = founding("scheduler", SCHEDULER, Vec::new(), &[role::SCHEDULER]);
        genesis.programs.push(scheduler);
        let founded = founded_at(
            context.child("founded"),
            dir.path(),
            genesis,
            Version::Growth,
        );
        let mut host = founded.await;
        let long = vec![7; 2 * MOST_KEPT];
        let steps = vec![
            Step::Op(HostOp::Set {
                key: LONG.to_vec(),
                value: long.clone(),
            }),
            Step::Op(HostOp::Get(LONG.to_vec())),
        ];
        let booked = fixture_scheduler::Op::Schedule {
            height: 2,
            target: "probe".into(),
            payload: abi::encode(&steps),
        };
        let plan = Plan {
            target: "scheduler".into(),
            acting: None,
            carried: false,
            asks: vec![abi::encode(&booked)],
            together: false,
            kept: 0,
            fail: false,
            spin: false,
        };
        apply(&mut host, 1, vec![("awaiter", abi::encode(&plan))])
            .await
            .unwrap();
        let answers = stored(&host, "awaiter", ANSWERS).unwrap();
        let mut answers: Vec<Answer> = abi::decode(&answers).unwrap();
        let id: EntryId = abi::decode(&answers.remove(0).unwrap()).unwrap();
        apply(&mut host, 2, Vec::new()).await.unwrap();
        assert_eq!(stored(&host, "probe", LONG), Some(long));
        let asked = abi::encode(&Read::Entry { id });
        let reply = host
            .query(Layer::Confirmed, TIME, Origin::System, "scheduler", asked)
            .await
            .unwrap()
            .unwrap();
        let Reply::Entry(Some(entry)) = abi::decode(&reply).unwrap() else {
            panic!("the scheduler keeps entry {id}");
        };
        assert_eq!(entry.receipt, None);
    });
}
