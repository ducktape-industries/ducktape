use std::path::Path;

use abi::kernel::validators;
use abi::role;
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_awaiter::Plan;
use fixture_wasm::{AWAITER, AWAITS, BLOBS, HALO, IDENTITY, PROGRAMS, VALSET};
use host::{Applied, Block, BlockId, Founding, Genesis, Host, Limits, Submission, Tip};
use tokio::sync::oneshot;

use super::*;

const TIME: u64 = 1_700_000_000;
const SIGNER: &[u8] = b"signer";
const V1: &[u8] = b"v1";
const V2: &[u8] = b"v2";
const EPOCH_LENGTH: u64 = 4;

type Ctx = deterministic::Context;

fn founding(program: &str, code: &[u8], params: Vec<u8>, roles: &[&str]) -> Founding {
    Founding {
        program: program.to_owned(),
        code: code.to_vec(),
        params,
        roles: roles.iter().map(|role| (*role).to_owned()).collect(),
    }
}

fn member(key: &[u8]) -> validators::Member {
    let name = String::from_utf8_lossy(key).into_owned();
    validators::Member {
        key: key.to_vec(),
        address: Some(format!("{name}:1")),
        halo: format!("{name}:1"),
    }
}

fn genesis(members: &[&[u8]]) -> Genesis {
    let halo = fixture_halo::Genesis { lanes: Vec::new() };
    let identity = abi::encode(&vec![(SIGNER.to_vec(), 1u64)]);
    Genesis {
        network: b"net".to_vec(),
        validators: members.iter().map(|key| member(key)).collect(),
        programs: vec![
            founding("programs", PROGRAMS, Vec::new(), &[role::PROGRAMS]),
            founding("valset", VALSET, Vec::new(), &[role::VALIDATORS]),
            founding("identity", IDENTITY, identity, &[role::IDENTITY]),
            founding("blobs", BLOBS, Vec::new(), &[role::BLOBS]),
            founding("awaits", AWAITS, Vec::new(), &[role::AWAITS]),
            founding("halo", HALO, abi::encode(&halo), &[role::HALO]),
            founding("awaiter", AWAITER, Vec::new(), &[]),
        ],
        blobs: Vec::new(),
        hooks: Vec::new(),
        limits: Some(Limits::default()),
        epoch_length: EPOCH_LENGTH,
        time: TIME,
        member_cap: 16,
        block_time_ms: std::num::NonZeroU64::MIN,
        founder: None,
        queries: validators::QueryPolicy::Signed,
    }
}

async fn found(context: Ctx, dir: &Path, members: &[&[u8]]) -> Host<Ctx> {
    Host::found(context, "net", dir, block_id(0), genesis(members))
        .await
        .unwrap()
        .0
}

fn block_id(height: u64) -> BlockId {
    let mut id = [0u8; 32];
    id[..8].copy_from_slice(&height.to_be_bytes());
    id
}

fn signed(signer: &[u8], target: &str, payload: Vec<u8>) -> Submission {
    Submission {
        signer: signer.to_vec(),
        anchor: Tip {
            height: 0,
            id: block_id(0),
        },
        salt: None,
        target: target.to_owned(),
        payload,
        client: None,
    }
}

fn read(query: &[u8]) -> Submission {
    let asked = Op::Read {
        target: "oracle".into(),
        query: query.to_vec(),
    };
    let plan = Plan {
        target: reads::PROGRAM.into(),
        acting: None,
        carried: false,
        asks: vec![abi::encode(&asked)],
        together: false,
        kept: 0,
        fail: false,
        spin: false,
    };
    signed(SIGNER, "awaiter", abi::encode(&plan))
}

fn refuse(signer: &[u8], id: u64, at: u64) -> Submission {
    let outcome = Err(Refusal::new(reason::INVALID_INPUT, "refused"));
    let op = Op::Answer { id, at, outcome };
    signed(signer, reads::PROGRAM, abi::encode(&op))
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

fn follow(reading: &mut Reading, host: &Host<Ctx>, identity: &[u8], applied: &Applied) {
    follow_signed(reading, host, identity, applied, &[]);
}

fn follow_signed(
    reading: &mut Reading,
    host: &Host<Ctx>,
    identity: &[u8],
    applied: &Applied,
    signed: &[(&[u8], u64)],
) {
    let height = applied.height;
    let signed = signed
        .iter()
        .map(|(key, height)| (key.to_vec(), *height))
        .collect();
    reading
        .follow(
            &host.source(),
            identity,
            &signed,
            height,
            height,
            &applied.writes,
        )
        .unwrap();
}

fn open(reading: &Reading) -> Vec<u64> {
    reading.open.keys().copied().collect()
}

fn mine(reading: &Reading) -> Vec<u64> {
    reading.slots.keys().copied().collect()
}

#[test]
fn the_worker_takes_each_read_a_block_opens_and_lets_go_of_each_one_a_block_closes() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1]).await;
        let mut reading = Reading::default();
        let first = apply(&mut host, 1, vec![read(b"first")]).await;
        follow(&mut reading, &host, V1, &first);
        let [asked] = open(&reading)[..] else {
            panic!("one read is open");
        };
        assert_eq!(mine(&reading), vec![asked], "the only member answers it");
        assert_eq!(reading.at, Some(1));
        let second = apply(&mut host, 2, vec![read(b"second"), refuse(V1, asked, 1)]).await;
        follow(&mut reading, &host, V1, &second);
        let [later] = open(&reading)[..] else {
            panic!("the first read closed and the second is open");
        };
        assert_ne!(later, asked);
        assert_eq!(mine(&reading), vec![later]);
        assert_eq!(reading.at, Some(2));
    });
}

#[test]
fn the_worker_learns_a_block_s_reads_from_its_writes_and_reads_the_rows_only_after_a_gap() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1]).await;
        let mut reading = Reading::default();
        let first = apply(&mut host, 1, Vec::new()).await;
        follow(&mut reading, &host, V1, &first);
        assert!(open(&reading).is_empty());
        let second = apply(&mut host, 2, vec![read(b"asked at 2")]).await;
        let unwritten = Applied {
            writes: Default::default(),
            ..second.clone()
        };
        follow(&mut reading, &host, V1, &unwritten);
        assert!(
            open(&reading).is_empty(),
            "the worker hears a read from its block's writes, never from the rows"
        );
        assert_eq!(reading.at, Some(2));
        let third = apply(&mut host, 3, Vec::new()).await;
        follow(&mut reading, &host, V1, &third);
        assert!(
            open(&reading).is_empty(),
            "the next block in line wrote none"
        );
        apply(&mut host, 4, Vec::new()).await;
        let fifth = apply(&mut host, 5, Vec::new()).await;
        follow(&mut reading, &host, V1, &fifth);
        assert_eq!(
            open(&reading).len(),
            1,
            "a block past the next one makes the worker read the rows"
        );
        assert_eq!(mine(&reading), open(&reading));
        assert_eq!(reading.at, Some(5));
    });
}

#[test]
fn the_worker_keeps_a_read_another_member_answers_open_and_does_not_take_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1]).await;
        let mut reading = Reading::default();
        let first = apply(&mut host, 1, vec![read(b"another member's")]).await;
        follow(&mut reading, &host, V2, &first);
        assert_eq!(open(&reading).len(), 1);
        assert!(mine(&reading).is_empty());
    });
}

#[test]
fn the_worker_keeps_its_reads_across_an_epoch_and_reads_who_answers_once_for_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1]).await;
        let mut reading = Reading::default();
        let first = apply(&mut host, 1, Vec::new()).await;
        follow(&mut reading, &host, V1, &first);
        let asked = apply(&mut host, 2, vec![read(b"asked before the epoch ends")]).await;
        follow(&mut reading, &host, V1, &asked);
        let taken = mine(&reading);
        assert_eq!(taken.len(), 1);
        let seated = |reading: &Reading, height: u64| {
            let responders = reading.responders.as_ref().expect("an epoch is seated");
            responders.answer_at(height)
        };
        assert!(seated(&reading, EPOCH_LENGTH - 1) && !seated(&reading, EPOCH_LENGTH));
        let closing = apply(&mut host, EPOCH_LENGTH - 1, Vec::new()).await;
        follow(&mut reading, &host, V1, &closing);
        assert!(
            seated(&reading, EPOCH_LENGTH) && seated(&reading, 2 * EPOCH_LENGTH - 1),
            "the block that ends an epoch seats the next one's members"
        );
        assert_eq!(mine(&reading), taken);
    });
}

#[test]
fn a_read_passes_to_the_next_validator_once_a_block_shows_the_one_before_it_stopped_signing() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1, V2]).await;
        let asked = apply(&mut host, 1, vec![read(b"whose turn")]).await;
        let mut readings = [(V1, Reading::default()), (V2, Reading::default())];
        for (key, reading) in &mut readings {
            follow_signed(reading, &host, key, &asked, &[(V1, 1), (V2, 1)]);
        }
        let [(_, first), (_, second)] = &readings;
        assert_eq!(open(first), open(second));
        readings.sort_by_key(|(_, reading)| mine(reading).is_empty());
        let [(first, first_reading), (second, second_reading)] = &mut readings;
        assert_eq!(mine(first_reading).len(), 1, "one validator runs the read");
        assert!(mine(second_reading).is_empty());
        let next = apply(&mut host, 2, Vec::new()).await;
        follow_signed(
            second_reading,
            &host,
            second,
            &next,
            &[(first, 1), (second, 2)],
        );
        assert!(
            mine(second_reading).is_empty(),
            "a vote for the newest block may still be on its way"
        );
        let later = apply(&mut host, 3, Vec::new()).await;
        follow_signed(
            second_reading,
            &host,
            second,
            &later,
            &[(first, 1), (second, 3)],
        );
        assert_eq!(mine(second_reading), open(second_reading));
    });
}

fn running(slot: &mut Slot) -> oneshot::Receiver<()> {
    let (alive, ended) = oneshot::channel::<()>();
    slot.work = Work::Running(tokio::spawn(async move {
        let _alive = alive;
        std::future::pending::<()>().await;
    }));
    ended
}

fn answer(id: u64) -> Op {
    let entry = Entry {
        id: BlobId::Sha256([1; 32]),
        len: 1,
        kind: reads::KIND.into(),
    };
    Op::Answer {
        id,
        at: 1,
        outcome: Ok(entry),
    }
}

#[tokio::test]
async fn an_answer_whose_bytes_no_member_holds_makes_the_worker_run_the_read_again() {
    let mut slot = Slot::default();
    slot.waits_on(Some(3));
    let _looking = running(&mut slot);
    slot.sought(2, false);
    assert!(
        matches!(slot.work, Work::Running(_)),
        "bytes of another answer say nothing of this one"
    );
    slot.sought(3, true);
    assert!(
        matches!(slot.work, Work::Held),
        "the blobs role is waited on"
    );
    let _looking = running(&mut slot);
    slot.sought(3, false);
    assert!(matches!(slot.work, Work::Lost));
    let _asking = running(&mut slot);
    slot.answered(Some(3), Some((answer(7), None)));
    assert!(matches!(&slot.work, Work::Saying(saying) if saying.op == answer(7)));
}

#[tokio::test]
async fn work_begun_for_a_row_that_moved_on_ends_and_what_it_found_is_not_said() {
    let mut slot = Slot::default();
    let asking = running(&mut slot);
    slot.waits_on(Some(3));
    asking.await.unwrap_err();
    slot.answered(None, Some((answer(7), None)));
    assert!(matches!(slot.work, Work::Unbegun));
    let looking = running(&mut slot);
    slot.waits_on(Some(3));
    assert!(
        matches!(slot.work, Work::Running(_)),
        "the row did not move"
    );
    slot.waits_on(Some(4));
    looking.await.unwrap_err();
    slot.sought(3, false);
    assert!(matches!(slot.work, Work::Unbegun));
}

#[tokio::test]
async fn a_read_the_stopping_node_gave_up_begins_again_at_the_next_block() {
    let mut slot = Slot::default();
    let _asking = running(&mut slot);
    slot.answered(None, None);
    assert!(matches!(slot.work, Work::Unbegun));
}

#[test]
fn what_the_node_refuses_of_an_answer_is_the_answer_its_asker_hears() {
    let mut saying = Saying {
        op: answer(7),
        reply: Some(Framed {
            entries: Vec::new(),
            framed: Vec::new(),
        }),
        frame: None,
    };
    untaken(7, &mut saying, Refusal::new(reason::ANCHOR, "too late"));
    assert_eq!(saying.op, answer(7), "signed at a newer block, it may land");
    assert!(saying.reply.is_some());
    let too_big = Refusal::new(reason::CAPACITY, "a frame larger than a block");
    untaken(7, &mut saying, too_big.clone());
    let told = Op::Answer {
        id: 7,
        at: 1,
        outcome: Err(too_big.clone()),
    };
    assert_eq!(saying.op, told);
    assert!(saying.reply.is_none());
    saying.op = Op::Reply {
        id: 7,
        at: 1,
        body: b"found".to_vec(),
    };
    untaken(7, &mut saying, too_big);
    assert_eq!(saying.op, told);
}

#[test]
fn a_reply_of_one_piece_goes_in_the_answer_s_frame_and_any_other_as_a_blob_beside_it() {
    let piece = vec![7; blob::FRAME_BYTES as usize];
    let longer = vec![7; piece.len() + 1];
    let (op, beside) = given(7, 1, piece.clone(), true).unwrap();
    assert!(beside.is_none());
    let reply = Op::Reply {
        id: 7,
        at: 1,
        body: piece.clone(),
    };
    assert!(op == reply, "the frame brings the reply whole");
    for (body, replies) in [(longer, true), (piece, false)] {
        let (op, beside) = given(7, 1, body.clone(), replies).unwrap();
        let beside = beside.expect("the reply travels beside the frame");
        assert!(beside.framed == blob::frame(reads::KIND, &body).unwrap());
        let Op::Answer {
            outcome: Ok(named), ..
        } = op
        else {
            panic!("the answer names the blob");
        };
        assert_eq!(named.id, beside.entries[0].id);
    }
}

#[test]
fn work_that_waits_holds_no_thread_of_the_ones_that_compute() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let (stands, stood) = oneshot::channel();
        let (brings, brought) = oneshot::channel();
        let waiting = tokio::spawn(offload_waiting(async move {
            stands.send(()).unwrap();
            let first: u64 = brought.await.unwrap();
            first + 1
        }));
        stood.await.unwrap();
        let beside = crate::offload(|| 41).await.unwrap();
        brings.send(beside).unwrap();
        assert_eq!(waiting.await.unwrap().unwrap(), 42);
    });
}
