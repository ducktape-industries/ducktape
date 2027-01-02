// What a placed program's host asks of what the program was given before it takes an awaited call: a run of
// steps needs Process, a command in its own folder Confined, one in none Shell, a plain file ask Workdir,
// and a target it serves no line for is refused.
use abi::asks::ASKS;
use abi::role::halo::WorkdirAsk;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::routing::{get, post};
use node_client::wire::{SessionAsk, SessionAsked, SessionRoute, SessionTold, Told, route};

use super::super::tenancy::Runs;
use super::admitted::unlisted;
use super::*;

const ANY_COMMANDS: [Capability; 4] = [
    Capability::Process,
    Capability::Confined,
    Capability::Shell,
    Capability::Command,
];
const IN_A_FOLDER: [[Capability; 2]; 1] = [[Capability::Confined, Capability::Shell]];

type Needs = &'static [&'static [Capability]];

fn needed(ask: &str, payload: &[u8]) -> Result<Needs, Refusal> {
    let line = Asked::of(ask, payload).ok_or_else(|| unlisted(ask, payload))?;
    Ok(line.needs)
}

fn process(ask: &ProcessAsk) -> Needs {
    needed(PROCESS, &abi::encode(ask)).unwrap()
}

fn of_powers(powers: &[Capability]) -> Given {
    Given {
        powers: powers.to_vec(),
        ..Given::default()
    }
}

#[test]
fn a_sandboxed_run_needs_process_and_a_command_needs_shell() {
    let steps = ProcessAsk::Steps(abi::role::halo::Steps {
        name: "build".into(),
        read: Vec::new(),
        toolchains: Vec::new(),
        connect: None,
        lines: Vec::new(),
        places: Vec::new(),
        steps: Vec::new(),
        keep: Vec::new(),
    });
    assert_eq!(
        process(&steps),
        [[Capability::Process], [Capability::Upload]]
    );
    assert!(needed(PROCESS_TAKES, &[]).unwrap().is_empty());
    let run = ProcessAsk::Run {
        argv: vec!["sh".into()],
    };
    assert_eq!(process(&run), [[Capability::Shell]]);
    let start = ProcessAsk::Start {
        argv: vec!["sh".into()],
        background: true,
    };
    assert_eq!(process(&start), [[Capability::Shell]]);
    let next = ProcessAsk::Next {
        id: 1,
        every_ms: None,
    };
    assert_eq!(process(&next), [ANY_COMMANDS]);
}

#[test]
fn a_scoped_command_or_file_ask_needs_confined_or_shell_and_a_plain_file_ask_workdir() {
    let scope = abi::role::halo::Scope {
        folder: "21".into(),
        opened: Vec::new(),
    };
    let run = ProcessAsk::RunWithin {
        scope: scope.clone(),
        argv: vec!["sh".into()],
    };
    assert_eq!(process(&run), IN_A_FOLDER);
    let start = ProcessAsk::StartWithin {
        scope: scope.clone(),
        argv: vec!["sh".into()],
        background: false,
    };
    assert_eq!(process(&start), IN_A_FOLDER);
    let workdir = |ask: &WorkdirAsk| needed(WORKDIR, &abi::encode(ask)).unwrap();
    let read = WorkdirAsk::Read { path: "a".into() };
    assert_eq!(workdir(&read), [[Capability::Workdir]]);
    let within = WorkdirAsk::ReadWithin {
        scope,
        path: "a".into(),
    };
    assert_eq!(workdir(&within), IN_A_FOLDER);
}

#[test]
fn a_step_reads_past_what_the_answer_that_resumed_it_may_have_landed() {
    for target in [BLOBS_PUT, PROCESS, QUERY] {
        assert_eq!(since_answered_by(target), Since::Now, "{target}");
    }
    for target in [HTTP, HTTP_OPEN, LOCK, SUBMIT] {
        assert_eq!(since_answered_by(target), Since::Heard, "{target}");
    }
}

#[test]
fn a_step_whose_request_was_let_go_reads_where_the_row_it_was_sent_for_is_gone() {
    let let_go = Answered::of_a_request(Err(http::Failed::LetGo(7)));
    assert_eq!(let_go.since, Since::Block(7));
    assert_eq!(let_go.answer.unwrap_err().reason, reason::STALE);
    let answered = Answered::of_a_request(Ok(Vec::new()));
    assert_eq!(answered.since, Since::Heard);
}

fn entry(key: &[u8]) -> Entry {
    Entry {
        key: key.to_vec(),
        value: b"v".to_vec(),
    }
}

#[test]
fn a_scan_is_paged_at_most_max_page() {
    let most = u64::from(MAX_PAGE);
    assert_eq!(paged(Scan::prefix(b"q/")).limit, Some(most));
    assert_eq!(paged(Scan::prefix(b"q/").limit(most + 1)).limit, Some(most));
    assert_eq!(paged(Scan::prefix(b"q/").limit(3)).limit, Some(3));
}

#[test]
fn a_full_page_names_where_the_next_starts_and_rows_outside_the_range_are_dropped() {
    let scan = Scan::prefix(b"q/").limit(2);
    let entries = vec![entry(b"p/x"), entry(b"q/a"), entry(b"q/b"), entry(b"q/c")];
    let (rows, next) = page(&scan, entries);
    let keys: Vec<&[u8]> = rows.iter().map(|row| row.key.as_slice()).collect();
    assert_eq!(keys, vec![b"q/a".as_slice(), b"q/b".as_slice()]);
    assert_eq!(next, Some(b"q/b\0".to_vec()));

    let backwards = Scan::prefix(b"q/").limit(1).reverse();
    let (_, next) = page(&backwards, vec![entry(b"q/c")]);
    assert_eq!(next, Some(b"q/c".to_vec()));

    let (rows, next) = page(&scan, vec![entry(b"q/a")]);
    assert_eq!(rows.len(), 1);
    assert_eq!(next, None);
}

#[test]
fn an_http_request_is_asked_under_either_grant_that_lets_it_go_somewhere() {
    for target in [HTTP, HTTP_OPEN, HTTP_WHILE, HTTP_NEXT] {
        assert_eq!(
            needed(target, &[]).unwrap(),
            [[Capability::Http, Capability::Loopback]]
        );
    }
}

#[test]
fn a_landing_is_asked_under_the_submit_grant() {
    assert_eq!(needed(LAND, &[]).unwrap(), [[Capability::Submit]]);
}

#[test]
fn every_placement_reads_blobs() {
    assert!(needed(BLOBS_READ, &[]).unwrap().is_empty());
}

#[test]
fn every_placement_logs_and_says_so_without_waiting_for_a_head() {
    assert!(needed(LOG, &[]).unwrap().is_empty());
    assert!(matches!(since_answered_by(LOG), Since::Heard));
    assert!(!waits_on_other_than_the_node(LOG, &[]));
}

#[test]
fn a_programs_log_says_which_blocks_a_run_was_handed() {
    let unfinished = Event::Unfinished {
        since: 3,
        height: 5,
        why: stopped(),
    };
    assert_eq!(
        handed(&unfinished).said(9),
        "a run began at block 9, handed unfinished of blocks 3 to 5"
    );
    let head = Handed {
        since: None,
        height: None,
        ..handed(&unfinished)
    };
    assert_eq!(head.said(9), "a run began at block 9, handed unfinished");
}

#[test]
fn a_put_answered_with_its_bundle_is_asked_under_the_upload_grant() {
    assert_eq!(needed(BLOBS_PUT, &[]).unwrap(), [[Capability::Upload]]);
}

use node_client::wire::Covers;

#[test]
fn every_placement_reads_its_placement_and_proves() {
    assert!(needed(PLACEMENT, &[]).unwrap().is_empty());
    assert!(needed(CATALOG, &[]).unwrap().is_empty());
    assert!(needed(HEALTH, &[]).unwrap().is_empty());
    assert!(needed(HEALTH_COUNTED, &[]).unwrap().is_empty());
    assert!(needed(HALO_COUNTED, &[]).unwrap().is_empty());
    let of_a_stream = needed(HTTP_PACE, &[]).unwrap();
    assert_eq!(of_a_stream, needed(HTTP_NEXT, &[]).unwrap());
    assert!(needed(node_client::wire::route::CATALOG_PUT, &[]).is_err());
    assert!(needed(PROVE, &[]).unwrap().is_empty());
    assert!(needed(PROVE_FROM, &[]).unwrap().is_empty());
    assert!(needed(PROVE_CHANGES, &[]).unwrap().is_empty());
    assert!(needed(HOLD, &[]).unwrap().is_empty());
    assert!(needed(LOCK, &[]).unwrap().is_empty());
}

fn head(height: u64, since: u64) -> Vec<Event> {
    vec![Event::Head { height, since }]
}

fn events(handing: &Handing, tenancy: &Tenancy, height: u64) -> Vec<Event> {
    let works = handing.hand(tenancy, &[], Heads::Each, height);
    works.into_iter().map(|work| work.event).collect()
}

fn stopped() -> String {
    "the node stopped".to_owned()
}

#[tokio::test]
async fn a_held_placement_is_handed_nothing_and_the_next_head_covers_the_heights_between() {
    let tenancy = Tenancy::new(&Given::default());
    let handing = Handing::new(3, 3);
    assert_eq!(events(&handing, &tenancy, 5), head(5, 3));
    let holding = Holding::default();
    handing.held(&holding).await;
    handing.held(&holding).await;
    tenancy.leave(Left::window(3, 5), stopped());
    assert_eq!(events(&handing, &tenancy, 6), []);
    assert_eq!(events(&handing, &tenancy, 7), []);
    drop(holding);
    let unfinished = Event::Unfinished {
        since: 3,
        height: 5,
        why: stopped(),
    };
    let next = Event::Head {
        height: 8,
        since: 5,
    };
    assert_eq!(events(&handing, &tenancy, 8), [unfinished, next]);
    assert_eq!(events(&handing, &tenancy, 8), []);
}

#[test]
fn code_that_takes_no_heads_starts_no_run_at_a_quiet_block_and_is_handed_what_stays_open() {
    let tenancy = Tenancy::new(&Given::default());
    let handing = Handing::new(3, 3);
    let runs = |heads| {
        (4..=103)
            .map(|height| handing.hand(&tenancy, &[], heads, height).len())
            .sum::<usize>()
    };
    assert_eq!(runs(Heads::None), 0);
    assert_eq!(runs(Heads::Each), 100);
    for height in [104, 105] {
        tenancy.leave(Left::window(3, 5), stopped());
        let [again] = &handing.hand(&tenancy, &[], Heads::None, height)[..] else {
            panic!("the open work is handed alone at {height}")
        };
        assert!(matches!(
            again.event,
            Event::Unfinished {
                since: 3,
                height: 5,
                ..
            }
        ));
    }
}

#[tokio::test]
async fn work_whose_run_ended_well_stays_open_until_a_block_holds_every_op_the_run_submitted() {
    let work = Some(Left::window(45, 50));
    let submitted = Submitted::default();
    let (first, second) = (submitted.another(), submitted.another());
    let mut settling = Box::pin(still_open(work.clone(), 50, Ok(()), submitted));
    assert!(futures::poll!(&mut settling).is_pending());
    second.send(Ok(())).unwrap();
    assert!(futures::poll!(&mut settling).is_pending());
    first.send(Ok(())).unwrap();
    assert_eq!(settling.await, None);
    let submitted = Submitted::default();
    let (_in_flight, lost) = (submitted.another(), submitted.another());
    let mut settling = Box::pin(still_open(work.clone(), 50, Ok(()), submitted));
    assert!(futures::poll!(&mut settling).is_pending());
    lost.send(Err(stopped())).unwrap();
    assert_eq!(settling.await, Some((Left::window(45, 50), stopped())));
    let submitted = Submitted::default();
    let _in_flight = submitted.another();
    let refused = still_open(work, 50, Err(stopped()), submitted).await;
    assert_eq!(refused, Some((Left::window(45, 50), stopped())));
}

#[tokio::test]
async fn an_op_whose_fate_is_never_told_is_lost_and_never_read_as_landed() {
    let submitted = Submitted::default();
    drop(submitted.another());
    let left = still_open(Some(Left::window(45, 50)), 50, Ok(()), submitted).await;
    let (left, _why) = left.expect("the work is open");
    assert_eq!(left, Left::window(45, 50));
}

#[tokio::test]
async fn a_lane_run_whose_op_is_lost_leaves_the_block_it_ran_at_and_one_that_only_ended_nothing() {
    let submitted = Submitted::default();
    submitted.another().send(Err(stopped())).unwrap();
    let left = still_open(None, 50, Ok(()), submitted).await;
    assert_eq!(left, Some((Left::window(49, 50), stopped())));
    let nothing = Submitted::default();
    assert_eq!(still_open(None, 50, Err(stopped()), nothing).await, None);
}

#[tokio::test]
async fn a_second_run_holds_once_the_first_ended() {
    let handing = Handing::new(0, 0);
    let first = Holding::default();
    handing.held(&first).await;
    let second = Holding::default();
    let mut waiting = Box::pin(handing.held(&second));
    assert!(futures::poll!(&mut waiting).is_pending());
    drop(first);
    waiting.await;
    assert!(second.lock().await.is_some());
}

fn admitted(given: &Given, ask: &str, payload: &[u8]) -> Result<(), Refusal> {
    Admitted::by(given, ask.to_owned(), payload.to_vec()).map(drop)
}

#[test]
fn a_program_that_means_harm_is_answered_nothing_it_was_given_no_power_for() {
    let awaited = ASKS.iter().filter(|line| line.ask != STEP);
    for line in awaited {
        let payload: Vec<u8> = line.variant.iter().map(|(tag, _)| *tag).collect();
        let answer = admitted(&Given::default(), line.ask, &payload);
        let is_refused = answer.is_err_and(|refusal| refusal.reason == reason::UNAUTHORIZED);
        assert_eq!(is_refused, !line.needs.is_empty(), "{line:?}");
        for lacks in line.needs {
            let others = Capability::ALL
                .iter()
                .filter(|power| !lacks.contains(power));
            let given = of_powers(&others.copied().collect::<Vec<_>>());
            let refused = admitted(&given, line.ask, &payload).unwrap_err();
            assert_eq!(
                refused.reason,
                reason::UNAUTHORIZED,
                "{line:?} without {lacks:?}"
            );
        }
    }
}

#[test]
fn an_ask_is_admitted_by_what_the_program_itself_was_given() {
    let lane = |at: Option<&str>| {
        abi::encode(&LaneAsk::Open {
            lane: "door".to_owned(),
            to: vec![1],
            at: at.map(str::to_owned),
            meta: Vec::new(),
        })
    };
    let to_a_member = lane(None);
    let to_an_address = lane(Some("203.0.113.7:443"));
    let of_lanes = of_powers(&[Capability::Lane]);
    assert_eq!(admitted(&of_lanes, LANE, &to_a_member), Ok(()));
    let refused = admitted(&of_lanes, LANE, &to_an_address).unwrap_err();
    assert_eq!(refused.reason, reason::UNAUTHORIZED);
    assert!(refused.sentence.contains("abroad"), "{refused:?}");
    let abroad = of_powers(&[Capability::Lane, Capability::Abroad]);
    assert_eq!(admitted(&abroad, LANE, &to_an_address), Ok(()));
    let writes = of_powers(&[Capability::Submit]);
    assert!(admitted(&writes, BLOBS_PUT, &[]).is_err());
    assert_eq!(admitted(&Given::default(), QUERY, &[]), Ok(()));
}

#[test]
fn a_step_is_answered_at_once_only_what_is_listed() {
    let query = HostOp::Query {
        program: "chat".to_owned(),
        request: Vec::new(),
    };
    assert_eq!(step_line(&query).unwrap().variant.unwrap().1, "Query");
    assert!(step_line(&HostOp::Client).is_none());
    assert!(step_line(&HostOp::Get(vec![200; 9])).is_none());
}

#[test]
fn a_target_no_host_serves_is_refused_and_an_unread_ask_too() {
    for target in ["store", "screen", "input"] {
        let refused = needed(target, &[]).unwrap_err();
        assert_eq!(refused.reason, reason::UNSUPPORTED, "{target}");
    }
    assert!(needed(PROCESS, &[0xFF]).is_err());
}

#[test]
fn a_listed_row_is_served_as_proven_and_one_the_chain_holds_not_is_dropped() {
    let rows = vec![
        Row {
            key: b"q/1".to_vec(),
            value: b"relayed".to_vec(),
        },
        Row {
            key: b"q/2".to_vec(),
            value: b"relayed".to_vec(),
        },
    ];
    let found = vec![Sought::Written(b"proven".to_vec()), Sought::Missing];
    assert_eq!(
        held("model", rows, found),
        vec![Row {
            key: b"q/1".to_vec(),
            value: b"proven".to_vec(),
        }]
    );
}

#[tokio::test]
async fn an_unverified_placement_reads_its_rows_as_its_node_lists_them_without_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = node_home::Workspace::at(dir.path());
    let settings = node_home::LightSettings {
        network: "duckpond".to_owned(),
        epoch_length: 64,
        epoch: 5,
        validators: vec![hex::encode([7; 32])],
        verify: false,
    };
    let unreachable = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings, &unreachable).unwrap();
    let rows = vec![Row {
        key: b"queue/assigned".to_vec(),
        value: b"row".to_vec(),
    }];
    let unasked = |_: light::Prove| async {
        Err::<light::Proved, String>("an unverified read proves nothing".to_owned())
    };
    let trust = light.trusted().unwrap();
    let read = proven_rows(&light, &trust, "model", rows.clone(), u64::MAX, unasked).await;
    assert_eq!(read, Ok(rows));
}

fn refused(reason: &str) -> node_client::Result<()> {
    Err(node_client::Error::Refused(Refusal::new(reason, "no")))
}

#[test]
fn a_held_send_is_landed_an_aged_anchor_is_signed_again_and_any_other_refusal_ends_it() {
    assert!(matches!(sent(Ok(())), Sent::Landed));
    assert!(matches!(sent(refused(reason::DUPLICATE)), Sent::Landed));
    assert!(matches!(sent(refused(reason::ANCHOR)), Sent::AgedOut));
    let Sent::Refused(ended) = sent(refused(reason::WRONG_STATE)) else {
        panic!("a refusal that is neither held nor aged goes to the program");
    };
    assert_eq!(ended.reason, reason::WRONG_STATE);
}

/// The last block that may hold a frame signed at the first.
const UNTIL: u64 = 1 + ANCHOR_WINDOW;

fn the_node_stopped() -> node_client::Error {
    node_client::Error::Failed {
        status: 500,
        sentence: "the node stopped".to_owned(),
    }
}

#[tokio::test]
async fn a_send_the_stopping_node_failed_waits_for_its_next_head_and_lands_without_refusing_the_run()
 {
    let (newest, mut heads) = watch::channel(at(1));
    let sends = AtomicU64::new(0);
    let send = || {
        let send = sends.fetch_add(1, Ordering::SeqCst);
        async move {
            match send {
                0 => Err(the_node_stopped()),
                _ => Ok(()),
            }
        }
    };
    let mut sending = Box::pin(state::posted(UNTIL, send, &mut heads));
    assert!(futures::poll!(&mut sending).is_pending());
    assert_eq!(
        sends.load(Ordering::SeqCst),
        1,
        "nothing is sent again before a head"
    );
    newest.send_replace(at(2));
    assert!(matches!(sent(sending.await), Sent::Landed));
    assert_eq!(sends.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_send_whose_own_anchor_aged_out_comes_back_to_be_signed_again_without_a_new_head() {
    let (_newest, mut heads) = watch::channel(at(UNTIL));
    let sending = state::posted(UNTIL, || async { refused(reason::ANCHOR) }, &mut heads);
    assert!(matches!(sent(sending.await), Sent::AgedOut));
}

#[tokio::test]
async fn a_send_signed_past_where_its_node_stands_is_sent_again_until_that_node_comes_so_far() {
    let signed_at = 9;
    let (newest, mut heads) = watch::channel(at(signed_at));
    let (stands, sends) = (AtomicU64::new(0), AtomicU64::new(0));
    let send = || {
        sends.fetch_add(1, Ordering::SeqCst);
        let knows_the_anchor = stands.load(Ordering::SeqCst) >= signed_at;
        async move {
            match knows_the_anchor {
                true => Ok(()),
                false => refused(reason::ANCHOR),
            }
        }
    };
    let until = signed_at + ANCHOR_WINDOW;
    let mut sending = Box::pin(state::posted(until, send, &mut heads));
    assert!(futures::poll!(&mut sending).is_pending());
    for (height, sent) in [(1, 2), (8, 3)] {
        stands.store(height, Ordering::SeqCst);
        newest.send_replace(at(height));
        assert!(futures::poll!(&mut sending).is_pending());
        assert_eq!(sends.load(Ordering::SeqCst), sent);
    }
    stands.store(signed_at, Ordering::SeqCst);
    newest.send_replace(at(signed_at));
    assert!(matches!(sent(sending.await), Sent::Landed));
    assert_eq!(sends.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn a_send_cut_off_once_its_node_took_it_is_held_when_sent_again_and_is_looked_up() {
    let (newest, mut heads) = watch::channel(at(1));
    let sends = AtomicU64::new(0);
    let send = || {
        let send = sends.fetch_add(1, Ordering::SeqCst);
        async move {
            match send {
                0 => Err(node_client::Error::Closed),
                _ => refused(reason::DUPLICATE),
            }
        }
    };
    let mut sending = Box::pin(state::posted(UNTIL, send, &mut heads));
    assert!(futures::poll!(&mut sending).is_pending());
    newest.send_replace(at(2));
    assert_eq!(pooled(sending.await), Ok(()));
    assert_eq!(sends.load(Ordering::SeqCst), 2);
}

#[test]
fn a_send_its_node_holds_or_finds_aged_is_looked_up_and_any_other_refusal_answers_the_program() {
    assert_eq!(pooled(Ok(())), Ok(()));
    assert_eq!(pooled(refused(reason::DUPLICATE)), Ok(()));
    assert_eq!(pooled(refused(reason::ANCHOR)), Ok(()));
    assert_eq!(pooled(Err::<(), _>(node_client::Error::Unlanded)), Ok(()));
    let told = pooled(refused(reason::UNAUTHORIZED)).unwrap_err();
    assert_eq!(told.reason, reason::UNAUTHORIZED);
}

fn kept(outcome: Outcome) -> abi::Receipt {
    abi::Receipt {
        program: "crosspond".into(),
        outcome,
        events: Vec::new(),
        nested: Vec::new(),
    }
}

fn at(height: u64) -> Option<Head> {
    Some(Head {
        height,
        id: [0; 32],
        time: height * 10,
    })
}

fn found(held: Located) -> node_client::Result<TxFound> {
    Ok(TxFound {
        located: Some(held),
        covers: None,
    })
}

fn unfound(from: u64, through: u64) -> node_client::Result<TxFound> {
    Ok(TxFound {
        located: None,
        covers: Some(Covers { from, through }),
    })
}

async fn located_in<F>(
    newest: &mut watch::Receiver<Option<Head>>,
    anchored: u64,
    find: impl Fn() -> F,
) -> Result<Option<Located>, Refusal>
where
    F: std::future::Future<Output = node_client::Result<TxFound>>,
{
    let placed = |at| {
        let found = find();
        async move { Ok(placed_by(at, anchored, found.await.map_err(unanswered)?)) }
    };
    located_by(newest, placed).await
}

#[tokio::test]
async fn a_frame_a_block_holds_is_found_at_the_next_head_and_nothing_is_asked_before_one() {
    let (newest, mut heads) = watch::channel(at(1));
    let finds = AtomicU64::new(0);
    let find = || {
        finds.fetch_add(1, Ordering::SeqCst);
        let held = located(Some(kept(Outcome::Applied { output: vec![7] })));
        async move { found(held) }
    };
    let mut locating = Box::pin(located_in(&mut heads, 1, find));
    assert!(futures::poll!(&mut locating).is_pending());
    assert_eq!(finds.load(Ordering::SeqCst), 0);
    newest.send_replace(at(2));
    let held = locating.await.unwrap().expect("the block holds the frame");
    assert_eq!(verdict(held), Ok(vec![7]));
    assert_eq!(finds.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_landing_its_restarted_node_lost_is_posted_again_once_the_heads_come_back() {
    let (newest, mut heads) = watch::channel(at(3));
    let (rejoined, mut rejoins) = watch::channel(1);
    let pooled = AtomicU64::new(1);
    let find = || {
        let block_holds_it = pooled.load(Ordering::SeqCst) > 0;
        let held = located(Some(kept(Outcome::Applied { output: vec![7] })));
        async move {
            match block_holds_it {
                true => found(held),
                false => unfound(4, 4),
            }
        }
    };
    let post = || {
        pooled.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }
    };
    let locating = located_in(&mut heads, 3, find);
    let mut landing = Box::pin(posted_until(locating, &mut rejoins, post));
    assert!(futures::poll!(&mut landing).is_pending());

    let the_node_restarts = 0;
    pooled.store(the_node_restarts, Ordering::SeqCst);
    newest.send_replace(at(4));
    assert!(futures::poll!(&mut landing).is_pending());
    assert_eq!(pooled.load(Ordering::SeqCst), 0);

    rejoined.send_modify(|streams| *streams += 1);
    assert!(futures::poll!(&mut landing).is_pending());
    assert_eq!(pooled.load(Ordering::SeqCst), 1);
    newest.send_replace(at(5));
    let held = landing
        .await
        .unwrap()
        .expect("the next block holds the frame");
    assert_eq!(verdict(held), Ok(vec![7]));
}

#[tokio::test]
async fn a_landing_posted_again_waits_on_while_its_node_holds_it_and_ends_on_another_refusal() {
    let answers = [reason::DUPLICATE, reason::ANCHOR, reason::UNAUTHORIZED];
    let (rejoined, mut rejoins) = watch::channel(1);
    let posts = AtomicU64::new(0);
    let post = || {
        let nth = posts.fetch_add(1, Ordering::SeqCst) as usize;
        async move { refused(answers[nth]) }
    };
    let locating = std::future::pending();
    let mut landing = Box::pin(posted_until(locating, &mut rejoins, post));
    for posted in 1..=2 {
        rejoined.send_modify(|streams| *streams += 1);
        assert!(futures::poll!(&mut landing).is_pending());
        assert_eq!(posts.load(Ordering::SeqCst), posted);
    }
    rejoined.send_modify(|streams| *streams += 1);
    assert_eq!(landing.await.unwrap_err().reason, reason::UNAUTHORIZED);
}

#[tokio::test]
async fn a_frame_no_block_holds_is_looked_up_at_each_head_and_given_up_only_past_its_window() {
    let last = 3 + ANCHOR_WINDOW;
    let (newest, mut heads) = watch::channel(at(3));
    let through = AtomicU64::new(last - 1);
    let find = || {
        let through = through.load(Ordering::SeqCst);
        async move { unfound(4, through) }
    };
    let mut locating = Box::pin(located_in(&mut heads, 3, find));
    newest.send_replace(at(last - 1));
    assert!(futures::poll!(&mut locating).is_pending());
    through.store(last, Ordering::SeqCst);
    newest.send_replace(at(last));
    assert!(matches!(locating.await, Ok(None)));
}

#[tokio::test]
async fn a_frame_is_never_given_up_when_its_node_let_go_of_a_block_that_could_hold_it() {
    let last = 3 + ANCHOR_WINDOW;
    let let_go_of_the_first = || unfound(5, last + 1);
    let kept_nothing = || -> node_client::Result<TxFound> {
        Ok(TxFound {
            located: None,
            covers: None,
        })
    };
    let answers: [&dyn Fn() -> node_client::Result<TxFound>; 2] =
        [&let_go_of_the_first, &kept_nothing];
    for answer in answers {
        let (newest, mut heads) = watch::channel(at(3));
        let find = || async move { answer() };
        let mut locating = Box::pin(located_in(&mut heads, 3, find));
        newest.send_replace(at(last - 1));
        assert!(futures::poll!(&mut locating).is_pending());
        newest.send_replace(at(last));
        let told = locating.await.unwrap_err();
        assert_eq!(told.reason, reason::WRONG_STATE);
        assert!(told.sentence.contains("block from 4"), "{}", told.sentence);
    }
}

#[tokio::test]
async fn a_frame_is_not_given_up_while_the_node_looked_in_is_behind_the_end_of_its_window() {
    let (newest, mut heads) = watch::channel(at(3));
    let last = 3 + ANCHOR_WINDOW;
    let caught_up = AtomicU64::new(0);
    let find = || {
        let caught_up = caught_up.load(Ordering::SeqCst) == 1;
        let held = located(Some(kept(Outcome::Applied { output: vec![7] })));
        async move {
            match caught_up {
                true => found(held),
                false => unfound(4, last - 1),
            }
        }
    };
    let mut locating = Box::pin(located_in(&mut heads, 3, find));
    newest.send_replace(at(last + 1));
    assert!(futures::poll!(&mut locating).is_pending());
    caught_up.store(1, Ordering::SeqCst);
    newest.send_replace(at(last + 2));
    let held = locating.await.unwrap().expect("the block holds the frame");
    assert_eq!(verdict(held), Ok(vec![7]));
}

fn located(receipt: Option<abi::Receipt>) -> Located {
    let tx = node_client::wire::Tx {
        hash: [7; 32],
        signer: Vec::new(),
        anchor: Tip {
            height: 3,
            id: [0; 32],
        },
        target: "crosspond".into(),
        size: 0,
        payload: None,
        receipt,
    };
    Located {
        height: 5,
        position: 0,
        time: 0,
        tx,
    }
}

#[test]
fn a_step_that_a_landing_resumes_reads_at_or_past_the_block_it_landed_in() {
    let applied = Outcome::Applied { output: vec![7] };
    let rejected = Outcome::Rejected(Refusal::new(reason::WRONG_STATE, "no"));
    for outcome in [applied, rejected] {
        let answered = Answered::of_landing(Ok(located(Some(kept(outcome.clone())))));
        assert_eq!(answered.since, Since::Block(5));
        assert_eq!(answered.answer, super::applied(outcome));
    }
    let refused = Answered::of_landing(Err(headless()));
    assert_eq!(refused.since, Since::Now);
    assert_eq!(refused.answer, Err(headless()));
}

/// A node that closes the session its second pin is asked on, and opens one only while told to.
struct Restarting {
    opens: watch::Receiver<bool>,
    pins: AtomicU64,
}

fn pinned_4() -> Vec<u8> {
    let pinned = abi::encode(&pinned_at(4));
    let framed = [&(pinned.len() as u32).to_le_bytes()[..], &pinned];
    framed.concat()
}

async fn sessioned(
    State(node): State<Arc<Restarting>>,
    upgrade: WebSocketUpgrade,
) -> axum::response::Response {
    let mut opens = node.opens.clone();
    opens.wait_for(|opens| *opens).await.unwrap();
    upgrade.on_upgrade(|socket| answering(node, socket))
}

async fn answering(node: Arc<Restarting>, mut socket: WebSocket) {
    while let Some(Ok(message)) = socket.recv().await {
        let Message::Binary(ask) = message else {
            continue;
        };
        let SessionAsk { id, asked, .. } = abi::decode(&ask).unwrap();
        let SessionAsked::Route { route, .. } = asked else {
            continue;
        };
        let body = match route {
            SessionRoute::Submit => abi::encode(&node_client::wire::Submitted::Pooled),
            SessionRoute::Pin => match node.pins.fetch_add(1, Ordering::SeqCst) {
                1 => return,
                _ => pinned_4(),
            },
            other => panic!("the run asked {other:?}"),
        };
        for told in [Told::Status(200), Told::Body(body), Told::Ended] {
            let told = abi::encode(&SessionTold { id, told });
            socket.send(Message::Binary(told.into())).await.unwrap();
        }
    }
}

async fn located_at_once() -> Vec<u8> {
    let held = located(Some(kept(Outcome::Applied { output: vec![7] })));
    abi::encode(&found(held).unwrap())
}

fn restarting(opens: watch::Receiver<bool>) -> Client {
    let pins = AtomicU64::new(0);
    let node = axum::Router::new()
        .route(route::SESSION, get(sessioned))
        .route(route::TX_FIND, post(located_at_once))
        .with_state(Arc::new(Restarting { opens, pins }));
    node_client::sim::client(node).sessioned()
}

async fn landing(
    node: &Client,
    newest: &watch::Sender<Option<Head>>,
    rejoined: &watch::Sender<u64>,
) -> Result<Vec<u8>, Refusal> {
    let (mut heads, mut rejoins) = (newest.subscribe(), rejoined.subscribe());
    let post = || async {
        let send = || node.submit(vec![7], Preconfirm::Off);
        state::posted(UNTIL, send, &mut newest.subscribe()).await
    };
    let find = || async {
        let (hash, most) = ([7; 32], 0);
        let find = || node.tx_find(TxFind { hash, most });
        state::asked(find, &mut newest.subscribe(), "tx_find").await
    };
    pooled(post().await)?;
    let locating = located_in(&mut heads, 3, find);
    let located = posted_until(locating, &mut rejoins, post).await?;
    verdict(located.expect("the next block holds the frame")).map_err(Unlanded::refusal)
}

#[tokio::test]
async fn landings_in_flight_as_their_node_restarts_all_end_and_let_the_runs_reading_go() {
    let (opens, opening) = watch::channel(true);
    let node = restarting(opening);
    let (newest, rejoined) = (watch::channel(at(4)).0, watch::channel(0).0);
    let reads = Arc::new(retain::Reads::default());
    let reading = Arc::new(reads.begin(4));
    drop(node.pin().await.unwrap());
    let mut flying = Flying::new();
    for _ in 0..3 {
        let (landing, reading) = (landing(&node, &newest, &rejoined), reading.clone());
        flying.push(async move { (landing.await, reading) });
    }
    drop(reading);
    assert!(futures::poll!(std::pin::pin!(flying.next())).is_pending());
    let the_node_stopped = flying.beside(node.pin()).await;
    assert!(the_node_stopped.is_err());
    assert_eq!(reads.lowest(), Some(4));

    opens.send_replace(false);
    newest.send_replace(at(5));
    rejoined.send_modify(|streams| *streams += 1);
    let (landed, _) = flying.next().await.unwrap();
    assert_eq!(landed, Ok(vec![7]));
    opens.send_replace(true);
    drop(flying.beside(node.pin()).await.unwrap());
    for _ in 0..2 {
        let (landed, _) = flying.next().await.unwrap();
        assert_eq!(landed, Ok(vec![7]));
    }
    assert!(flying.next().await.is_none());
    assert_eq!(reads.lowest(), None);
}

#[test]
fn a_frame_found_carried_answers_its_receipt_and_one_kept_without_says_so() {
    let held = kept(Outcome::Applied { output: vec![4] });
    assert_eq!(verdict(located(Some(held))), Ok(vec![4]));
    let refusal = Refusal::new(reason::WRONG_STATE, "the invite is for a person");
    let refused = kept(Outcome::Rejected(refusal.clone()));
    let told = verdict(located(Some(refused)));
    assert_eq!(told, Err(Unlanded::Refused(refusal)));
    let Err(Unlanded::Unknown(told)) = verdict(located(None)) else {
        panic!("a frame with no receipt is not known to be refused");
    };
    assert!(told.sentence.contains("block 5"), "{}", told.sentence);
}

async fn link_served() -> [u8; 4] {
    let (mut near, mut far) = tokio::net::UnixStream::pair().unwrap();
    let mut heard = [0; 4];
    let hearing = tokio::io::AsyncReadExt::read_exact(&mut far, &mut heard);
    let saying = tokio::io::AsyncWriteExt::write_all(&mut near, b"ping");
    let (read, said) = futures::join!(hearing, saying);
    read.unwrap();
    said.unwrap();
    heard
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_run_that_computes_without_yielding_leaves_the_halos_links_served() {
    let runs = Runs::default();
    let (said, heard) = tokio::sync::oneshot::channel();
    let started = runs.start(async move {
        let link = tokio::spawn(link_served());
        let computed_until_served = tokio::runtime::Handle::current().block_on(link);
        let _ = said.send(computed_until_served.unwrap());
    });
    assert!(started.is_some());
    let served = heard.await;
    assert_eq!(
        served.expect("the run held the links' only worker"),
        *b"ping"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ended_tenancy_stops_its_runs_and_starts_none_after() {
    let tenancy = Tenancy::new(&Given::default());
    let runs = &tenancy.runs;
    let (kept, stopped) = tokio::sync::oneshot::channel::<()>();
    let started = runs.start(async move {
        let _kept = kept;
        std::future::pending::<()>().await;
    });
    assert!(started.is_some());
    tenancy.end().await;
    assert!(stopped.await.is_err());
    assert!(runs.start(async {}).is_none());
}

#[test]
fn reading_or_stopping_a_scoped_run_needs_confined_or_shell() {
    let scope = abi::role::halo::Scope {
        folder: "21".into(),
        opened: Vec::new(),
    };
    let next = ProcessAsk::NextWithin {
        scope: scope.clone(),
        id: 1,
        every_ms: None,
    };
    assert_eq!(process(&next), IN_A_FOLDER);
    let stop = ProcessAsk::StopWithin { scope, id: 1 };
    assert_eq!(process(&stop), IN_A_FOLDER);
}

#[test]
fn a_call_on_the_computer_a_server_a_peer_or_another_run_waits_on_other_than_the_node() {
    let waits = |ask: &ProcessAsk| waits_on_other_than_the_node(PROCESS, &abi::encode(ask));
    assert!(waits(&ProcessAsk::NextFiles {
        id: 1,
        every_ms: None,
    }));
    assert!(waits(&ProcessAsk::Run {
        argv: vec!["sh".into()],
    }));
    assert!(waits(&ProcessAsk::ReadApproved { id: 1, from: 0 }));
    assert!(!waits(&ProcessAsk::Held { name: "7-1".into() }));
    assert!(!waits(&ProcessAsk::Start {
        argv: vec!["sh".into()],
        background: true,
    }));
    let elsewhere = [HTTP, HTTP_OPEN, HTTP_WHILE, HTTP_NEXT, LANE, HOLD, WORKDIR];
    for target in elsewhere {
        assert!(waits_on_other_than_the_node(target, &[]), "{target}");
    }
    for target in [
        QUERY, QUERY_AT, QUERY_AS, BLOBS_READ, PROVE, PROVE_FROM, SUBMIT, LAND,
    ] {
        assert!(!waits_on_other_than_the_node(target, &[]), "{target}");
    }
}

#[test]
fn starting_a_kept_command_needs_confined_or_shell_and_finding_one_by_its_name_any_of_them() {
    let start = ProcessAsk::StartKept {
        name: "7-1".into(),
        scope: None,
        argv: vec!["ls".into()],
        background: false,
    };
    assert_eq!(process(&start), IN_A_FOLDER);
    let held = ProcessAsk::Held { name: "7-1".into() };
    assert_eq!(process(&held), [ANY_COMMANDS]);
}

#[test]
fn an_approved_command_needs_the_grant_of_its_own_and_no_shell() {
    let asks = [
        ProcessAsk::StartApproved {
            name: "9-1".into(),
            command: "agy".into(),
        },
        ProcessAsk::WriteApproved {
            id: 1,
            bytes: Vec::new(),
        },
        ProcessAsk::ReadApproved { id: 1, from: 0 },
        ProcessAsk::HearApproved {
            id: 1,
            held: Vec::new(),
        },
        ProcessAsk::AnswerApproved {
            id: 1,
            ask: "ab".into(),
            answer: Vec::new(),
        },
    ];
    for ask in &asks {
        assert_eq!(process(ask), [[Capability::Command]]);
    }
}

#[test]
fn a_guest_signs_only_for_its_own_program_and_the_targets_it_was_given() {
    let given = Given {
        targets: vec!["blobs".to_owned()],
        ..Given::default()
    };
    assert_eq!(super::unreached("compute", &[], &given, "compute"), None);
    assert_eq!(super::unreached("compute", &[], &given, "blobs"), None);
    let refused = super::unreached("compute", &[], &given, "model").unwrap();
    assert!(refused.contains("model"), "{refused}");
    let nothing = Given::default();
    assert!(super::unreached("compute", &[], &nothing, "blobs").is_some());
}

#[test]
fn a_guest_signs_for_the_names_its_program_had_before_a_rename() {
    let earlier = vec!["compute".to_owned()];
    let nothing = Given::default();
    assert_eq!(
        super::unreached("o/compute", &earlier, &nothing, "compute"),
        None
    );
    assert!(super::unreached("o/compute", &earlier, &nothing, "model").is_some());
}

fn pinned_at(height: u64) -> Pinned {
    Pinned {
        pin: 3,
        head: Head {
            height,
            id: [0; 32],
            time: height * 10,
        },
    }
}

fn woken() -> Env {
    Env {
        network: b"duckpond".to_vec(),
        height: 2,
        time: 20,
        me: "forge".into(),
        origin: Origin::System,
        sender: None,
        roles: abi::Roles::default(),
        cause: Cause::Direct,
    }
}

#[test]
fn a_step_is_handed_the_height_and_time_of_the_head_its_reads_are_pinned_at() {
    let env = pinned_env(&woken(), &pinned_at(9));
    let pinned = Env {
        height: 9,
        time: 90,
        ..woken()
    };
    assert_eq!(env, pinned);
}

#[tokio::test]
async fn an_unverified_placement_reads_a_pinned_row_through_the_scan_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = node_home::Workspace::at(dir.path());
    let settings = node_home::LightSettings {
        network: "duckpond".to_owned(),
        epoch_length: 64,
        epoch: 5,
        validators: vec![hex::encode([7; 32])],
        verify: false,
    };
    let unreachable = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings, &unreachable).unwrap();
    let scanned = std::sync::Mutex::new(Vec::new());
    let scan = |scan: Scan| {
        scanned.lock().unwrap().push(scan.lo);
        let pinned = Entry {
            key: b"q/1".to_vec(),
            value: b"pinned".to_vec(),
        };
        async move { Ok(vec![pinned]) }
    };
    let rows = [
        Seek {
            key: b"q/1".to_vec(),
            value: None,
        },
        Seek {
            key: b"q/2".to_vec(),
            value: None,
        },
    ];
    let unasked = |_: light::Prove| async {
        Err::<light::Proved, String>("an unverified read proves nothing".to_owned())
    };
    let trust = light.trusted().unwrap();
    let sought = light
        .seek_through(&trust, "model", &rows, 9, scan, unasked)
        .await;
    let read = vec![Sought::Written(b"pinned".to_vec()), Sought::Missing];
    assert_eq!(sought, Ok(read));
    let asked = vec![b"q/1".to_vec(), b"q/2".to_vec()];
    assert_eq!(scanned.into_inner().unwrap(), asked);
}

fn at_or_past(floor: u64) -> impl Fn(&Pinned) -> bool {
    move |close| close.head.height >= floor
}

#[tokio::test]
async fn every_prove_of_a_run_is_answered_at_the_close_its_first_prove_pinned() {
    let newest = AtomicU64::new(9);
    let pins = AtomicU64::new(0);
    let (newest, pins) = (&newest, &pins);
    let pin = move || async move {
        pins.fetch_add(1, Ordering::Relaxed);
        Ok::<Pinned, Refusal>(pinned_at(newest.load(Ordering::Relaxed)))
    };
    let proving = Proving::unpinned();
    let first = proving.close(at_or_past(0), pin).await.unwrap();
    newest.store(12, Ordering::Relaxed);
    let again = proving.close(at_or_past(0), pin).await.unwrap();
    assert_eq!((first.head.height, again.head.height), (9, 9));
    assert_eq!(pins.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_run_that_asks_from_a_height_proves_at_a_close_there_and_lets_the_one_below_go() {
    let newest = AtomicU64::new(9);
    let newest = &newest;
    let pin =
        move || async move { Ok::<Pinned, Refusal>(pinned_at(newest.load(Ordering::Relaxed))) };
    let proving = Proving::unpinned();
    let proof_begun = proving.close(at_or_past(0), pin).await.unwrap();
    newest.store(12, Ordering::Relaxed);
    let from = proving.close(at_or_past(11), pin).await.unwrap();
    let later = proving.close(at_or_past(0), pin).await.unwrap();
    assert_eq!((from.head.height, later.head.height), (12, 12));
    assert_eq!(proof_begun.head.height, 9);
    assert_eq!(
        Arc::strong_count(&proof_begun),
        1,
        "only the proof begun at it keeps the earlier close pinned"
    );
}

#[tokio::test]
async fn a_run_whose_close_pin_was_refused_pins_again_at_its_next_prove() {
    let proving = Proving::unpinned();
    let unstamped =
        || async { Err::<Pinned, Refusal>(Refusal::new(reason::NOT_YET, "no close stamped yet")) };
    assert!(proving.close(at_or_past(0), unstamped).await.is_err());
    let stamped = || async { Ok::<Pinned, Refusal>(pinned_at(9)) };
    let close = proving.close(at_or_past(0), stamped).await.unwrap();
    assert_eq!(close.head.height, 9);
}

#[test]
fn a_read_its_node_refuses_stale_ends_the_run_that_read_at_the_pin() {
    let let_go = super::LetGo::default();
    let gone = abi::Refusal::new(abi::reason::STALE, "this node holds no pin 7");
    let read: Result<(), String> = let_go.read(Err(node_client::Error::Refused(gone)));
    assert!(read.is_err());
    assert!(let_go.held().is_err(), "the run's pin is gone");
}

#[test]
fn a_read_refused_for_its_own_reason_leaves_the_runs_pins_held() {
    let let_go = super::LetGo::default();
    let refused = abi::Refusal::new(abi::reason::NOT_FOUND, "no such row");
    let read: Result<(), String> = let_go.read(Err(node_client::Error::Refused(refused)));
    assert!(read.is_err());
    assert_eq!(let_go.held(), Ok(()));
}

#[test]
fn an_absent_blob_ends_the_run_where_its_node_let_go_of_blobs_past_the_height_it_reads_at() {
    let let_go = super::LetGo::default();
    assert!(let_go.blobs(7, Ok(Some(9))).is_err());
    assert!(let_go.held().is_err(), "the run is handed again");
}

#[test]
fn an_absent_blob_never_was_where_its_node_holds_back_to_the_height_or_cannot_say() {
    let let_go = super::LetGo::default();
    let refused = |reason: &str| Err(node_client::Error::Refused(abi::Refusal::new(reason, "")));
    assert_eq!(let_go.blobs(7, Ok(Some(7))), Ok(()));
    assert_eq!(let_go.blobs(7, Ok(None)), Ok(()));
    assert_eq!(let_go.blobs(7, refused(abi::reason::UNAUTHORIZED)), Ok(()));
    assert_eq!(let_go.held(), Ok(()));
}

#[test]
fn an_absent_blob_is_not_believed_while_its_node_has_not_said_how_far_back_it_holds() {
    let let_go = super::LetGo::default();
    let unchecked = abi::Refusal::new(abi::reason::WRONG_STATE, "its state did not read");
    let asked = Err(node_client::Error::Refused(unchecked));
    assert!(let_go.blobs(7, asked).is_err());
    assert!(let_go.blobs(7, Err(node_client::Error::Closed)).is_err());
    assert_eq!(let_go.held(), Ok(()), "the run goes on and may ask again");
}

fn followed_by(prefix: &[u8]) -> FollowAsk {
    FollowAsk {
        id: 1,
        program: "model".to_owned(),
        prefixes: vec![prefix.to_vec()],
    }
}

#[test]
fn a_successors_follow_opens_cut_where_its_predecessor_was_last_handed_it() {
    let queue = followed_by(b"q/");
    let predecessor = Handing::new(3, 3);
    let load = Window {
        since: 3,
        after: Seeding::Load,
    };
    assert_eq!(predecessor.window(&queue), load);
    let handed = Window {
        since: 9,
        after: Seeding::Cut,
    };
    let mut open = predecessor.open().expect("a running placement is open");
    open.passed(&queue, Some(handed));
    drop(open);
    let successor = Handing::new(12, 12);
    drop(predecessor.retire(&successor));
    assert!(
        predecessor.open().is_none(),
        "a retired placement is handed nothing more"
    );
    assert_eq!(successor.window(&queue), handed);
    let own = Window {
        since: 12,
        after: Seeding::Load,
    };
    assert_eq!(successor.window(&followed_by(b"t/")), own);
}

#[test]
fn a_follow_its_predecessor_opened_and_never_handed_loads_from_the_predecessors_load() {
    let queue = followed_by(b"q/");
    let predecessor = Handing::new(3, 3);
    let load = predecessor.window(&queue);
    let successor = Handing::new(12, 12);
    drop(predecessor.retire(&successor));
    assert_eq!(successor.window(&queue), load);
    let next = Handing::new(20, 20);
    drop(successor.retire(&next));
    assert_eq!(
        next.window(&queue),
        load,
        "a window passes on through each replacement"
    );
}

#[test]
fn what_a_replaced_code_left_open_and_the_heads_it_was_never_handed_go_to_the_code_after_it() {
    let tenancy = Tenancy::new(&Given::default());
    let replaced = Handing::new(3, 3);
    assert_eq!(events(&replaced, &tenancy, 5), head(5, 3));
    let successor = Handing::new(9, 9);
    drop(replaced.retire(&successor));
    tenancy.leave(Left::window(3, 5), stopped());
    let unfinished = Event::Unfinished {
        since: 3,
        height: 5,
        why: stopped(),
    };
    let next = Event::Head {
        height: 10,
        since: 5,
    };
    assert_eq!(events(&successor, &tenancy, 10), [unfinished, next]);
}

#[test]
fn an_env_ask_needs_confined_or_shell_and_putting_from_one_needs_upload_too() {
    use abi::role::halo::{Env, Isolation, Scope};
    let env = Env {
        scope: Scope {
            folder: "21".into(),
            opened: Vec::new(),
        },
        isolation: Isolation::Full {
            connect: Vec::new(),
        },
    };
    let run = abi::encode(&ProcessAsk::RunIn {
        env: env.clone(),
        argv: vec!["ls".into()],
    });
    assert_eq!(needed(PROCESS, &run).unwrap(), IN_A_FOLDER);
    let put = abi::encode(&ProcessAsk::PutAskedIn {
        env,
        id: 1,
        ask: "a".into(),
        kind: "a".into(),
    });
    assert_eq!(
        needed(PROCESS, &put).unwrap(),
        [IN_A_FOLDER[0].as_slice(), &[Capability::Upload]]
    );
}

#[test]
fn each_run_a_placement_begins_is_numbered_in_turn_so_its_start_and_end_lines_pair() {
    let runs = Runs::default();
    let first = runs.begin();
    let second = runs.begin();
    assert_eq!((first.number, second.number), (0, 1));
}

#[test]
fn a_query_as_a_kept_key_needs_secrets_while_a_query_as_the_halo_needs_nothing() {
    assert_eq!(needed(QUERY_AS, &[]).unwrap(), [[Capability::Secrets]]);
    assert!(needed(QUERY, &[]).unwrap().is_empty());
}

#[test]
fn code_asked_here_needs_nothing_and_what_it_answers_is_of_no_head() {
    assert!(needed(QUERY_HERE, &[]).unwrap().is_empty());
    assert!(!waits_on_other_than_the_node(QUERY_HERE, &[]));
    assert!(matches!(since_answered_by(QUERY_HERE), Since::Heard));
    assert!(matches!(since_answered_by(QUERY), Since::Now));
}
