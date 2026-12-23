//! Reads and preparations asked below `UntilAnswered` run as those blocks ran them: one no validator
//! answers is refused to its caller at its due block, each caller resumed on a budget of its own and
//! only while the block has room, a pinned member answers alone and an answer is never given again.
//! Once the version runs, who answers them and whether an answer is given again go by its rules, and
//! a frame may bring the reply only once `Replied` runs.
use std::path::Path;

use abi::role::reads::{self, Entry, Op, Read, Row, State};
use abi::version::Version;
use abi::{BlobId, HashKind, Outcome, Refusal, Scan, reason};
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_awaiter::{ANSWERS, Plan};
use fixture_wasm::AWAITER;

use super::upgrade::{
    ACTIVE, Ctx, NETWORK, TIME, VOTED, block_id, founding, genesis, genesis_id, submission, upgrade,
};
use crate::{Applied, Block, Host, Layer, Limits, PAGE_FUEL, PARKED, Responder, Submission};

const V1: &[u8] = b"v1";
const V2: &[u8] = b"v2";
const ASKED_AT: u64 = 1;
const DUE: u64 = ASKED_AT + reads::WAIT;
const ONE_PIECE_A_STEP: u64 = 0;
const CALLERS: usize = 8;

type Kept = Option<Vec<Result<Vec<u8>, Refusal>>>;

fn caller(index: usize) -> String {
    format!("awaiter-{index}")
}

async fn founded(context: Ctx, dir: &Path, limits: Limits) -> crate::Result<Host<Ctx>> {
    let mut genesis = genesis();
    genesis.limits = Some(limits);
    let v2 = abi::kernel::validators::Member {
        key: V2.to_vec(),
        address: Some("v2:1".into()),
        halo: "v2:1".into(),
    };
    genesis.validators.push(v2);
    for index in 0..CALLERS {
        let code = founding(&caller(index), AWAITER, Vec::new(), &[]);
        genesis.programs.push(code);
    }
    let before = Version::Limits as u64;
    let founding = Host::found_in(context, NETWORK, dir, genesis_id(), genesis, before);
    Ok(Box::pin(founding).await?.0)
}

async fn apply(host: &mut Host<Ctx>, height: u64, submissions: Vec<Submission>) -> Applied {
    let block = Block {
        height,
        id: block_id(height),
        time: TIME + height,
        submissions,
    };
    host.apply(block).await.unwrap()
}

fn asked(program: &str, asks: &[Op]) -> Submission {
    let plan = Plan {
        target: reads::PROGRAM.into(),
        acting: None,
        carried: false,
        asks: asks.iter().map(abi::encode).collect(),
        together: asks.len() > 1,
        kept: 0,
        fail: false,
        spin: false,
    };
    submission(ASKED_AT, program, abi::encode(&plan))
}

fn read(query: &[u8]) -> Op {
    Op::Read {
        target: "oracle".into(),
        query: query.to_vec(),
    }
}

fn answered(signer: &[u8], height: u64, id: u64, outcome: Result<Entry, Refusal>) -> Submission {
    let at = ASKED_AT;
    let op = Op::Answer { id, at, outcome };
    Submission {
        signer: signer.to_vec(),
        ..submission(height, reads::PROGRAM, abi::encode(&op))
    }
}

fn entry(seed: u8) -> Entry {
    Entry {
        id: BlobId::Sha256([seed; 32]),
        len: 1,
        kind: reads::KIND.into(),
    }
}

fn refused(applied: &Applied, index: usize) -> Option<String> {
    match &applied.submissions[index].outcome {
        Outcome::Applied { .. } => None,
        Outcome::Rejected(refusal) => Some(refusal.reason.clone()),
    }
}

fn put(host: &Host<Ctx>) -> Option<Read> {
    match open(host).remove(0).1.state {
        State::Asked => None,
        State::Putting { read, .. } => Some(read),
    }
}

fn open(host: &Host<Ctx>) -> Vec<(u64, Row)> {
    host.source().reads().unwrap()
}

fn frames(host: &Host<Ctx>) -> usize {
    let view = host.view(Layer::Confirmed);
    view.scan(PARKED, &Scan::prefix(b"frame/")).unwrap().len()
}

fn bundles(host: &Host<Ctx>) -> usize {
    let view = host.view(Layer::Confirmed);
    let named = Scan::prefix(blob::contract::BUNDLES);
    view.scan("blobs", &named).unwrap().len()
}

fn kept(host: &Host<Ctx>, program: &str) -> Kept {
    let kept = host.view(Layer::Confirmed).get(program, ANSWERS).unwrap();
    kept.map(|kept| abi::decode(&kept).unwrap())
}

#[test]
fn a_read_and_a_preparation_nobody_answers_are_refused_to_their_callers_when_due() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let founding = founded(context.child("founded"), dir.path(), Limits::default());
        let mut host = founding.await.unwrap();
        let prepare = Op::Prepare {
            body: b"captured".to_vec(),
            hash: HashKind::Sha256,
            kind: "chunk".into(),
            chunk_bytes: 3,
        };
        let asks = vec![
            asked("awaiter", &[read(b"grep /shared")]),
            asked("mover", &[prepare]),
        ];
        apply(&mut host, ASKED_AT, asks).await;
        let read = open(&host)[0].0;
        let preparation = host.source().preparations().unwrap()[0].0;
        for height in ASKED_AT + 1..DUE {
            apply(&mut host, height, Vec::new()).await;
        }
        assert_eq!(frames(&host), 2, "both wait until the block they are due");
        apply(&mut host, DUE, Vec::new()).await;
        assert_eq!(frames(&host), 0);
        assert!(open(&host).is_empty());
        assert!(host.source().preparations().unwrap().is_empty());
        let expired = |id| Some(vec![Err(reads::expired(id))]);
        assert_eq!(kept(&host, "awaiter"), expired(read));
        assert_eq!(kept(&host, "mover"), expired(preparation));
    });
}

#[test]
fn a_pinned_member_answers_alone_and_an_answer_is_never_given_again() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let founding = founded(context.child("founded"), dir.path(), Limits::default());
        let mut host = founding.await.unwrap();
        host.set_read_responder(Some(Responder {
            from: ASKED_AT,
            key: V1.to_vec(),
        }));
        apply(
            &mut host,
            ASKED_AT,
            vec![asked("awaiter", &[read(b"grep")])],
        )
        .await;
        let id = open(&host)[0].0;
        let answers = vec![
            answered(V2, 2, id, Ok(entry(1))),
            answered(V1, 2, id, Ok(entry(2))),
        ];
        let block = apply(&mut host, 2, answers).await;
        assert_eq!(refused(&block, 0).as_deref(), Some(reason::UNAUTHORIZED));
        assert_eq!(refused(&block, 1), None);
        let again = apply(&mut host, 3, vec![answered(V1, 3, id, Ok(entry(3)))]).await;
        assert_eq!(refused(&again, 0).as_deref(), Some(reason::WRONG_STATE));
        let first = Read {
            entry: entry(2),
            at: ASKED_AT,
        };
        assert_eq!(put(&host), Some(first));
    });
}

#[test]
fn a_read_asked_before_the_version_is_answered_by_its_rules_once_it_runs_and_still_expires() {
    const { assert!(ASKED_AT == VOTED && ACTIVE < DUE) };
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let founding = founded(context.child("founded"), dir.path(), Limits::default());
        let mut host = founding.await.unwrap();
        host.set_read_responder(Some(Responder {
            from: ASKED_AT,
            key: V1.to_vec(),
        }));
        let vote = submission(VOTED, "valset", upgrade(Version::Limits as u64));
        let asking = asked("awaiter", &[read(b"grep")]);
        let block = apply(&mut host, VOTED, vec![asking, vote]).await;
        assert_eq!((refused(&block, 0), refused(&block, 1)), (None, None));
        let id = open(&host)[0].0;
        let first = apply(&mut host, 2, vec![answered(V1, 2, id, Ok(entry(1)))]).await;
        assert_eq!(refused(&first, 0), None);
        let mut given = entry(1);
        for height in 3..=ACTIVE + 1 {
            let next = entry(height as u8);
            let answers = vec![answered(V2, height, id, Ok(next.clone()))];
            let block = apply(&mut host, height, answers).await;
            let taken = height >= ACTIVE;
            if taken {
                given = next;
            }
            assert_eq!(refused(&block, 0).is_none(), taken, "block {height}");
            let read = Read {
                entry: given.clone(),
                at: ASKED_AT,
            };
            assert_eq!(put(&host), Some(read), "block {height}");
            assert_eq!(bundles(&host), 1, "block {height}");
        }
        for height in ACTIVE + 2..=DUE {
            assert_eq!(open(&host).len(), 1, "block {height}");
            apply(&mut host, height, Vec::new()).await;
        }
        assert!(open(&host).is_empty());
        assert_eq!(kept(&host, "awaiter"), Some(vec![Err(reads::expired(id))]));
        assert_eq!(bundles(&host), 0, "an expired read's answer is nobody's");
    });
}

#[test]
fn a_reply_in_a_frame_is_no_answer_until_its_version_runs() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let founding = founded(context.child("founded"), dir.path(), Limits::default());
        let mut host = founding.await.unwrap();
        let vote = submission(VOTED, "valset", upgrade(Version::Limits as u64));
        let asking = asked("awaiter", &[read(b"grep")]);
        apply(&mut host, VOTED, vec![asking, vote]).await;
        let id = open(&host)[0].0;
        for height in VOTED + 1..=ACTIVE {
            let reply = Op::Reply {
                id,
                at: ASKED_AT,
                body: b"found".to_vec(),
            };
            let replied = Submission {
                signer: V1.to_vec(),
                ..submission(height, reads::PROGRAM, abi::encode(&reply))
            };
            let block = apply(&mut host, height, vec![replied]).await;
            let unread = (height < ACTIVE).then(|| reason::PROTOCOL.to_owned());
            assert_eq!(refused(&block, 0), unread, "block {height}");
        }
        assert!(open(&host).is_empty());
        let heard = kept(&host, "awaiter").expect("the caller went on");
        assert!(heard[0].is_ok(), "{heard:?}");
    });
}

#[test]
fn reads_a_block_has_no_room_to_expire_expire_in_the_next_ones() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            block_fuel: ONE_PIECE_A_STEP,
            ..Limits::default()
        };
        let founding = founded(context.child("founded"), dir.path(), limits);
        let mut host = founding.await.unwrap();
        let asks = [read(b"one"), read(b"two"), read(b"three")];
        apply(&mut host, ASKED_AT, vec![asked("awaiter", &asks)]).await;
        let mut waiting = Vec::new();
        for height in ASKED_AT + 1..=DUE + 2 {
            apply(&mut host, height, Vec::new()).await;
            waiting.push(open(&host).len());
        }
        assert_eq!(waiting[waiting.len() - 4..], [3, 2, 1, 0]);
        assert_eq!(frames(&host), 0);
    });
}

fn expired_together(fuel: u64, callers: usize) -> Vec<(u64, Kept)> {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            fuel,
            ..Limits::default()
        };
        let founding = founded(context.child("founded"), dir.path(), limits);
        let Ok(mut host) = founding.await else {
            return Vec::new();
        };
        let asks = (0..callers)
            .map(|index| asked(&caller(index), &[read(b"grep /shared")]))
            .collect();
        apply(&mut host, ASKED_AT, asks).await;
        let waiting = open(&host);
        if waiting.len() < callers {
            return Vec::new();
        }
        for height in ASKED_AT + 1..=DUE {
            apply(&mut host, height, Vec::new()).await;
        }
        let told = |(id, row): (u64, Row)| (id, kept(&host, &row.requester));
        waiting.into_iter().map(told).collect()
    })
}

fn all_expired(told: &[(u64, Kept)]) -> bool {
    let expired = |(id, kept): &(u64, Kept)| *kept == Some(vec![Err(reads::expired(*id))]);
    !told.is_empty() && told.iter().all(expired)
}

#[test]
fn reads_that_expire_in_one_block_each_resume_on_a_frame_budget_of_their_own() {
    let mut fuel = PAGE_FUEL;
    while !all_expired(&expired_together(fuel, 1)) {
        fuel = fuel
            .checked_mul(2)
            .expect("some budget fits one read and its resume");
    }
    let told = expired_together(fuel, CALLERS);
    assert_eq!(told.len(), CALLERS, "every caller parked at {fuel}");
    assert!(all_expired(&told), "{told:?} on a budget of {fuel}");
}
