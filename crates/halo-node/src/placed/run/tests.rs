// What a placed program's host asks of its grants before it takes an awaited call: a sandboxed run
// needs Process, an unconfined command needs Shell, and a target it serves no grant for is refused.
use super::*;

fn process(ask: &ProcessAsk) -> Needs {
    needed(PROCESS, &abi::encode(ask)).unwrap()
}

#[test]
fn a_sandboxed_run_needs_process_and_a_command_needs_shell() {
    let confined = ProcessAsk::Confined(abi::role::halo::Confined {
        name: "build".into(),
        requester: 1,
        workload: Vec::new(),
        read: Vec::new(),
        toolchains: Vec::new(),
        connect: None,
        cache_bound: None,
        packs: String::new(),
    });
    assert_eq!(process(&confined), Needs::AnyOf(&[Capability::Process]));
    let run = ProcessAsk::Run {
        argv: vec!["sh".into()],
    };
    assert_eq!(process(&run), Needs::AnyOf(&[Capability::Shell]));
    let start = ProcessAsk::Start {
        argv: vec!["sh".into()],
        background: true,
    };
    assert_eq!(process(&start), Needs::AnyOf(&[Capability::Shell]));
    let next = ProcessAsk::Next {
        id: 1,
        every_ms: None,
    };
    assert_eq!(
        process(&next),
        Needs::AnyOf(&[Capability::Process, Capability::Shell])
    );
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
fn every_placement_reads_its_placement_and_proves() {
    assert_eq!(needed(PLACEMENT, &[]).unwrap(), Needs::Every);
    assert_eq!(needed(PROVE, &[]).unwrap(), Needs::Every);
    assert_eq!(needed(HOLD, &[]).unwrap(), Needs::Every);
}

fn head(height: u64, since: u64) -> Option<Event> {
    Some(Event::Head { height, since })
}

#[tokio::test]
async fn a_held_placement_is_handed_no_head_and_the_next_covers_the_heights_between() {
    let handing = Handing::new(3);
    assert_eq!(handing.hand(5), head(5, 3));
    let holding = Holding::default();
    handing.held(&holding).await;
    handing.held(&holding).await;
    assert_eq!(handing.hand(6), None);
    assert_eq!(handing.hand(7), None);
    drop(holding);
    assert_eq!(handing.hand(8), head(8, 5));
}

#[tokio::test]
async fn a_second_run_holds_once_the_first_ended() {
    let handing = Handing::new(0);
    let first = Holding::default();
    handing.held(&first).await;
    let second = Holding::default();
    let mut waiting = Box::pin(handing.held(&second));
    assert!(futures::poll!(&mut waiting).is_pending());
    drop(first);
    waiting.await;
    assert!(second.lock().await.is_some());
}

#[test]
fn a_target_no_host_serves_is_refused_and_an_unread_ask_too() {
    let refused = needed("store", &[]).unwrap_err();
    assert_eq!(refused.reason, reason::UNSUPPORTED);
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
        sources: Vec::new(),
        verify: false,
    };
    let unreachable = Client::new("http://127.0.0.1:9");
    let light = LightNode::open(&workspace, &settings, &unreachable).unwrap();
    let rows = vec![Row {
        key: b"queue/assigned".to_vec(),
        value: b"row".to_vec(),
    }];
    let read = proven_rows(&light, "model", rows.clone(), u64::MAX).await;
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
