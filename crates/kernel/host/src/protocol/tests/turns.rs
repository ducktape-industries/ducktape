//! As the version begins in which what a block has no room to give is given in turns, answers owed
//! by then stand in one line, and an answer of an account's own waits for one of them.
use abi::kernel::awaits::Ticket;
use abi::version::Version;
use abi::{Message, Scan};
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_awaiter::{ANSWERS, Plan};
use fixture_oracle::{Ask, Op};
use fixture_relay::Script;
use fixture_wasm::RELAY;

use super::untried::apply;
use super::upgrade::{ACTIVE, Ctx, VOTED, founded_at, founding, genesis, upgrade};
use crate::{Host, Layer, Limits, PARKED};

const ONE_PIECE_A_STEP: u64 = 0;
const CROWD: u64 = 3;

fn parks() -> Vec<u8> {
    abi::encode(&Plan {
        target: "oracle".into(),
        acting: None,
        carried: false,
        asks: vec![abi::encode(&Ask::Later)],
        together: false,
        kept: 0,
        fail: false,
        spin: false,
    })
}

fn answers(ticket: Ticket) -> Vec<u8> {
    let answer = Ok(b"A".to_vec());
    abi::encode(&Op::Answer { ticket, answer })
}

fn sending(target: &str, payloads: impl Iterator<Item = Vec<u8>>) -> Vec<u8> {
    let messages = payloads.map(|payload| Message {
        target: target.into(),
        payload,
        reply: false,
        acting: None,
    });
    abi::encode(&Script::Send(messages.collect()))
}

fn rows(host: &Host<Ctx>, prefix: &str) -> usize {
    let view = host.view(Layer::Confirmed);
    let rows = view.scan(PARKED, &Scan::prefix(prefix.as_bytes()));
    rows.unwrap().len()
}

fn anothers_is_given(host: &Host<Ctx>) -> bool {
    let view = host.view(Layer::Confirmed);
    view.get("mover", ANSWERS).unwrap().is_some()
}

#[test]
fn what_was_owed_as_the_version_begins_holds_up_no_other_account() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut genesis = genesis();
        genesis
            .programs
            .push(founding("ping", RELAY, Vec::new(), &[]));
        genesis.limits = Some(Limits {
            block_fuel: ONE_PIECE_A_STEP,
            ..Limits::default()
        });
        let context = context.child("founded");
        let mut host = founded_at(context, dir.path(), genesis, Version::Headed).await;
        let crowd = sending("awaiter", (0..CROWD).map(|_| parks()));
        let answered = sending("oracle", (0..CROWD).map(answers));
        let before = [
            ("valset", upgrade(Version::Headed as u64)),
            ("ping", crowd),
            ("mover", parks()),
            ("ping", answered),
        ];
        for (height, op) in (VOTED..).zip(before) {
            apply(&mut host, height, vec![op]).await.unwrap();
        }
        assert_eq!(rows(&host, "owed/") as u64, CROWD - 1);
        assert_eq!(rows(&host, "frame/") as u64, CROWD);
        let anothers = vec![("oracle", answers(CROWD))];
        apply(&mut host, ACTIVE, anothers).await.unwrap();
        assert!(!anothers_is_given(&host));
        assert_eq!(rows(&host, "frame/") as u64, CROWD - 1);
        apply(&mut host, ACTIVE + 1, Vec::new()).await.unwrap();
        assert!(anothers_is_given(&host));
        apply(&mut host, ACTIVE + 2, Vec::new()).await.unwrap();
        for prefix in ["frame/", "owed/", "owing/", "line/", "oldest/", "turn/"] {
            assert_eq!(rows(&host, prefix), 0, "{prefix}");
        }
    });
}
