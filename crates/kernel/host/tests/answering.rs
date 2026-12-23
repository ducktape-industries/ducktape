//! Reads a program asks the kernel for: the call parks its frame until a validator answers. A frame
//! that brings the reply resumes it in that block; one that names the reply's blob, once the blobs
//! role holds that blob.
#[path = "answering/preparation.rs"]
mod preparation;
#[path = "answering/preparation_pin.rs"]
mod preparation_pin;

use std::path::Path;

use abi::kernel::validators;
use abi::role;
use abi::role::reads::{self, Entry, Op, Product, Read, Row, State};
use abi::{BlobId, Outcome, Receipt, Refusal, Scan, reason};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_awaiter::{Finished, Plan};
use fixture_halo as halo;
use fixture_programs::Change;
use fixture_wasm::{AWAITER, AWAITS, BLOBS as BLOBS_PROGRAM, HALO, IDENTITY, PROGRAMS, VALSET};
use host::{
    Applied, BLOBS, Block, BlockId, Founding, Genesis, Host, Layer, Limits, NETWORK, PARKED,
    ReadsMoved, Submission, Tip,
};
use preparation::{one_preparation, prepare, prepared};

const TIME: u64 = 1_700_000_000;
const SIGNER: &[u8] = b"signer";
const V1: &[u8] = b"v1";
const V2: &[u8] = b"v2";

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
    genesis_with(members, Limits::default())
}

fn genesis_with(members: &[&[u8]], limits: Limits) -> Genesis {
    Genesis {
        network: b"net".to_vec(),
        validators: members.iter().map(|key| member(key)).collect(),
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
            founding(
                "halo",
                HALO,
                abi::encode(&halo::Genesis { lanes: Vec::new() }),
                &[role::HALO],
            ),
            founding("awaiter", AWAITER, Vec::new(), &[]),
        ],
        blobs: Vec::new(),
        hooks: Vec::new(),
        limits: Some(limits),
        epoch_length: 1_000,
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

async fn apply(host: &mut Host<Ctx>, height: u64, submissions: Vec<Submission>) -> Applied {
    let block = Block {
        height,
        id: block_id(height),
        time: TIME + height,
        submissions,
    };
    host.apply(block).await.unwrap()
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

const ASKED_AT: u64 = 1;

fn answer(signer: &[u8], id: u64, outcome: Result<Entry, Refusal>) -> Submission {
    answer_at(signer, id, ASKED_AT, outcome)
}

fn answer_at(signer: &[u8], id: u64, at: u64, outcome: Result<Entry, Refusal>) -> Submission {
    let op = Op::Answer { id, at, outcome };
    signed(signer, reads::PROGRAM, abi::encode(&op))
}

fn ready(signer: &[u8], id: u64) -> Submission {
    signed(signer, reads::PROGRAM, abi::encode(&Op::Ready { id }))
}

fn reply(signer: &[u8], id: u64, at: u64, body: &[u8]) -> Submission {
    let body = body.to_vec();
    let op = Op::Reply { id, at, body };
    signed(signer, reads::PROGRAM, abi::encode(&op))
}

fn replied(body: &[u8]) -> Read {
    let framed = blob::frame(reads::KIND, body).unwrap();
    let entry = blob::contract::Entry::of(&framed).unwrap();
    Read {
        entry: Entry {
            id: entry.id,
            len: entry.len,
            kind: entry.kind,
        },
        at: ASKED_AT,
    }
}

fn receipt(signer: &[u8], bundle: u64) -> Submission {
    let op = blob::contract::Op::Receipt { bundle };
    signed(signer, "blobs", abi::encode(&op))
}

fn entry(seed: u8, len: u64) -> Entry {
    Entry {
        id: BlobId::Sha256([seed; 32]),
        len,
        kind: reads::KIND.into(),
    }
}

fn refusal(receipt: &Receipt) -> &Refusal {
    match &receipt.outcome {
        Outcome::Applied { .. } => panic!("{} was applied: {receipt:?}", receipt.program),
        Outcome::Rejected(refusal) => refusal,
    }
}

fn applied(receipt: &Receipt) {
    if let Outcome::Rejected(refusal) = &receipt.outcome {
        panic!("{} was rejected: {refusal}", receipt.program);
    }
}

fn find<'r>(receipt: &'r Receipt, program: &str) -> Vec<&'r Receipt> {
    let mut found = Vec::new();
    if receipt.program == program {
        found.push(receipt);
    }
    for nested in &receipt.nested {
        found.extend(find(nested, program));
    }
    found
}

fn finished(receipt: &Receipt) -> Finished {
    finished_by(receipt, "awaiter")
}

fn finished_by(receipt: &Receipt, program: &str) -> Finished {
    let runs = find(receipt, program);
    let last = runs.last().expect("the awaiter ran");
    match &last.outcome {
        Outcome::Applied { output } => abi::decode(output).unwrap(),
        Outcome::Rejected(refusal) => panic!("the awaiter was rejected: {refusal}"),
    }
}

fn frames(host: &Host<Ctx>) -> usize {
    host.view(Layer::Confirmed)
        .scan(PARKED, &Scan::prefix(b"frame/"))
        .unwrap()
        .len()
}

fn open_reads(host: &Host<Ctx>) -> Vec<(u64, Row)> {
    let prefix = b"read/";
    host.view(Layer::Confirmed)
        .scan(PARKED, &Scan::prefix(prefix))
        .unwrap()
        .into_iter()
        .map(|row| {
            let id = u64::from_be_bytes(row.key[prefix.len()..].try_into().unwrap());
            (id, abi::decode(&row.value).unwrap())
        })
        .collect()
}

fn one_read(host: &Host<Ctx>) -> (u64, Row) {
    let open = open_reads(host);
    let [read]: [(u64, Row); 1] = open.try_into().expect("one read is open");
    read
}

fn rostered(host: &Host<Ctx>, id: &BlobId) -> bool {
    host.view(Layer::Confirmed)
        .get(BLOBS, &abi::encode(id))
        .unwrap()
        .is_some()
}

async fn in_custody(host: &Host<Ctx>, seeds: [u8; 2]) -> [bool; 2] {
    let mut held = [false; 2];
    for (held, seed) in held.iter_mut().zip(seeds) {
        *held = host.source().holds(&entry(seed, 0).id, TIME).await.unwrap();
    }
    held
}

type Shape = Vec<(String, usize, Option<usize>)>;

fn shape(applied: &Applied) -> Shape {
    applied
        .writes
        .programs
        .iter()
        .flat_map(|(program, keys)| {
            keys.iter()
                .map(move |(key, value)| (program.clone(), key.len(), value.as_ref().map(Vec::len)))
        })
        .collect()
}

fn assigned(host: &Host<Ctx>, id: u64) -> Vec<u8> {
    let keys: Vec<Vec<u8>> = host
        .epoch_members(0)
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|member| member.key)
        .collect();
    reads::assigned(id, &keys).unwrap().to_vec()
}

#[test]
fn a_read_parks_its_caller_and_its_query_never_runs_in_the_block() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1]).await;
        let block = apply(&mut host, 1, vec![read(b"grep /shared")]).await;
        applied(&block.submissions[0]);
        assert_eq!(frames(&host), 1, "the caller parks on its read");
        let (_, row) = one_read(&host);
        let expected = Row {
            requester: "awaiter".into(),
            target: "oracle".into(),
            query: b"grep /shared".to_vec(),
            made: 1,
            state: State::Asked,
        };
        assert_eq!(row, expected);
        assert!(
            find(&block.submissions[0], "oracle").is_empty(),
            "the read's target never runs in the caller's block"
        );
    });
}

async fn answered_and_resumed(context: Ctx, dir: &Path, asked: Entry) -> (Applied, Applied) {
    let mut host = found(context, dir, &[V1]).await;
    apply(&mut host, 1, vec![read(b"grep /shared")]).await;
    let (id, _) = one_read(&host);
    let answering = apply(&mut host, 2, vec![answer(V1, id, Ok(asked.clone()))]).await;
    applied(&answering.submissions[0]);
    let (_, row) = one_read(&host);
    let read = Read {
        entry: asked.clone(),
        at: ASKED_AT,
    };
    assert_eq!(
        row.state,
        State::Putting {
            bundle: 0,
            read: read.clone()
        }
    );
    assert_eq!(frames(&host), 1, "the caller waits until the blob is held");
    let early = apply(&mut host, 3, vec![ready(b"anyone", id), receipt(V1, 0)]).await;
    assert_eq!(refusal(&early.submissions[0]).reason, reason::WRONG_STATE);
    applied(&early.submissions[1]);
    assert!(!rostered(&host, &asked.id));
    let resuming = apply(&mut host, 4, vec![ready(b"anyone else", id)]).await;
    applied(&resuming.submissions[0]);
    let done = finished(&resuming.submissions[0]);
    assert_eq!(done.answers, vec![Ok(abi::encode(&read))]);
    assert_eq!(frames(&host), 0);
    assert!(open_reads(&host).is_empty());
    assert!(rostered(&host, &asked.id), "the caller holds the blob");
    assert!(
        !host.blobs().has(&asked.id).unwrap(),
        "no frame needed the blob's bytes"
    );
    (answering, resuming)
}

#[test]
fn a_renamed_program_gets_the_read_and_the_preparation_it_asked_under_its_old_id() {
    const RENAMED: &str = "owner/awaiter";

    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1]).await;
        let asked = vec![read(b"grep /shared"), prepare(b"captured bytes", 4)];
        apply(&mut host, ASKED_AT, asked).await;
        let rename = Change::Rename {
            from: "awaiter".into(),
            to: RENAMED.into(),
        };
        let renaming = signed(SIGNER, "programs", abi::encode(&rename));
        apply(&mut host, 2, vec![renaming]).await;
        apply(&mut host, 3, Vec::new()).await;
        assert_eq!(frames(&host), 2);
        let (read_id, read_row) = one_read(&host);
        let (prepare_id, prepare_row) = one_preparation(&host);
        assert_eq!(
            read_row.requester, "awaiter",
            "a row names its asker's place"
        );
        assert_eq!(prepare_row.requester, "awaiter");

        let product = Product {
            reply: entry(8, 30),
            produced: vec![entry(9, 20)],
        };
        let answers = vec![
            answer(V1, read_id, Ok(entry(7, 10))),
            prepared(V1, prepare_id, ASKED_AT, Ok(product.clone())),
        ];
        let answering = apply(&mut host, 4, answers).await;
        answering.submissions.iter().for_each(applied);
        let held = apply(&mut host, 5, vec![receipt(V1, 0), receipt(V1, 1)]).await;
        held.submissions.iter().for_each(applied);
        let readied = vec![ready(b"anyone", read_id), ready(b"anyone", prepare_id)];
        let resuming = apply(&mut host, 6, readied).await;
        for (receipt, entry) in resuming
            .submissions
            .iter()
            .zip([entry(7, 10), product.reply])
        {
            applied(receipt);
            let read = Read {
                entry: entry.clone(),
                at: ASKED_AT,
            };
            let done = finished_by(receipt, RENAMED);
            assert_eq!(done.answers, vec![Ok(abi::encode(&read))]);
            assert!(rostered(&host, &entry.id));
        }
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn the_answer_and_its_resume_write_the_same_for_ten_kilobytes_and_ten_megabytes() {
    deterministic::Runner::default().start(|context| async move {
        let small_dir = tempfile::tempdir().unwrap();
        let large_dir = tempfile::tempdir().unwrap();
        let (small_answer, small_resume) =
            answered_and_resumed(context.child("small"), small_dir.path(), entry(1, 10 << 10))
                .await;
        let (large_answer, large_resume) =
            answered_and_resumed(context.child("large"), large_dir.path(), entry(2, 10 << 20))
                .await;
        assert_eq!(shape(&small_answer), shape(&large_answer));
        assert_eq!(shape(&small_resume), shape(&large_resume));
    });
}

#[test]
fn with_no_member_seated_a_read_is_refused_at_once() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[]).await;
        let block = apply(&mut host, 1, vec![read(b"grep /shared")]).await;
        let done = finished(&block.submissions[0]);
        assert_eq!(done.answers, vec![Err(reads::unserved())]);
        assert_eq!(frames(&host), 0);
        assert!(open_reads(&host).is_empty());
    });
}

#[test]
fn any_validator_answers_a_read_and_nobody_else_does() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1, V2]).await;
        apply(&mut host, 1, vec![read(b"grep /shared")]).await;
        let (id, _) = one_read(&host);
        let first = assigned(&host, id);
        let other = [V1, V2]
            .into_iter()
            .find(|key| *key != first.as_slice())
            .unwrap();
        let answers = vec![
            answer(b"stranger", id, Ok(entry(1, 1))),
            answer(other, id, Ok(entry(1, 1))),
        ];
        let block = apply(&mut host, 2, answers).await;
        assert_eq!(refusal(&block.submissions[0]).reason, reason::UNAUTHORIZED);
        applied(&block.submissions[1]);
        let late = apply(&mut host, 3, vec![answer(other, id + 1, Ok(entry(1, 1)))]).await;
        assert_eq!(refusal(&late.submissions[0]).reason, reason::NOT_FOUND);
    });
}

#[test]
fn a_member_that_joined_by_invite_answers_no_read() {
    const RESIDENT: &[u8] = b"resident";
    const EPOCH: u64 = 4;
    let seated = PrivateKey::from_seed(1).public_key();
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut founding = genesis(&[seated.as_ref()]);
        founding.epoch_length = EPOCH;
        let founded = Host::found(context, "net", dir.path(), block_id(0), founding);
        let mut host = founded.await.unwrap().0;
        let enroll = fixture_valset::Op::Enroll {
            address: None,
            halo: "resident:1".to_owned(),
            invite: None,
        };
        let joined = signed(RESIDENT, "valset", abi::encode(&enroll));
        let block = apply(&mut host, 1, vec![joined]).await;
        applied(&block.submissions[0]);
        for height in 2..EPOCH {
            apply(&mut host, height, Vec::new()).await;
        }
        let members = host.epoch_members(1).unwrap().unwrap();
        assert!(members.iter().any(|member| member.key == RESIDENT));
        for asked in [EPOCH, EPOCH + 2] {
            let query = format!("asked at {asked}");
            apply(&mut host, asked, vec![read(query.as_bytes())]).await;
            let (id, _) = one_read(&host);
            let made_up = Refusal::new(reason::INVALID_INPUT, "made up");
            let answers = vec![
                answer_at(RESIDENT, id, asked, Err(made_up.clone())),
                answer_at(seated.as_ref(), id, asked, Err(made_up)),
            ];
            let block = apply(&mut host, asked + 1, answers).await;
            assert_eq!(refusal(&block.submissions[0]).reason, reason::UNAUTHORIZED);
            applied(&block.submissions[1]);
        }
    });
}

#[test]
fn an_answer_read_before_its_ask_or_after_its_own_block_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1]).await;
        apply(&mut host, 1, vec![read(b"grep /shared")]).await;
        let (id, _) = one_read(&host);
        let answers = vec![
            answer_at(V1, id, ASKED_AT - 1, Ok(entry(1, 1))),
            answer_at(V1, id, 3, Ok(entry(1, 1))),
            answer_at(V1, id, 2, Ok(entry(1, 1))),
        ];
        let block = apply(&mut host, 2, answers).await;
        assert_eq!(refusal(&block.submissions[0]).reason, reason::INVALID_INPUT);
        assert_eq!(refusal(&block.submissions[1]).reason, reason::INVALID_INPUT);
        applied(&block.submissions[2]);
    });
}

#[test]
fn a_read_waits_for_its_answer_however_many_blocks_pass() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1]).await;
        apply(&mut host, ASKED_AT, vec![read(b"grep /shared")]).await;
        let (id, row) = one_read(&host);
        let long_past = ASKED_AT + 2 * reads::WAIT;
        for height in ASKED_AT + 1..long_past {
            apply(&mut host, height, Vec::new()).await;
        }
        assert_eq!(one_read(&host), (id, row));
        let failed = Refusal::new(reason::CORRUPT, "the validator failed");
        let answers = vec![answer(V1, id, Err(failed.clone()))];
        let block = apply(&mut host, long_past, answers).await;
        assert_eq!(finished(&block.submissions[0]).answers, vec![Err(failed)]);
        assert_eq!(frames(&host), 0);
        assert!(open_reads(&host).is_empty());
    });
}

#[test]
fn an_answer_whose_bytes_nobody_holds_is_given_again_until_the_validators_hold_one() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1]).await;
        apply(&mut host, ASKED_AT, vec![read(b"grep /shared")]).await;
        let (id, _) = one_read(&host);
        apply(&mut host, 2, vec![answer(V1, id, Ok(entry(1, 1)))]).await;
        let again = vec![answer(V1, id, Ok(entry(2, 1)))];
        let again = apply(&mut host, 3, again).await;
        applied(&again.submissions[0]);
        let (_, row) = one_read(&host);
        let second = Read {
            entry: entry(2, 1),
            at: ASKED_AT,
        };
        let put = State::Putting {
            bundle: 1,
            read: second.clone(),
        };
        assert_eq!(row.state, put);
        let first_arrives = vec![receipt(V1, 0), ready(b"anyone", id)];
        let block = apply(&mut host, 4, first_arrives).await;
        assert_eq!(refusal(&block.submissions[1]).reason, reason::WRONG_STATE);
        let second_arrives = vec![receipt(V1, 1), answer(V1, id, Ok(entry(3, 1)))];
        let block = apply(&mut host, 5, second_arrives).await;
        assert_eq!(refusal(&block.submissions[1]).reason, reason::WRONG_STATE);
        let block = apply(&mut host, 6, vec![ready(b"after custody", id)]).await;
        let done = finished(&block.submissions[0]);
        assert_eq!(done.answers, vec![Ok(abi::encode(&second))]);
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn a_read_leaves_nothing_in_custody_once_its_caller_holds_the_reply() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path(), &[V1]).await;
        apply(&mut host, ASKED_AT, vec![read(b"grep /shared")]).await;
        let (id, _) = one_read(&host);
        apply(&mut host, 2, vec![answer(V1, id, Ok(entry(1, 1)))]).await;
        apply(&mut host, 3, vec![receipt(V1, 0)]).await;
        assert_eq!(in_custody(&host, [1, 2]).await, [true, false]);
        apply(&mut host, 4, vec![ready(b"anyone", id)]).await;
        assert_eq!(in_custody(&host, [1, 2]).await, [false, false]);
        assert!(rostered(&host, &entry(1, 1).id), "its caller holds it");
    });
}

#[test]
fn an_answer_another_takes_the_place_of_leaves_custody_as_the_other_lands() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path(), &[V1]).await;
        apply(&mut host, ASKED_AT, vec![read(b"grep /shared")]).await;
        let (id, _) = one_read(&host);
        apply(&mut host, 2, vec![answer(V1, id, Ok(entry(1, 1)))]).await;
        apply(&mut host, 3, vec![answer(V1, id, Ok(entry(2, 1)))]).await;
        let arrived = apply(&mut host, 4, vec![receipt(V1, 0), receipt(V1, 1)]).await;
        assert_eq!(refusal(&arrived.submissions[0]).reason, reason::NOT_FOUND);
        applied(&arrived.submissions[1]);
        assert_eq!(in_custody(&host, [1, 2]).await, [false, true]);

        apply(&mut host, 5, vec![ready(b"anyone", id), read(b"again")]).await;
        let (id, _) = one_read(&host);
        apply(&mut host, 6, vec![answer_at(V1, id, 5, Ok(entry(3, 1)))]).await;
        let failed = Err(Refusal::new(reason::CORRUPT, "the validator failed"));
        let closed = apply(&mut host, 7, vec![answer_at(V1, id, 5, failed)]).await;
        applied(&closed.submissions[0]);
        assert!(open_reads(&host).is_empty());
        let arrived = apply(&mut host, 8, vec![receipt(V1, 2)]).await;
        assert_eq!(refusal(&arrived.submissions[0]).reason, reason::NOT_FOUND);
        assert_eq!(in_custody(&host, [2, 3]).await, [false, false]);
    });
}

#[test]
fn a_reply_in_its_answer_s_frame_resumes_the_caller_in_that_block() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path(), &[V1]).await;
        apply(&mut host, ASKED_AT, vec![read(b"grep /shared")]).await;
        let (id, _) = one_read(&host);
        let answers = vec![
            reply(V1, id, ASKED_AT, b"found"),
            reply(V1, id, ASKED_AT, b"found again"),
        ];
        let block = apply(&mut host, 2, answers).await;
        applied(&block.submissions[0]);
        let told = replied(b"found");
        let done = finished(&block.submissions[0]);
        assert_eq!(done.answers, vec![Ok(abi::encode(&told))]);
        assert_eq!(refusal(&block.submissions[1]).reason, reason::NOT_FOUND);
        assert_eq!(frames(&host), 0);
        assert!(open_reads(&host).is_empty());
        let reply = told.entry.id;
        assert!(rostered(&host, &reply), "the caller holds the reply");
        assert!(
            host.blobs().has(&reply).unwrap(),
            "the block brought the reply's bytes"
        );
        assert!(!rostered(&host, &replied(b"found again").entry.id));
        let in_custody = host.source().holds(&reply, TIME).await.unwrap();
        assert!(!in_custody, "no bundle was put for it");
    });
}

#[test]
fn a_reply_in_a_frame_is_taken_from_whom_and_when_an_answer_is() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path(), &[V1]).await;
        let asks = vec![read(b"grep /shared"), prepare(b"captured bytes", 4)];
        apply(&mut host, ASKED_AT, asks).await;
        let (id, _) = one_read(&host);
        let (preparation, _) = one_preparation(&host);
        let answers = vec![
            reply(b"stranger", id, ASKED_AT, b"found"),
            reply(V1, id, ASKED_AT - 1, b"found"),
            reply(V1, id, 3, b"found"),
            reply(V1, preparation, ASKED_AT, b"found"),
            answer(V1, id, Ok(entry(1, 1))),
        ];
        let block = apply(&mut host, 2, answers).await;
        let refused = |index: usize| refusal(&block.submissions[index]).reason.clone();
        assert_eq!(refused(0), reason::UNAUTHORIZED);
        assert_eq!(refused(1), reason::INVALID_INPUT);
        assert_eq!(refused(2), reason::INVALID_INPUT);
        assert_eq!(refused(3), reason::NOT_FOUND);
        applied(&block.submissions[4]);
        assert_eq!(frames(&host), 2);
        let held = vec![receipt(V1, 0), reply(V1, id, ASKED_AT, b"found")];
        let block = apply(&mut host, 3, held).await;
        applied(&block.submissions[0]);
        assert_eq!(refusal(&block.submissions[1]).reason, reason::WRONG_STATE);
    });
}

#[test]
fn a_reply_in_a_frame_takes_the_place_of_an_answer_whose_bytes_nobody_holds() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context, dir.path(), &[V1]).await;
        apply(&mut host, ASKED_AT, vec![read(b"grep /shared")]).await;
        let (id, _) = one_read(&host);
        apply(&mut host, 2, vec![answer(V1, id, Ok(entry(1, 1)))]).await;
        let block = apply(&mut host, 3, vec![reply(V1, id, ASKED_AT, b"found")]).await;
        let done = finished(&block.submissions[0]);
        assert_eq!(done.answers, vec![Ok(abi::encode(&replied(b"found")))]);
        assert_eq!(frames(&host), 0);
        let arrived = apply(&mut host, 4, vec![receipt(V1, 0)]).await;
        assert_eq!(refusal(&arrived.submissions[0]).reason, reason::NOT_FOUND);
    });
}

#[test]
fn a_query_the_member_refuses_answers_the_caller_with_that_refusal() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1]).await;
        apply(&mut host, 1, vec![read(b"grep /shared")]).await;
        let (id, _) = one_read(&host);
        let refused = Refusal::new(reason::TRAP, "out of fuel");
        let block = apply(&mut host, 2, vec![answer(V1, id, Err(refused.clone()))]).await;
        let done = finished(&block.submissions[0]);
        assert_eq!(done.answers, vec![Err(refused)]);
        assert_eq!(frames(&host), 0);
        assert!(open_reads(&host).is_empty());
    });
}

#[test]
fn a_program_cannot_answer_or_ready_a_read_and_a_frame_cannot_ask_one() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1]).await;
        let asked = Op::Read {
            target: "oracle".into(),
            query: Vec::new(),
        };
        let block = apply(
            &mut host,
            1,
            vec![signed(V1, reads::PROGRAM, abi::encode(&asked))],
        )
        .await;
        assert_eq!(refusal(&block.submissions[0]).reason, reason::UNSUPPORTED);
        let answering = Plan {
            target: reads::PROGRAM.into(),
            acting: None,
            carried: false,
            asks: vec![abi::encode(&Op::Ready { id: 0 })],
            together: false,
            kept: 0,
            fail: false,
            spin: false,
        };
        let block = apply(
            &mut host,
            2,
            vec![signed(SIGNER, "awaiter", abi::encode(&answering))],
        )
        .await;
        let done = finished(&block.submissions[0]);
        let [Err(refused)]: [Result<Vec<u8>, Refusal>; 1] = done.answers.try_into().unwrap() else {
            panic!("a program's Ready is refused");
        };
        assert_eq!(refused.reason, reason::UNSUPPORTED);
    });
}

#[test]
fn before_the_activation_height_reads_is_no_target_at_all() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1]).await;
        host.set_reads_from(u64::MAX);
        let block = apply(&mut host, 1, vec![read(b"grep /shared")]).await;
        let done = finished(&block.submissions[0]);
        let [Err(refused)]: [Result<Vec<u8>, Refusal>; 1] = done.answers.try_into().unwrap() else {
            panic!("the call is refused");
        };
        assert_eq!(refused.reason, reason::UNKNOWN_PROGRAM);
        assert!(open_reads(&host).is_empty());
        let block = apply(&mut host, 2, vec![answer(V1, 0, Ok(entry(1, 1)))]).await;
        assert_eq!(
            refusal(&block.submissions[0]).reason,
            reason::UNKNOWN_PROGRAM
        );
    });
}

#[test]
fn a_block_s_writes_name_each_read_it_opened_moved_and_closed() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut host = found(context.child("found"), dir.path(), &[V1]).await;
        let asked = apply(&mut host, ASKED_AT, vec![read(b"grep /shared")]).await;
        let (id, row) = one_read(&host);
        let moved = ReadsMoved::of(&asked.writes).unwrap();
        assert_eq!(moved.reads, vec![(id, Some(row))]);
        assert!(moved.preparations.is_empty());
        assert!(!moved.reseated, "the block seats no epoch's members");
        let idle = apply(&mut host, 2, Vec::new()).await;
        let moved = ReadsMoved::of(&idle.writes).unwrap();
        assert!(moved.reads.is_empty() && moved.preparations.is_empty());
        let answered = apply(&mut host, 3, vec![answer(V1, id, Ok(entry(1, 10)))]).await;
        let (_, putting) = one_read(&host);
        assert!(matches!(putting.state, State::Putting { .. }));
        let moved = ReadsMoved::of(&answered.writes).unwrap();
        assert_eq!(moved.reads, vec![(id, Some(putting))]);
        apply(&mut host, 4, vec![read(b"refused")]).await;
        let later = open_reads(&host)
            .into_iter()
            .map(|(open, _)| open)
            .find(|open| *open != id)
            .expect("a second read is open");
        let refused = Err(Refusal::new(reason::INVALID_INPUT, "refused"));
        let closed = apply(&mut host, 5, vec![answer_at(V1, later, 4, refused)]).await;
        let moved = ReadsMoved::of(&closed.writes).unwrap();
        assert_eq!(moved.reads, vec![(later, None)]);
        let mut seating = (*idle.writes).clone();
        let network = seating.programs.entry(NETWORK.to_owned()).or_default();
        network.insert(b"epoch/1".to_vec(), Some(Vec::new()));
        assert!(
            ReadsMoved::of(&seating).unwrap().reseated,
            "a block that writes an epoch's members says so"
        );
    });
}
