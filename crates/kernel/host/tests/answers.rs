//! A question a block asks again: the answer is the one its rows give at that moment, whatever was
//! written or undone since it was first asked, and it costs the asker as much every time.
use abi::kernel::validators;
use abi::role;
use abi::{HostOp, HostReply, Message, Outcome, Purpose, Receipt};
use commonware_runtime::{Runner as _, deterministic};
use fixture_halo as halo;
use fixture_probe::{Reply, Step};
use fixture_wasm::{
    ACCESS, AWAITS, BLOBS as BLOBS_PROGRAM, HALO, IDENTITY, PROBE, PROGRAMS, VALSET,
};
use host::clock::{Came, Question, Read, Work};
use host::{Block, BlockId, Founding, Genesis, Host, Limits, Submission, Tip};

const SIGNER: &[u8] = b"signer";
const TIME: u64 = 1_700_000_000;
const FRAME_FUEL: u64 = 60_000_000;
const MORE_THAN_A_FRAME_AFFORDS: usize = 1_000;
const KEY: &[u8] = b"k000";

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

fn genesis(limits: Option<Limits>) -> Genesis {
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
            founding("asker", PROBE, abi::encode(&Vec::<Step>::new())),
            founding(
                "halo",
                HALO,
                abi::encode(&halo::Genesis { lanes: Vec::new() }),
            ),
            founding("access", ACCESS, Vec::new()),
        ],
        blobs: Vec::new(),
        hooks: Vec::new(),
        limits,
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

fn block(height: u64, sent: Vec<(&str, Vec<Step>)>) -> Block {
    let submissions = sent
        .into_iter()
        .enumerate()
        .map(|(n, (target, script))| Submission {
            signer: SIGNER.to_vec(),
            anchor: Tip {
                height: height - 1,
                id: block_id(height - 1),
            },
            salt: Some(height * 64 + n as u64),
            target: target.to_owned(),
            payload: abi::encode(&script),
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

fn set(value: &[u8]) -> Step {
    Step::Op(HostOp::Set {
        key: KEY.to_vec(),
        value: value.to_vec(),
    })
}

fn ask(key: &[u8]) -> Step {
    Step::Op(HostOp::Query {
        program: "probe".to_owned(),
        request: abi::encode(&vec![Step::Op(HostOp::Get(key.to_vec()))]),
    })
}

fn told(receipt: &Receipt) -> Vec<Option<Vec<u8>>> {
    let Outcome::Applied { output } = &receipt.outcome else {
        panic!("{:?}", receipt.outcome);
    };
    let replies: Vec<Reply> = abi::decode(output).unwrap();
    replies
        .into_iter()
        .map(|reply| {
            let Reply::Host(HostReply::Query(Ok(answer))) = reply else {
                panic!("{reply:?}");
            };
            let answer: Vec<Reply> = abi::decode(&answer).unwrap();
            let [Reply::Host(HostReply::Value(value))] = answer.as_slice() else {
                panic!("{answer:?}");
            };
            value.clone()
        })
        .collect()
}

#[test]
fn a_question_asked_again_is_answered_from_the_rows_as_they_are_then() {
    for limits in [None, Some(Limits::default())] {
        asked_between_writes(limits);
    }
}

fn asked_between_writes(limits: Option<Limits>) {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut host, _): (Host<Ctx>, _) =
            Host::found(context, "net", dir.path(), block_id(0), genesis(limits))
                .await
                .unwrap();
        let asks_and_fails = Step::Op(HostOp::Emit(Message {
            target: "asker".to_owned(),
            payload: abi::encode(&vec![ask(KEY), Step::Fail("undone".to_owned())]),
            reply: false,
            acting: None,
        }));
        let sent = vec![
            ("probe", vec![set(b"1")]),
            ("asker", vec![ask(KEY), ask(KEY)]),
            ("probe", vec![set(b"2")]),
            ("asker", vec![ask(KEY)]),
            ("probe", vec![set(b"3"), asks_and_fails]),
            ("asker", vec![ask(KEY)]),
        ];
        let applied = host.apply(block(1, sent)).await.unwrap();
        let receipts = &applied.submissions;
        assert_eq!(
            told(&receipts[1]),
            [Some(b"1".to_vec()), Some(b"1".to_vec())]
        );
        assert_eq!(told(&receipts[3]), [Some(b"2".to_vec())]);
        assert!(matches!(receipts[4].outcome, Outcome::Rejected(_)));
        assert_eq!(told(&receipts[5]), [Some(b"2".to_vec())]);
    });
}

#[test]
fn a_block_tells_its_frames_questions_reads_and_instances_by_what_each_was_for() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut host, _): (Host<Ctx>, _) =
            Host::found(context, "net", dir.path(), block_id(0), genesis(None))
                .await
                .unwrap();
        let sent = vec![
            ("probe", vec![set(b"1")]),
            ("asker", vec![ask(KEY), ask(KEY)]),
            ("probe", vec![set(b"2")]),
            ("asker", vec![ask(KEY)]),
        ];
        host.apply(block(1, sent)).await.unwrap();
        let inside = host.spent().execute.inside.clone();
        let work = |program: &str, purpose| Work {
            program: program.to_owned(),
            purpose,
        };
        let steps = |program: &str, steps: u8| work(program, Purpose::Op(steps));
        let sent: Vec<_> = inside
            .frames
            .iter()
            .map(|((came, work), framed)| (*came, work.clone(), framed.frames))
            .collect();
        assert_eq!(
            sent,
            [
                (Came::Sent, steps("asker", 1), 1),
                (Came::Sent, steps("asker", 2), 1),
                (Came::Sent, steps("probe", 1), 2),
            ]
        );
        let what_the_key_holds = work("probe", Purpose::Query(1));
        let asked = &inside.questions[&Question {
            by: Some("asker".to_owned()),
            of: what_the_key_holds.clone(),
        }];
        assert_eq!((asked.asked, asked.again, asked.anew), (3, 1, 1));
        assert_eq!(inside.runs[&what_the_key_holds].runs, 2);
        let read = Read::Get(KEY.to_vec());
        let of_the_key = inside.reads["probe"].iter().filter(|told| **told == read);
        assert_eq!(of_the_key.count(), 2, "one a run: {:?}", inside.reads);
        assert!(inside.runs.values().all(|ran| !ran.instances.is_zero()));
        assert!(inside.outside_programs.instances.is_zero());

        host.apply(block(2, Vec::new())).await.unwrap();
        assert!(host.spent().execute.inside.frames.is_empty());
    });
}

#[test]
fn a_block_tells_which_of_its_runs_were_refused() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut host, _): (Host<Ctx>, _) =
            Host::found(context, "net", dir.path(), block_id(0), genesis(None))
                .await
                .unwrap();
        let sent = vec![
            ("probe", vec![set(b"1")]),
            ("probe", vec![set(b"2"), Step::Fail("undone".to_owned())]),
        ];
        let applied = host.apply(block(1, sent)).await.unwrap();
        assert!(matches!(
            applied.submissions[1].outcome,
            Outcome::Rejected(_)
        ));
        let inside = host.spent().execute.inside.clone();
        let ran = |steps: u8| {
            let ran = &inside.runs[&Work {
                program: "probe".to_owned(),
                purpose: Purpose::Op(steps),
            }];
            (ran.runs, ran.refused)
        };
        assert_eq!((ran(1), ran(2)), ((1, 0), (1, 1)));
    });
}

#[test]
fn a_frame_affords_as_many_of_one_question_as_of_different_ones() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let limits = Limits {
            fuel: FRAME_FUEL,
            ..Limits::default()
        };
        let (mut host, _): (Host<Ctx>, _) = Host::found(
            context,
            "net",
            dir.path(),
            block_id(0),
            genesis(Some(limits)),
        )
        .await
        .unwrap();
        let one: fn(usize) -> Vec<u8> = |_| KEY.to_vec();
        let different: fn(usize) -> Vec<u8> = |n| format!("k{n:03}").into_bytes();
        let mut height = 0;
        let mut afforded = Vec::new();
        for key in [one, different] {
            let (mut applies, mut runs_out) = (1, MORE_THAN_A_FRAME_AFFORDS);
            while runs_out - applies > 1 {
                let asks = applies + (runs_out - applies) / 2;
                let script = (0..asks).map(|n| ask(&key(n))).collect();
                height += 1;
                let applied = host.apply(block(height, vec![("asker", script)])).await;
                match applied.unwrap().submissions[0].outcome {
                    Outcome::Applied { .. } => applies = asks,
                    Outcome::Rejected(_) => runs_out = asks,
                }
            }
            assert!(runs_out < MORE_THAN_A_FRAME_AFFORDS);
            afforded.push(applies);
        }
        assert_eq!(afforded[0], afforded[1]);
    });
}
