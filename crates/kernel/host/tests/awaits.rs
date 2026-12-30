//! Frames that await: a call answered at once resumes the frame in the same submission, a deferred
//! call parks it until the called program resolves the ticket or a code change ends it.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use abi::Receipt;
use abi::kernel::awaits::{self, Answer, Ticket, TicketRow};
use abi::kernel::{programs, validators};
use abi::role;
use abi::{
    BlobId, HostOp, HostReply, ItemRef, Message, Origin, Outcome, Principal, Purpose, Refusal,
    Scan, reason,
};
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_awaiter::{ANSWERS, Finished, Plan};
use fixture_halo as halo;
use fixture_oracle::{Ask, Op, owed_key};
use fixture_probe::{Reply, Step};
use fixture_programs::Change;
use fixture_relay::Script;
use fixture_wasm::{
    ACCESS, AWAITER, AWAITS, BLOBS as BLOBS_PROGRAM, HALO, IDENTITY, ORACLE, PROBE, PROGRAMS,
    RELAY, VALSET,
};
use host::clock::{Came, Work};
use host::{
    Applied, BLOBS, Block, BlockId, Founding, Genesis, Host, Layer, Limits, MAX_DEPTH, PARKED,
    Submission, Tip,
};
use state::{Commitment, SyncTarget, commitment_name};

const SIGNER: &[u8] = b"signer";
const OTHER: &[u8] = b"other";
const AGENT: u64 = 77;
const TIME: u64 = 1_700_000_000;
const RENAMED: &str = "owner/awaiter";

const ONE_PIECE_A_STEP: u64 = 0;

type Ctx = deterministic::Context;

fn founding(program: &str, code: &[u8], params: Vec<u8>) -> Founding {
    Founding {
        program: program.to_owned(),
        code: code.to_vec(),
        params,
        roles: roles_of(program),
    }
}

fn roles_of(program: &str) -> Vec<String> {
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
    roles.iter().map(|role| (*role).to_owned()).collect()
}

fn genesis() -> Genesis {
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
                abi::encode(&vec![
                    (SIGNER.to_vec(), 1u64),
                    (OTHER.to_vec(), 2),
                    (b"#runs/awaiter".to_vec(), AGENT),
                ]),
            ),
            founding("blobs", BLOBS_PROGRAM, Vec::new()),
            founding("awaits", AWAITS, Vec::new()),
            founding("awaiter", AWAITER, Vec::new()),
            founding("outer", AWAITER, Vec::new()),
            founding("oracle", ORACLE, Vec::new()),
            founding("echo", RELAY, Vec::new()),
            founding("ping", RELAY, Vec::new()),
            founding("probe", PROBE, abi::encode(&Vec::<Step>::new())),
            founding(
                "halo",
                HALO,
                abi::encode(&halo::Genesis { lanes: Vec::new() }),
            ),
            founding("access", ACCESS, Vec::new()),
        ],
        blobs: Vec::new(),
        hooks: Vec::new(),
        limits: Some(Limits::default()),
        epoch_length: 1_000,
        time: TIME,
        member_cap: 16,
        block_time_ms: std::num::NonZeroU64::MIN,
        founder: None,
        queries: abi::kernel::validators::QueryPolicy::Signed,
    }
}

async fn found(context: Ctx, dir: &Path) -> Host<Ctx> {
    found_as(context, "net", dir).await
}

async fn found_as(context: Ctx, name: &str, dir: &Path) -> Host<Ctx> {
    found_from(context, name, dir, genesis()).await
}

async fn found_from(context: Ctx, name: &str, dir: &Path, genesis: Genesis) -> Host<Ctx> {
    Host::found(context, name, dir, block_id(0), genesis)
        .await
        .unwrap()
        .0
}

fn block_id(height: u64) -> BlockId {
    let mut id = [0u8; 32];
    id[..8].copy_from_slice(&height.to_be_bytes());
    id
}

fn submit(target: &str, payload: Vec<u8>) -> Submission {
    Submission {
        signer: SIGNER.to_vec(),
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

fn block(height: u64, submissions: Vec<Submission>) -> Block {
    Block {
        height,
        id: block_id(height),
        time: TIME + height,
        submissions,
    }
}

async fn apply(host: &mut Host<Ctx>, height: u64, submissions: Vec<Submission>) -> Applied {
    host.apply(block(height, submissions)).await.unwrap()
}

fn plan(target: &str, asks: Vec<Vec<u8>>, together: bool, fail: bool) -> Vec<u8> {
    abi::encode(&Plan {
        target: target.into(),
        acting: None,
        carried: false,
        asks,
        together,
        kept: 0,
        fail,
        spin: false,
    })
}

fn note(bytes: &[u8]) -> Vec<u8> {
    abi::encode(&Script::Note(bytes.to_vec()))
}

fn later() -> Vec<u8> {
    abi::encode(&Ask::Later)
}

fn answer(ticket: Ticket, bytes: &[u8]) -> Submission {
    let answer = Ok(bytes.to_vec());
    submit("oracle", abi::encode(&Op::Answer { ticket, answer }))
}

fn output(receipt: &Receipt) -> &[u8] {
    match &receipt.outcome {
        Outcome::Applied { output } => output,
        Outcome::Rejected(refusal) => panic!("{} was rejected: {refusal}", receipt.program),
    }
}

fn sending(messages: Vec<(&str, Vec<u8>, bool)>) -> Vec<u8> {
    let messages = messages
        .into_iter()
        .map(|(target, payload, reply)| Message {
            target: target.into(),
            payload,
            reply,
            acting: None,
        })
        .collect();
    abi::encode(&Script::Send(messages))
}

fn answering(ticket: Ticket, bytes: &[u8]) -> Vec<u8> {
    abi::encode(&Op::Answer {
        ticket,
        answer: Ok(bytes.to_vec()),
    })
}

fn waits_in_a_chain(frames: u64) -> Vec<u8> {
    let last = plan("oracle", vec![later()], false, false);
    (1..frames).fold(last, |inner, _| plan("awaiter", vec![inner], false, false))
}

fn first_given(answer: &Answer) -> Answer {
    let finished = answer
        .as_ref()
        .ok()
        .and_then(|output| abi::decode::<Finished>(output).ok());
    match finished {
        Some(finished) => first_given(&finished.answers[0]),
        None => answer.clone(),
    }
}

fn refusal(receipt: &Receipt) -> &Refusal {
    match &receipt.outcome {
        Outcome::Applied { .. } => panic!("{} was applied", receipt.program),
        Outcome::Rejected(refusal) => refusal,
    }
}

fn find<'r>(receipt: &'r Receipt, program: &str) -> Vec<&'r Receipt> {
    let mut found = Vec::new();
    let here = receipt.program == program;
    if here {
        found.push(receipt);
    }
    for nested in &receipt.nested {
        found.extend(find(nested, program));
    }
    found
}

fn finished_in(receipt: &Receipt, program: &str) -> Finished {
    let runs = find(receipt, program);
    let last = runs.last().expect("the program ran");
    abi::decode(output(last)).unwrap()
}

fn stored(host: &Host<Ctx>, program: &str, key: &[u8]) -> Option<Vec<u8>> {
    host.view(Layer::Confirmed).get(program, key).unwrap()
}

fn answers(host: &Host<Ctx>, program: &str) -> Vec<Answer> {
    let bytes = stored(host, program, ANSWERS).expect("the program kept its answers");
    abi::decode(&bytes).unwrap()
}

fn frames(host: &Host<Ctx>) -> usize {
    host.view(Layer::Confirmed)
        .scan(PARKED, &Scan::prefix(b"frame/"))
        .unwrap()
        .len()
}

async fn ticket(host: &Host<Ctx>, ticket: Ticket) -> Option<TicketRow> {
    let asked = abi::encode(&awaits::Read::Ticket { ticket });
    let reply = host
        .query(Layer::Confirmed, TIME, Origin::System, "awaits", asked)
        .await
        .unwrap()
        .unwrap();
    let awaits::Reply::Ticket(row) = abi::decode(&reply).unwrap();
    row
}

#[test]
fn a_call_answered_at_once_resumes_the_frame_in_the_same_submission() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let asks = vec![note(b"first"), note(b"second")];
        let applied = apply(
            &mut host,
            1,
            vec![submit("awaiter", plan("echo", asks, false, false))],
        )
        .await;
        let finished = finished_in(&applied.submissions[0], "awaiter");
        assert_eq!(
            finished.answers,
            vec![Ok(b"tsrif".to_vec()), Ok(b"dnoces".to_vec())]
        );
        assert_eq!(finished.height, 1);
        assert_eq!(frames(&host), 0);
        assert!(find(&applied.submissions[0], "awaits").is_empty());
    });
}

#[test]
fn a_call_acts_as_an_account_only_when_identity_says_its_program_runs_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let asking = |acting| {
            let plan = Plan {
                target: "oracle".into(),
                acting,
                carried: false,
                asks: vec![abi::encode(&Ask::Sender)],
                together: false,
                kept: 0,
                fail: false,
                spin: false,
            };
            submit("awaiter", abi::encode(&plan))
        };
        let submissions = vec![asking(None), asking(Some(AGENT)), asking(Some(AGENT + 1))];
        let applied = apply(&mut host, 1, submissions).await;
        let answered = |index: usize| finished_in(&applied.submissions[index], "awaiter").answers;
        let [Ok(itself)]: [Answer; 1] = answered(0).try_into().unwrap() else {
            panic!("the call as itself is answered");
        };
        let itself: Option<Principal> = abi::decode(&itself).unwrap();
        assert!(
            matches!(itself, Some(Principal::Account(number)) if number != AGENT),
            "{itself:?}"
        );
        assert_eq!(
            answered(1),
            vec![Ok(abi::encode(&Some(Principal::Account(AGENT))))]
        );
        assert_eq!(
            answered(2),
            vec![Err(Refusal::new(reason::UNAUTHORIZED, "awaiter"))]
        );
    });
}

#[test]
fn a_carried_call_acts_as_the_account_and_shows_its_target_no_program() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let asking = |account, carried, ask: &Ask| {
            let plan = Plan {
                target: "oracle".into(),
                acting: Some(account),
                carried,
                asks: vec![abi::encode(ask)],
                together: false,
                kept: 0,
                fail: false,
                spin: false,
            };
            submit("awaiter", abi::encode(&plan))
        };
        let submissions = vec![
            asking(AGENT, true, &Ask::Sender),
            asking(AGENT, true, &Ask::Origin),
            asking(AGENT, false, &Ask::Origin),
            asking(AGENT + 1, true, &Ask::Sender),
        ];
        let applied = apply(&mut host, 1, submissions).await;
        let answered = |index: usize| finished_in(&applied.submissions[index], "awaiter").answers;
        assert_eq!(
            answered(0),
            vec![Ok(abi::encode(&Some(Principal::Account(AGENT))))]
        );
        assert_eq!(answered(1), vec![Ok(abi::encode(&abi::Origin::unsigned()))]);
        assert_eq!(
            answered(2),
            vec![Ok(abi::encode(&abi::Origin::Program("awaiter".into())))]
        );
        assert_eq!(
            answered(3),
            vec![Err(Refusal::new(reason::UNAUTHORIZED, "awaiter"))]
        );
    });
}

#[test]
fn a_deferred_call_parks_the_frame_until_the_called_program_answers() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let asks = vec![later(), later()];
        let applied = apply(
            &mut host,
            1,
            vec![submit("awaiter", plan("oracle", asks, false, false))],
        )
        .await;
        output(&applied.submissions[0]);
        assert_eq!(frames(&host), 1);
        assert!(stored(&host, "oracle", &owed_key(0)).is_some());
        let view = host.view(Layer::Confirmed);
        let images = view.scan(PARKED, &Scan::prefix(b"image/")).unwrap();
        assert!(images.is_empty(), "a parked frame keeps no image in a row");
        let held = view.scan(PARKED, &Scan::prefix(b"blob/")).unwrap();
        let [held] = held.as_slice() else {
            panic!("a parked frame names one held image: {held:?}");
        };
        let image: BlobId = abi::decode(&held.value).unwrap();
        assert!(
            host.blob(&image, TIME).await.unwrap().is_some(),
            "the image is a blob the node holds"
        );
        let row = ticket(&host, 0).await.expect("the call holds a ticket");
        assert_eq!(
            (row.caller.as_str(), row.target.as_str(), row.opened),
            ("awaiter", "oracle", 1)
        );

        apply(&mut host, 2, vec![answer(0, b"A")]).await;
        assert_eq!(answers(&host, "awaiter"), vec![Ok(b"A".to_vec())]);
        assert_eq!(ticket(&host, 0).await, None);
        assert!(ticket(&host, 1).await.is_some());
        assert_eq!(frames(&host), 1);

        let applied = apply(&mut host, 3, vec![answer(1, b"B")]).await;
        let finished = finished_in(&applied.submissions[0], "awaiter");
        assert_eq!(finished.answers, vec![Ok(b"A".to_vec()), Ok(b"B".to_vec())]);
        assert_eq!(finished.height, 3);
        let resumed = Work {
            program: "awaiter".to_owned(),
            purpose: Purpose::Kernel("resume"),
        };
        let owed = &host.spent().execute.inside.frames[&(Came::Owed, resumed)];
        assert_eq!(owed.frames, 1, "what an answer owes is a frame of its own");
        assert_eq!(frames(&host), 0);
        assert_eq!(ticket(&host, 1).await, None);
        assert_eq!(host.blob(&image, TIME).await.unwrap(), None);
        for prefix in [
            b"page/".as_slice(),
            b"image/".as_slice(),
            b"blob/".as_slice(),
        ] {
            let parked = host
                .view(Layer::Confirmed)
                .scan(PARKED, &Scan::prefix(prefix))
                .unwrap();
            assert!(parked.is_empty());
        }
    });
}

#[test]
fn a_frame_parked_below_the_layout_height_keeps_its_image_row_until_it_parks_again() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        host.set_layout_from(2);
        let kept = |host: &Host<Ctx>| {
            let view = host.view(Layer::Confirmed);
            let count = |prefix: &[u8]| view.scan(PARKED, &Scan::prefix(prefix)).unwrap().len();
            (count(b"image/"), count(b"blob/"))
        };
        let asks = vec![later(), later()];
        apply(
            &mut host,
            1,
            vec![submit("awaiter", plan("oracle", asks, false, false))],
        )
        .await;
        assert_eq!(
            kept(&host),
            (1, 0),
            "parked below the height: one image row"
        );
        apply(&mut host, 2, vec![answer(0, b"A")]).await;
        assert_eq!(
            kept(&host),
            (0, 1),
            "parked again from the height: one held blob"
        );
        let applied = apply(&mut host, 3, vec![answer(1, b"B")]).await;
        let finished = finished_in(&applied.submissions[0], "awaiter");
        assert_eq!(finished.answers, vec![Ok(b"A".to_vec()), Ok(b"B".to_vec())]);
        assert_eq!(kept(&host), (0, 0));
    });
}

#[test]
fn a_resumed_frame_reads_the_client_of_the_op_that_parked_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let parking = Submission {
            client: Some("ducktape-app/1".into()),
            ..submit(
                "awaiter",
                plan("oracle", vec![later(), later()], false, false),
            )
        };
        apply(&mut host, 1, vec![parking]).await;
        assert_eq!(frames(&host), 1);

        let resolve = Op::Answer {
            ticket: 0,
            answer: Ok(b"A".to_vec()),
        };
        let then_read = vec![Step::Op(HostOp::Client)];
        let message = |target: &str, payload: Vec<u8>| Message {
            target: target.into(),
            payload,
            reply: false,
            acting: None,
        };
        let resumer = Script::Send(vec![
            message("oracle", abi::encode(&resolve)),
            message("probe", abi::encode(&then_read)),
        ]);
        let by_another = Submission {
            signer: b"another".to_vec(),
            client: Some("ducktape-cli/2".into()),
            ..submit("ping", abi::encode(&resumer))
        };
        let applied = apply(&mut host, 2, vec![by_another]).await;
        assert_eq!(answers(&host, "awaiter"), vec![Ok(b"A".to_vec())]);
        let read = find(&applied.submissions[0], "probe");
        let read: Vec<Reply> = abi::decode(output(read[0])).unwrap();
        assert_eq!(
            read,
            vec![Reply::Host(HostReply::Client(Some(
                "ducktape-cli/2".into()
            )))],
            "the resumer's frame reads its own client again once the resume is done"
        );
        assert_eq!(frames(&host), 1);

        let by_an_egress_answer = answer(1, b"B");
        assert_eq!(by_an_egress_answer.client, None);
        let applied = apply(&mut host, 3, vec![by_an_egress_answer]).await;
        let finished = finished_in(&applied.submissions[0], "awaiter");
        assert_eq!(finished.answers, vec![Ok(b"A".to_vec()), Ok(b"B".to_vec())]);
        assert_eq!(finished.client.as_deref(), Some("ducktape-app/1"));
        assert_eq!(frames(&host), 0);
        let kept = host
            .view(Layer::Confirmed)
            .scan(PARKED, &Scan::prefix(b"client/"))
            .unwrap();
        assert!(kept.is_empty());
    });
}

#[test]
fn calls_awaited_together_park_once_and_resume_in_any_order() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let now = abi::encode(&Ask::Now(b"now".to_vec()));
        let refuse = abi::encode(&Ask::Refuse("no".into()));
        let asks = vec![later(), now, refuse, later()];
        apply(
            &mut host,
            1,
            vec![submit("awaiter", plan("oracle", asks, true, false))],
        )
        .await;
        assert_eq!(frames(&host), 1);
        assert!(ticket(&host, 0).await.is_some() && ticket(&host, 3).await.is_some());
        assert_eq!(ticket(&host, 1).await, None);
        apply(&mut host, 2, vec![answer(3, b"second")]).await;
        assert_eq!(frames(&host), 1);
        let applied = apply(&mut host, 3, vec![answer(0, b"first")]).await;
        let finished = finished_in(&applied.submissions[0], "awaiter");
        let answers = vec![
            Ok(b"first".to_vec()),
            Ok(b"now".to_vec()),
            Err(Refusal::new(reason::INVALID_INPUT, "no")),
            Ok(b"second".to_vec()),
        ];
        assert_eq!(finished.answers, answers);
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn only_the_called_program_resolves_its_ticket_and_only_the_kernel_parks() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        apply(
            &mut host,
            1,
            vec![submit(
                "awaiter",
                plan("oracle", vec![later()], false, false),
            )],
        )
        .await;
        let forged = awaits::Ask::Resolve {
            ticket: 0,
            answer: Ok(b"forged".to_vec()),
        };
        let park = awaits::Ask::Park {
            frame: 7,
            program: "awaiter".into(),
            calls: Vec::new(),
        };
        let applied = apply(
            &mut host,
            2,
            vec![
                submit("awaits", abi::encode(&forged)),
                submit("awaits", abi::encode(&park)),
            ],
        )
        .await;
        assert_eq!(
            refusal(&applied.submissions[0]).reason,
            reason::UNAUTHORIZED
        );
        assert_eq!(
            refusal(&applied.submissions[1]).reason,
            reason::UNAUTHORIZED
        );
        assert!(ticket(&host, 0).await.is_some());
        assert_eq!(frames(&host), 1);
    });
}

#[test]
fn a_parked_frame_replies_to_the_message_that_started_it_once_it_finishes() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let message = Message {
            target: "awaiter".into(),
            payload: plan("oracle", vec![later()], false, false),
            reply: true,
            acting: None,
        };
        let send = abi::encode(&Script::Send(vec![message]));
        let applied = apply(&mut host, 1, vec![submit("ping", send)]).await;
        let sent: Vec<ItemRef> = abi::decode(output(&applied.submissions[0])).unwrap();
        let item = sent[0].clone();
        assert_eq!(applied.submissions[0].nested.len(), 1);
        assert_eq!(stored(&host, "ping", &fixture_relay::done(&item)), None);

        let applied = apply(&mut host, 2, vec![answer(0, b"A")]).await;
        let finished = finished_in(&applied.submissions[0], "awaiter");
        let done = stored(&host, "ping", &fixture_relay::done(&item)).expect("ping got its reply");
        let outcome = Outcome::Applied {
            output: abi::encode(&finished),
        };
        assert_eq!(done, abi::encode(&outcome));
    });
}

#[test]
fn a_called_frame_that_parks_answers_its_caller_once_it_finishes() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let inner = plan("oracle", vec![later()], false, false);
        apply(
            &mut host,
            1,
            vec![submit("outer", plan("awaiter", vec![inner], false, false))],
        )
        .await;
        assert_eq!(frames(&host), 2);
        let applied = apply(&mut host, 2, vec![answer(1, b"A")]).await;
        let inner = finished_in(&applied.submissions[0], "awaiter");
        let outer = finished_in(&applied.submissions[0], "outer");
        assert_eq!(inner.answers, vec![Ok(b"A".to_vec())]);
        assert_eq!(outer.answers, vec![Ok(abi::encode(&inner))]);
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn a_rejected_resume_keeps_what_earlier_submissions_wrote_and_ends_the_frame() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        apply(
            &mut host,
            1,
            vec![submit(
                "awaiter",
                plan("oracle", vec![later(), later()], false, true),
            )],
        )
        .await;
        apply(&mut host, 2, vec![answer(0, b"A")]).await;
        let applied = apply(&mut host, 3, vec![answer(1, b"B")]).await;
        output(&applied.submissions[0]);
        let resumed = find(&applied.submissions[0], "awaiter");
        assert_eq!(refusal(resumed[0]).reason, reason::INVALID_INPUT);
        assert_eq!(answers(&host, "awaiter"), vec![Ok(b"A".to_vec())]);
        assert_eq!(stored(&host, "oracle", &owed_key(1)), None);
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn a_block_names_the_ops_that_wait_past_their_run_and_says_how_each_ends() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let waits = |fail| submit("awaiter", plan("oracle", vec![later()], false, fail));
        let through_another = submit("awaiter", waits_in_a_chain(2));
        let submissions = vec![
            submit("echo", note(b"over at once")),
            waits(false),
            waits(true),
            through_another,
        ];
        let applied = apply(&mut host, 1, submissions).await;
        let (positions, waiting): (Vec<usize>, Vec<awaits::FrameId>) =
            applied.waits.into_iter().unzip();
        assert_eq!(positions, vec![1, 2, 3]);
        assert!(applied.ended.is_empty(), "{:?}", applied.ended);

        let applied = apply(&mut host, 2, vec![answer(0, b"A"), answer(1, b"B")]).await;
        assert!(applied.waits.is_empty(), "{:?}", applied.waits);
        assert_eq!(applied.ended.len(), 2);
        let Outcome::Applied { output } = &applied.ended[&waiting[0]] else {
            panic!("the first op applied: {:?}", applied.ended);
        };
        let finished: Finished = abi::decode(output).unwrap();
        assert_eq!(finished.answers, vec![Ok(b"A".to_vec())]);
        let failed = Refusal::new(reason::INVALID_INPUT, "asked to fail");
        assert_eq!(applied.ended[&waiting[1]], Outcome::Rejected(failed));

        let applied = apply(&mut host, 3, vec![answer(3, b"C")]).await;
        let ended: Vec<awaits::FrameId> = applied.ended.into_keys().collect();
        assert_eq!(
            ended,
            vec![waiting[2]],
            "a frame a program waits on is its own"
        );
    });
}

#[test]
fn an_op_that_waits_and_ends_in_one_block_is_named_in_both() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let waits = submit("awaiter", plan("oracle", vec![later()], false, false));
        let applied = apply(&mut host, 1, vec![waits, answer(0, b"A")]).await;
        let [(0, frame)] = applied.waits[..] else {
            panic!("the first op waits: {:?}", applied.waits);
        };
        assert!(applied.ended.contains_key(&frame), "{:?}", applied.ended);
    });
}

#[test]
fn a_program_that_changes_code_cancels_its_parked_frames() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let message = Message {
            target: "awaiter".into(),
            payload: plan("oracle", vec![later()], false, false),
            reply: true,
            acting: None,
        };
        let send = abi::encode(&Script::Send(vec![message]));
        let applied = apply(&mut host, 1, vec![submit("ping", send)]).await;
        let sent: Vec<ItemRef> = abi::decode(output(&applied.submissions[0])).unwrap();
        let relay: BlobId = host.programs().unwrap()["echo"];
        let swap = abi::encode(&Change::Set(programs::Entry {
            program: "awaiter".into(),
            code: relay,
            params: Vec::new(),
        }));
        apply(&mut host, 2, vec![submit("programs", swap)]).await;
        apply(&mut host, 3, Vec::new()).await;
        assert_eq!(frames(&host), 0);
        assert_eq!(ticket(&host, 0).await, None);
        let done =
            stored(&host, "ping", &fixture_relay::done(&sent[0])).expect("ping got its refusal");
        let cancelled = Outcome::Rejected(awaits::cancelled("awaiter"));
        assert_eq!(done, abi::encode(&cancelled));
        let late = apply(&mut host, 4, vec![answer(0, b"late")]).await;
        output(&late.submissions[0]);
    });
}

fn tight() -> Genesis {
    Genesis {
        limits: Some(Limits {
            block_fuel: ONE_PIECE_A_STEP,
            ..Limits::default()
        }),
        ..genesis()
    }
}

async fn park(host: &mut Host<Ctx>, height: u64) {
    let parks = Submission {
        salt: Some(height),
        ..submit("awaiter", plan("oracle", vec![later()], false, false))
    };
    apply(host, height, vec![parks]).await;
}

#[test]
fn a_resumed_frame_that_spends_all_it_has_still_answers_its_caller() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let spins = Plan {
            target: "oracle".into(),
            acting: None,
            carried: false,
            asks: vec![later()],
            together: false,
            kept: 0,
            fail: false,
            spin: true,
        };
        let outer = plan("awaiter", vec![abi::encode(&spins)], false, false);
        apply(&mut host, 1, vec![submit("outer", outer)]).await;
        assert_eq!(frames(&host), 2);
        let applied = apply(&mut host, 2, vec![answer(1, b"A")]).await;
        output(&applied.submissions[0]);
        let spent = refusal(find(&applied.submissions[0], "awaiter")[0]).clone();
        assert_eq!(spent.reason, reason::TRAP);
        let outer = finished_in(&applied.submissions[0], "outer");
        assert_eq!(outer.answers, vec![Err(spent)]);
        assert_eq!(frames(&host), 0);
        for closed in 0..2 {
            assert_eq!(ticket(&host, closed).await, None);
        }
    });
}

#[test]
fn a_changed_programs_frames_are_cancelled_a_block_at_a_time_where_a_block_has_no_room() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let founding = Host::found(
            context.child("found"),
            "net",
            dir.path(),
            block_id(0),
            tight(),
        );
        let (mut host, _) = founding.await.unwrap();
        for height in 1..=3 {
            park(&mut host, height).await;
        }
        assert_eq!(frames(&host), 3);
        let relay: BlobId = host.programs().unwrap()["echo"];
        apply(&mut host, 4, vec![setting("awaiter", relay)]).await;
        let mut left = Vec::new();
        for height in 5..=9 {
            apply(&mut host, height, Vec::new()).await;
            left.push(frames(&host));
        }
        assert_eq!(left, [3, 2, 1, 0, 0]);
        assert_eq!(cancelling(&host), 0);
        for cancelled in 0..3 {
            assert_eq!(ticket(&host, cancelled).await, None);
        }
    });
}

fn cancelling(host: &Host<Ctx>) -> usize {
    let rows = host
        .view(Layer::Confirmed)
        .scan(host::NETWORK, &Scan::prefix(b"cancelling/"));
    rows.unwrap().len()
}

#[test]
fn a_rename_that_lands_while_frames_are_still_being_cancelled_leaves_no_caller_waiting() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found_from(context.child("found"), "net", dir.path(), tight()).await;
        let waits = || ("awaiter", plan("oracle", vec![later()], false, false), true);
        let send = sending((0..4).map(|_| waits()).collect());
        let applied = apply(&mut host, 1, vec![submit("ping", send)]).await;
        let sent: Vec<ItemRef> = abi::decode(output(&applied.submissions[0])).unwrap();
        assert_eq!(frames(&host), sent.len());
        let relay: BlobId = host.programs().unwrap()["echo"];
        apply(&mut host, 2, vec![setting("awaiter", relay)]).await;
        apply(&mut host, 3, vec![renaming("awaiter", RENAMED)]).await;
        apply(&mut host, 4, Vec::new()).await;
        assert!(host.programs().unwrap().contains_key(RENAMED));
        assert_eq!(cancelling(&host), 1);
        assert!(frames(&host) > 0);

        for height in 5..=16 {
            apply(&mut host, height, Vec::new()).await;
        }
        assert_eq!((frames(&host), cancelling(&host)), (0, 0));
        for (cancelled, item) in (0..).zip(&sent) {
            assert_eq!(ticket(&host, cancelled).await, None);
            let done = stored(&host, "ping", &fixture_relay::done(item)).expect("ping is told");
            let outcome: Outcome = abi::decode(&done).unwrap();
            assert!(matches!(outcome, Outcome::Rejected(_)), "{outcome:?}");
        }
    });
}

#[test]
fn a_frame_still_to_be_cancelled_takes_no_answer_though_its_code_came_back() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found_from(context.child("found"), "net", dir.path(), tight()).await;
        let waits = || ("awaiter", plan("oracle", vec![later()], false, false), true);
        let send = sending((0..6).map(|_| waits()).collect());
        let applied = apply(&mut host, 1, vec![submit("ping", send)]).await;
        let sent: Vec<ItemRef> = abi::decode(output(&applied.submissions[0])).unwrap();
        let awaiter: BlobId = host.programs().unwrap()["awaiter"];
        let relay: BlobId = host.programs().unwrap()["echo"];
        apply(&mut host, 2, vec![setting("awaiter", relay)]).await;
        apply(&mut host, 3, vec![setting("awaiter", awaiter)]).await;
        apply(&mut host, 4, Vec::new()).await;
        assert_eq!(host.programs().unwrap()["awaiter"], awaiter);
        let last = sent.len() as Ticket - 1;
        assert!(ticket(&host, last).await.is_some());

        apply(&mut host, 5, vec![answer(last, b"late")]).await;
        for height in 6..=20 {
            apply(&mut host, height, Vec::new()).await;
        }
        assert_eq!((frames(&host), cancelling(&host)), (0, 0));
        assert_eq!(stored(&host, "awaiter", ANSWERS), None);
        let cancelled = abi::encode(&Outcome::Rejected(awaits::cancelled("awaiter")));
        for item in &sent {
            let done = stored(&host, "ping", &fixture_relay::done(item));
            assert_eq!(done.as_ref(), Some(&cancelled));
        }
    });
}

#[test]
fn a_reply_left_to_a_later_block_reaches_its_emitter_though_who_replied_was_renamed() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found_from(context.child("found"), "net", dir.path(), tight()).await;
        let waits = || ("awaiter", plan("oracle", vec![later()], false, false), true);
        let send = sending(vec![waits(), waits()]);
        let applied = apply(&mut host, 1, vec![submit("ping", send)]).await;
        let sent: Vec<ItemRef> = abi::decode(output(&applied.submissions[0])).unwrap();
        let both = sending(vec![
            ("oracle", answering(0, b"A"), false),
            ("oracle", answering(1, b"B"), false),
        ]);
        apply(&mut host, 2, vec![submit("ping", both)]).await;
        apply(&mut host, 3, vec![renaming("awaiter", RENAMED)]).await;
        assert_eq!(frames(&host), 0);
        for item in &sent {
            assert_eq!(stored(&host, "ping", &fixture_relay::done(item)), None);
        }
        for height in 4..=5 {
            apply(&mut host, height, Vec::new()).await;
        }
        assert!(host.programs().unwrap().contains_key(RENAMED));
        for (item, given) in sent.iter().zip([b"A", b"B"]) {
            let done = stored(&host, "ping", &fixture_relay::done(item)).expect("ping is told");
            let Outcome::Applied { output } = abi::decode(&done).unwrap() else {
                panic!("the awaiter finished");
            };
            let finished: Finished = abi::decode(&output).unwrap();
            assert_eq!(finished.answers, vec![Ok(given.to_vec())]);
        }
    });
}

fn renaming(from: &str, to: &str) -> Submission {
    let rename = Change::Rename {
        from: from.into(),
        to: to.into(),
    };
    submit("programs", abi::encode(&rename))
}

fn setting(program: &str, code: BlobId) -> Submission {
    let set = Change::Set(programs::Entry {
        program: program.into(),
        code,
        params: Vec::new(),
    });
    submit("programs", abi::encode(&set))
}

#[test]
fn a_renamed_programs_frames_go_on_waiting_and_answer_whoever_waits_on_them() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let waits = || plan("oracle", vec![later()], false, false);
        let asked = vec![
            submit("outer", plan("awaiter", vec![waits()], false, false)),
            submit("ping", sending(vec![("awaiter", waits(), true)])),
        ];
        let applied = apply(&mut host, 1, asked).await;
        let sent: Vec<ItemRef> = abi::decode(output(&applied.submissions[1])).unwrap();
        assert_eq!(frames(&host), 3);

        let renames = vec![renaming("awaiter", RENAMED), renaming("ping", "owner/ping")];
        apply(&mut host, 2, renames).await;
        apply(&mut host, 3, Vec::new()).await;
        for renamed in [RENAMED, "owner/ping"] {
            assert!(host.programs().unwrap().contains_key(renamed));
        }
        assert_eq!(frames(&host), 3);

        let given = vec![answer(1, b"A"), answer(2, b"B")];
        let applied = apply(&mut host, 4, given).await;
        let inner = finished_in(&applied.submissions[0], RENAMED);
        let outer = finished_in(&applied.submissions[0], "outer");
        assert_eq!(inner.answers, vec![Ok(b"A".to_vec())]);
        assert_eq!(outer.answers, vec![Ok(abi::encode(&inner))]);
        let replied = finished_in(&applied.submissions[1], RENAMED);
        assert_eq!(replied.answers, vec![Ok(b"B".to_vec())]);
        let done = stored(&host, "ping", &fixture_relay::done(&sent[0])).expect("ping's reply");
        let output = abi::encode(&replied);
        assert_eq!(done, abi::encode(&Outcome::Applied { output }));
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn a_program_that_takes_a_renamed_programs_old_id_takes_none_of_its_frames() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let waits = plan("oracle", vec![later()], false, false);
        apply(&mut host, 1, vec![submit("awaiter", waits)]).await;
        apply(&mut host, 2, vec![renaming("awaiter", RENAMED)]).await;
        let relay: BlobId = host.programs().unwrap()["echo"];
        apply(&mut host, 3, vec![setting("awaiter", relay)]).await;
        apply(&mut host, 4, Vec::new()).await;
        assert_eq!(host.programs().unwrap()["awaiter"], relay);
        let remove = abi::encode(&Change::Remove("awaiter".into()));
        apply(&mut host, 5, vec![submit("programs", remove)]).await;
        apply(&mut host, 6, Vec::new()).await;
        assert!(!host.programs().unwrap().contains_key("awaiter"));
        assert_eq!(frames(&host), 1);

        let applied = apply(&mut host, 7, vec![answer(0, b"A")]).await;
        let finished = finished_in(&applied.submissions[0], RENAMED);
        assert_eq!(finished.answers, vec![Ok(b"A".to_vec())]);
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn a_renamed_program_loses_its_frames_when_its_code_changes_or_it_is_removed() {
    enum End {
        CodeWithTheRename,
        CodeLater,
        Removed,
    }

    for end in [End::CodeWithTheRename, End::CodeLater, End::Removed] {
        deterministic::Runner::default().start(|context| async move {
            let dir = fixture_wasm::home();
            let mut host = found(context.child("found"), dir.path()).await;
            let waits = plan("oracle", vec![later()], false, false);
            let send = submit("ping", sending(vec![("awaiter", waits, true)]));
            let applied = apply(&mut host, 1, vec![send]).await;
            let sent: Vec<ItemRef> = abi::decode(output(&applied.submissions[0])).unwrap();
            let relay: BlobId = host.programs().unwrap()["echo"];
            let (with_it, later) = match end {
                End::CodeWithTheRename => (Some(setting(RENAMED, relay)), None),
                End::CodeLater => (None, Some(setting(RENAMED, relay))),
                End::Removed => {
                    let remove = Change::Remove(RENAMED.into());
                    (None, Some(submit("programs", abi::encode(&remove))))
                }
            };
            let renames = std::iter::once(renaming("awaiter", RENAMED)).chain(with_it);
            apply(&mut host, 2, renames.collect()).await;
            apply(&mut host, 3, Vec::new()).await;
            apply(&mut host, 4, later.into_iter().collect()).await;
            apply(&mut host, 5, Vec::new()).await;
            assert_eq!(frames(&host), 0);
            assert_eq!(ticket(&host, 0).await, None);
            let done = stored(&host, "ping", &fixture_relay::done(&sent[0]))
                .expect("ping got its refusal");
            let cancelled = Outcome::Rejected(awaits::cancelled(RENAMED));
            assert_eq!(done, abi::encode(&cancelled));
        });
    }
}

struct Carrier {
    blobs: blob::Blobs,
    framed: BTreeMap<BlobId, Vec<u8>>,
    asked: Mutex<Vec<BlobId>>,
}

impl host::Brings for Carrier {
    fn brings(&self, id: BlobId) -> host::Bringing<'_> {
        self.asked.lock().unwrap().push(id);
        self.blobs.write(&id, &self.framed[&id]).unwrap();
        Box::pin(std::future::ready(true))
    }
}

#[test]
fn a_joiner_that_syncs_while_a_frame_waits_resumes_it_as_the_network_does() {
    deterministic::Runner::default().start(|context| async move {
        let blocks = |height: u64| match height {
            1 => vec![submit(
                "awaiter",
                plan("oracle", vec![later()], false, false),
            )],
            _ => vec![answer(0, b"A")],
        };
        let twin_dir = fixture_wasm::home();
        let mut twin = found_as(context.child("twin"), "twin", twin_dir.path()).await;
        let upstream_dir = fixture_wasm::home();
        let mut upstream = found_as(context.child("upstream"), "up", upstream_dir.path()).await;
        apply(&mut twin, 1, blocks(1)).await;
        apply(&mut upstream, 1, blocks(1)).await;
        assert_eq!(frames(&upstream), 1);

        let mut framed = BTreeMap::new();
        for entry in upstream
            .view(Layer::Confirmed)
            .scan(BLOBS, &Scan::prefix(b""))
            .unwrap()
        {
            let index = entry.key.starts_with(b"line/") || entry.key.starts_with(b"on/");
            if index {
                continue;
            }
            let id: BlobId = abi::decode(&entry.key).unwrap();
            framed.insert(id, upstream.blob(&id, TIME).await.unwrap().unwrap());
        }
        let targets: BTreeMap<String, SyncTarget> = upstream
            .store()
            .programs()
            .map(|name| {
                let commitment = upstream.store().commitment(name).unwrap();
                (name.clone(), commitment.target().unwrap())
            })
            .collect();
        let (_, commitments) = upstream.into_store().into_parts();
        let mut synced = BTreeMap::new();
        for (name, commitment) in commitments {
            let source = commitment.serving();
            let sync = context
                .child("sync")
                .with_attribute("program", name.as_str());
            let target = targets[&name].clone();
            let commitment =
                Commitment::sync_from(sync, &commitment_name("join", &name), target, source)
                    .await
                    .unwrap();
            synced.insert(name, commitment);
        }
        let joiner_dir = fixture_wasm::home();
        let mut joiner = Host::adopt_from(
            context.child("joiner"),
            "join",
            joiner_dir.path(),
            1,
            synced,
            &mut state::Adoption::default(),
        )
        .await
        .unwrap();
        let codes: BTreeSet<BlobId> = joiner.programs().unwrap().into_values().collect();
        let (codes, lacked): (BTreeMap<_, _>, BTreeMap<_, _>) =
            framed.into_iter().partition(|(id, _)| codes.contains(id));
        let coming = joiner.coming_code().unwrap();
        for (id, bytes) in &codes {
            coming.write(id, bytes).unwrap();
        }
        joiner.sync_code().unwrap();
        assert_eq!(frames(&joiner), 1);
        let image: Vec<BlobId> = lacked.keys().copied().collect();
        assert_eq!(image.len(), 1, "what the frame waits as");

        let carrier = Arc::new(Carrier {
            blobs: joiner.blobs().clone(),
            framed: lacked,
            asked: Mutex::default(),
        });
        let applied = joiner
            .apply_bringing(block(2, blocks(2)), carrier.clone())
            .await
            .unwrap();
        assert_eq!(*carrier.asked.lock().unwrap(), image);
        apply(&mut twin, 2, blocks(2)).await;
        let finished = finished_in(&applied.submissions[0], "awaiter");
        assert_eq!(finished.answers, vec![Ok(b"A".to_vec())]);
        assert_eq!(frames(&joiner), 0);
        assert_eq!(joiner.root().unwrap(), twin.root().unwrap());
    });
}

#[test]
fn a_call_by_a_renamed_programs_old_id_follows_it_from_the_calls_activation() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        host.set_calls_follow_from(5);
        let rename = Change::Rename {
            from: "oracle".into(),
            to: "owner/oracle".into(),
        };
        apply(&mut host, 1, vec![submit("programs", abi::encode(&rename))]).await;
        apply(&mut host, 2, Vec::new()).await;
        assert!(host.programs().unwrap().contains_key("owner/oracle"));

        let applied = apply(
            &mut host,
            3,
            vec![submit(
                "awaiter",
                plan("oracle", vec![later()], false, false),
            )],
        )
        .await;
        let finished = finished_in(&applied.submissions[0], "awaiter");
        assert!(
            matches!(
                finished.answers.as_slice(),
                [Err(refused)] if refused.reason == reason::UNKNOWN_PROGRAM
            ),
            "below the activation a call by the old id is refused: {:?}",
            finished.answers
        );
        assert_eq!(frames(&host), 0);

        apply(&mut host, 4, Vec::new()).await;
        let applied = apply(
            &mut host,
            5,
            vec![Submission {
                salt: Some(5),
                ..submit("awaiter", plan("oracle", vec![later()], false, false))
            }],
        )
        .await;
        output(&applied.submissions[0]);
        let row = ticket(&host, 1).await.expect("the call holds a ticket");
        assert_eq!(
            (row.caller.as_str(), row.target.as_str()),
            ("awaiter", "owner/oracle")
        );

        let answer = Op::Answer {
            ticket: 1,
            answer: Ok(b"A".to_vec()),
        };
        let applied = apply(
            &mut host,
            6,
            vec![submit("owner/oracle", abi::encode(&answer))],
        )
        .await;
        let finished = finished_in(&applied.submissions[0], "awaiter");
        assert_eq!(finished.answers, vec![Ok(b"A".to_vec())]);
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn a_chain_of_waits_longer_than_the_nesting_limit_ends_whole_on_one_answer() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let waiting = u64::from(MAX_DEPTH) - 1;
        let applied = apply(
            &mut host,
            1,
            vec![submit("awaiter", waits_in_a_chain(waiting))],
        )
        .await;
        output(&applied.submissions[0]);
        assert_eq!(frames(&host) as u64, waiting);
        let applied = apply(&mut host, 2, vec![answer(waiting - 1, b"A")]).await;
        output(&applied.submissions[0]);
        assert_eq!(frames(&host), 0);
        for asked in 0..waiting {
            assert_eq!(ticket(&host, asked).await, None);
        }
        let last = answers(&host, "awaiter");
        assert_eq!(first_given(&last[0]), Ok(b"A".to_vec()));
    });
}

#[test]
fn an_answerer_that_spends_its_fuel_leaves_no_caller_and_no_emitter_waiting() {
    const FUEL: u64 = 200_000_000;
    const MORE_THAN_THE_FUEL_NOTES: usize = 1 << 23;

    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let metered = Genesis {
            limits: Some(Limits {
                fuel: FUEL,
                ..Limits::default()
            }),
            ..genesis()
        };
        let mut host = found_from(context.child("found"), "net", dir.path(), metered).await;
        let salted = |height, target, payload| Submission {
            salt: Some(height),
            ..submit(target, payload)
        };
        let mut answered_after = 0;
        let mut refused_after = MORE_THAN_THE_FUEL_NOTES;
        let mut height = 0;
        let mut asked = 0;
        let mut noted = MORE_THAN_THE_FUEL_NOTES;
        while refused_after - answered_after > 1 {
            height += 1;
            let waits = sending(vec![(
                "outer",
                plan("awaiter", vec![waits_in_a_chain(1)], false, false),
                true,
            )]);
            let parked = apply(&mut host, height, vec![salted(height, "ping", waits)]).await;
            let sent: Vec<ItemRef> = abi::decode(output(&parked.submissions[0])).unwrap();
            assert_eq!(frames(&host), 2);
            let ticket = asked + 1;
            asked += 2;

            height += 1;
            let spends = sending(vec![
                ("echo", note(&vec![0; noted]), false),
                ("oracle", answering(ticket, b"A"), false),
            ]);
            let applied = apply(&mut host, height, vec![salted(height, "ping", spends)]).await;
            let refused = matches!(applied.submissions[0].outcome, Outcome::Rejected(_));
            if refused {
                refused_after = noted;
                height += 1;
                let alone = salted(height, "oracle", answering(ticket, b"A"));
                let applied = apply(&mut host, height, vec![alone]).await;
                output(&applied.submissions[0]);
            } else {
                answered_after = noted;
            }
            assert_eq!(
                frames(&host),
                0,
                "an answer sent after noting {noted} bytes left a frame parked"
            );
            assert!(
                stored(&host, "ping", &fixture_relay::done(&sent[0])).is_some(),
                "an answer sent after noting {noted} bytes left ping without its reply"
            );
            noted = answered_after + (refused_after - answered_after) / 2;
        }
        assert!(answered_after > 0);
        assert!(refused_after < MORE_THAN_THE_FUEL_NOTES);
    });
}

#[test]
fn two_answers_in_one_submission_both_reach_the_frame_that_waits_on_them() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let asks = vec![later(), later()];
        apply(
            &mut host,
            1,
            vec![submit("awaiter", plan("oracle", asks, true, false))],
        )
        .await;
        let both = sending(vec![
            ("oracle", answering(0, b"A"), false),
            ("oracle", answering(1, b"B"), false),
        ]);
        let applied = apply(&mut host, 2, vec![submit("ping", both)]).await;
        output(&applied.submissions[0]);
        assert_eq!(
            answers(&host, "awaiter"),
            vec![Ok(b"A".to_vec()), Ok(b"B".to_vec())]
        );
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn an_answer_whose_submission_is_refused_is_never_given() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        apply(&mut host, 1, vec![submit("awaiter", waits_in_a_chain(1))]).await;
        let fails = Script::Fail {
            sentence: "no".into(),
            loud: false,
        };
        let undone = sending(vec![
            ("oracle", answering(0, b"undone"), false),
            ("echo", abi::encode(&fails), false),
        ]);
        let applied = apply(&mut host, 2, vec![submit("ping", undone)]).await;
        assert_eq!(
            refusal(&applied.submissions[0]).reason,
            reason::INVALID_INPUT
        );
        assert_eq!(frames(&host), 1);
        assert!(ticket(&host, 0).await.is_some());
        apply(&mut host, 3, vec![answer(0, b"A")]).await;
        assert_eq!(answers(&host, "awaiter"), vec![Ok(b"A".to_vec())]);
        assert_eq!(frames(&host), 0);
    });
}

#[test]
fn a_frame_answered_again_while_answers_are_settled_moves_again_at_the_blocks_end() {
    const FIRST_OF_OUTER: Ticket = 0;
    const HELD_BY_THE_ANSWERER: Ticket = 2;
    const SECOND_OF_OUTER: Ticket = 3;

    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found(context.child("found"), dir.path()).await;
        let outer = plan("oracle", vec![later(), later()], false, false);
        let answers_outer = sending(vec![("oracle", answering(SECOND_OF_OUTER, b"B"), false)]);
        let answerer = plan(
            "awaiter",
            vec![
                waits_in_a_chain(1),
                plan("ping", vec![answers_outer], false, false),
            ],
            false,
            false,
        );
        apply(
            &mut host,
            1,
            vec![submit("outer", outer), submit("awaiter", answerer)],
        )
        .await;
        assert_eq!(frames(&host), 3);
        let both = sending(vec![
            ("oracle", answering(FIRST_OF_OUTER, b"A"), false),
            ("oracle", answering(HELD_BY_THE_ANSWERER, b"go"), false),
        ]);
        let applied = apply(&mut host, 2, vec![submit("ping", both)]).await;
        output(&applied.submissions[0]);
        assert_eq!(find(&applied.submissions[0], "outer").len(), 1);
        assert_eq!(
            answers(&host, "outer"),
            vec![Ok(b"A".to_vec()), Ok(b"B".to_vec())]
        );
        assert_eq!(frames(&host), 0);
        let owed = host
            .view(Layer::Confirmed)
            .scan(PARKED, &Scan::prefix(b"owed/"))
            .unwrap();
        assert!(owed.is_empty());
    });
}

fn owes_nothing(host: &Host<Ctx>) {
    for kept in ["owed/", "owing/", "answer/", "line/", "oldest/", "turn/"] {
        let left = host
            .view(Layer::Confirmed)
            .scan(PARKED, &Scan::prefix(kept.as_bytes()));
        assert!(left.unwrap().is_empty(), "{kept}");
    }
}

fn given_block_by_block(limits: Option<Limits>) -> Vec<(usize, Vec<Answer>)> {
    const GIVEN: [(Ticket, &[u8]); 3] = [(1, b"first"), (0, b"second"), (2, b"third")];

    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let genesis = Genesis {
            limits,
            ..genesis()
        };
        let mut host = found_from(context.child("found"), "net", dir.path(), genesis).await;
        for height in 1..=3 {
            let parks = Submission {
                salt: Some(height),
                ..submit("awaiter", waits_in_a_chain(1))
            };
            apply(&mut host, height, vec![parks]).await;
        }
        assert_eq!(frames(&host), GIVEN.len());
        let all = GIVEN.map(|(ticket, bytes)| ("oracle", answering(ticket, bytes), false));
        let mut seen = Vec::new();
        for height in 4..=7 {
            let submissions = match height {
                4 => vec![submit("ping", sending(all.to_vec()))],
                _ => Vec::new(),
            };
            for receipt in apply(&mut host, height, submissions).await.submissions {
                output(&receipt);
            }
            seen.push((frames(&host), answers(&host, "awaiter")));
        }
        owes_nothing(&host);
        seen
    })
}

#[test]
fn answers_a_block_has_no_room_to_give_are_given_in_order_in_the_next_ones() {
    let given = |bytes: &[u8]| -> Vec<Answer> { vec![Ok(bytes.to_vec())] };
    assert_eq!(
        given_block_by_block(tight().limits),
        [
            (2, given(b"first")),
            (1, given(b"second")),
            (0, given(b"third")),
            (0, given(b"third")),
        ]
    );
}

#[test]
fn answers_are_all_given_in_the_block_that_has_room_or_no_limit() {
    for limits in [Some(Limits::default()), None] {
        let given = given_block_by_block(limits);
        assert_eq!(given[0], (0, vec![Ok(b"third".to_vec())]), "{limits:?}");
    }
}

#[test]
fn a_crowd_of_answers_one_account_waits_for_holds_up_nobody_elses() {
    const CROWD: u64 = 5;
    const ANSWERED: u64 = CROWD + 2;

    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found_from(context.child("found"), "net", dir.path(), tight()).await;
        for height in 1..=CROWD {
            park(&mut host, height).await;
        }
        let anothers = Submission {
            signer: OTHER.to_vec(),
            ..submit("outer", waits_in_a_chain(1))
        };
        apply(&mut host, CROWD + 1, vec![anothers]).await;
        let all = (0..=CROWD).map(|ticket| ("oracle", answering(ticket, b"A"), false));
        let all = submit("ping", sending(all.collect()));
        apply(&mut host, ANSWERED, vec![all]).await;
        assert_eq!(stored(&host, "outer", ANSWERS), None);
        apply(&mut host, ANSWERED + 1, Vec::new()).await;
        assert_eq!(answers(&host, "outer"), vec![Ok(b"A".to_vec())]);
        for left in (0..CROWD - 1).rev() {
            assert_eq!(frames(&host) as u64, left + 1);
            let height = host.height().unwrap() + 1;
            apply(&mut host, height, Vec::new()).await;
        }
        assert_eq!(frames(&host), 0);
        owes_nothing(&host);
    });
}

#[test]
fn a_reply_waits_for_its_turn_as_the_account_that_asked_for_it() {
    const TURNS_OF_BOTH: u64 = 4;

    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut host = found_from(context.child("found"), "net", dir.path(), tight()).await;
        let asks = |count| {
            let one = ("awaiter", waits_in_a_chain(1), true);
            sending(vec![one; count])
        };
        apply(&mut host, 1, vec![submit("echo", asks(3))]).await;
        let applied = apply(&mut host, 2, vec![submit("ping", asks(1))]).await;
        let pings: Vec<ItemRef> = abi::decode(output(&applied.submissions[0])).unwrap();
        let all = (0..4).map(|ticket| ("oracle", answering(ticket, b"A"), false));
        let all = submit("echo", sending(all.collect()));
        apply(&mut host, 3, vec![all]).await;
        let told = |host: &Host<Ctx>| stored(host, "ping", &fixture_relay::done(&pings[0]));
        for height in 4..3 + TURNS_OF_BOTH {
            assert_eq!(told(&host), None, "before block {height}");
            apply(&mut host, height, Vec::new()).await;
        }
        assert!(told(&host).is_some());
    });
}

#[test]
fn an_answer_a_founding_comes_to_owe_is_given_in_the_first_block() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let emits = |target: &str, payload| {
            Step::Op(HostOp::Emit(Message {
                target: target.into(),
                payload,
                reply: false,
                acting: None,
            }))
        };
        let asks = vec![
            emits("awaiter", waits_in_a_chain(1)),
            emits("oracle", answering(0, b"A")),
        ];
        let mut genesis = genesis();
        for founding in &mut genesis.programs {
            if founding.program == "probe" {
                founding.params = abi::encode(&asks);
            }
        }
        let mut host = found_from(context.child("found"), "net", dir.path(), genesis).await;
        assert_eq!(frames(&host), 1);
        apply(&mut host, 1, Vec::new()).await;
        assert_eq!(answers(&host, "awaiter"), vec![Ok(b"A".to_vec())]);
        assert_eq!(frames(&host), 0);
        owes_nothing(&host);
    });
}
