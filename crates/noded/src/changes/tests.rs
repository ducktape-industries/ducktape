use std::collections::{BTreeMap, BTreeSet};

use futures::{FutureExt as _, StreamExt as _};

use super::*;

type E = node::Steady<commonware_runtime::tokio::Context>;

fn network() -> Network {
    Network { epoch_length: 4 }
}

fn head(height: u64) -> Head {
    Head {
        height,
        id: [height as u8; 32],
        time: 1_000 * height,
    }
}

/// What a block changed that left no row as it was.
fn every_row(writes: &Writes) -> host::Written {
    let programs = writes.programs.iter();
    programs
        .map(|(program, slots)| (program.clone(), slots.keys().cloned().collect()))
        .collect()
}

fn wrote(height: u64, program: Option<&str>) -> Wrote<E> {
    let mut writes = Writes::default();
    if let Some(program) = program {
        let slots = BTreeMap::from([(b"key".to_vec(), Some(b"value".to_vec()))]);
        writes.programs.insert(program.to_owned(), slots);
    }
    Wrote {
        head: head(height),
        root: abi::Root([0; 32]),
        changed: Arc::new(every_row(&writes)),
        writes: Arc::new(writes),
        places: Arc::default(),
        view: None,
    }
}

fn step(fanout: &mut Fanout<E>) {
    while let Some(event) = fanout.inbox.waiting() {
        match event {
            Event::Subscribe(subscriber) => subscribed(fanout, subscriber),
            Event::Wrote(wrote) => written(fanout, wrote),
            Event::Take(take) => taken(fanout, take),
            Event::HangUp(_) | Event::Unasked => Flow::Closed,
            Event::Opened(head, confirmed) => opened(fanout, head, confirmed),
            Event::Cut(head, confirmed, reply) => cut_every(fanout, head, confirmed, reply),
            Event::Shown(shown) => showed(fanout, shown),
        };
    }
}

fn heard(subscription: &mut Subscription) -> Vec<String> {
    let mut words = Vec::new();
    while let Some(Some(word)) = subscription.changes.next().now_or_never() {
        words.push(match word {
            Published::Head(head) => {
                assert_eq!(head, self::head(head.height), "a head as the block had it");
                format!("head {}", head.height)
            }
            Published::Change(change) => {
                let keys = change.writes.iter().all(|(_, value)| value.is_none());
                format!("change {} keys {keys}", change.height)
            }
            Published::Ping(height) => format!("ping {height}"),
        });
    }
    words
}

#[test]
fn a_heads_socket_on_a_node_that_applied_nothing_since_it_started_opens_on_its_tip() {
    let (changes, mut fanout) = Changes::<E>::new(network());
    changes.opened(head(7), None);
    let mut heads = changes.subscribe(Follows::Heads);
    step(&mut fanout);
    assert_eq!(heard(&mut heads), ["head 7"]);
    changes.wrote(wrote(8, None));
    changes.opened(head(7), None);
    let mut later = changes.subscribe(Follows::Heads);
    step(&mut fanout);
    assert_eq!(heard(&mut heads), ["head 8"]);
    assert_eq!(heard(&mut later), ["head 8"]);
}

#[test]
fn a_heads_socket_opens_on_the_newest_head_and_hears_every_block_after() {
    let (changes, mut fanout) = Changes::<E>::new(network());
    changes.wrote(wrote(1, None));
    step(&mut fanout);
    let mut heads = changes.subscribe(Follows::Heads);
    step(&mut fanout);
    for height in 2..=4 {
        changes.wrote(wrote(height, Some("chat")));
    }
    step(&mut fanout);
    assert_eq!(
        heard(&mut heads),
        ["head 1", "head 2", "head 3", "ping 3", "head 4"]
    );
}

#[test]
fn a_program_socket_hears_its_writes_and_a_ping_for_each_other_block() {
    let (changes, mut fanout) = Changes::<E>::new(network());
    let program = |keys| Follows::Program {
        program: "chat".to_owned(),
        keys,
    };
    let (mut keys, mut values) = (
        changes.subscribe(program(true)),
        changes.subscribe(program(false)),
    );
    let mut heads = changes.subscribe(Follows::Heads);
    step(&mut fanout);
    changes.wrote(wrote(1, Some("chat")));
    changes.wrote(wrote(2, None));
    changes.wrote(wrote(3, Some("chat")));
    step(&mut fanout);
    assert_eq!(
        heard(&mut keys),
        [
            "change 1 keys true",
            "ping 2",
            "change 3 keys true",
            "ping 3"
        ]
    );
    assert_eq!(
        heard(&mut values),
        [
            "change 1 keys false",
            "ping 2",
            "change 3 keys false",
            "ping 3"
        ]
    );
    assert_eq!(heard(&mut heads), ["head 1", "head 2", "head 3", "ping 3"]);
}

#[test]
fn a_program_socket_hears_its_place_under_its_new_id_and_the_old_id_hears_pings() {
    let (changes, mut fanout) = Changes::<E>::new(network());
    let program = |program: &str| Follows::Program {
        program: program.to_owned(),
        keys: false,
    };
    let (mut renamed, mut old) = (
        changes.subscribe(program("owner/chat")),
        changes.subscribe(program("chat")),
    );
    step(&mut fanout);
    let places = host::Places::new(BTreeMap::from([(
        "owner/chat".to_owned(),
        "chat".to_owned(),
    )]));
    changes.wrote(Wrote {
        places: Arc::new(places),
        ..wrote(1, Some("chat"))
    });
    step(&mut fanout);
    assert_eq!(heard(&mut renamed), ["change 1 keys false"]);
    assert_eq!(heard(&mut old), ["ping 1"]);
}

#[test]
fn a_socket_still_writing_a_block_from_before_the_last_close_is_cut_and_one_writing_a_newer_stays()
{
    let (changes, mut fanout) = Changes::<E>::new(network());
    let mut stalled = changes.subscribe(Follows::Heads);
    let mut slow = changes.subscribe(Follows::Heads);
    let mut drained = changes.subscribe(Follows::Heads);
    step(&mut fanout);
    for height in 1..=3 {
        changes.wrote(wrote(height, None));
    }
    step(&mut fanout);
    stalled.writing.begin_queued(2);
    slow.writing.begin_queued(3);
    for height in 4..=7 {
        changes.wrote(wrote(height, None));
    }
    step(&mut fanout);
    assert_eq!(heard(&mut slow).last().map(String::as_str), Some("ping 7"));
    assert_eq!(
        heard(&mut drained).last().map(String::as_str),
        Some("ping 7")
    );
    assert_eq!(
        heard(&mut stalled).last().map(String::as_str),
        Some("head 6")
    );
    assert!(
        matches!(stalled.changes.next().now_or_never(), Some(None)),
        "the stalled socket was cut"
    );
}

#[test]
fn a_session_is_owed_the_newest_head_alone_and_opens_on_the_nodes() {
    let (changes, mut fanout) = Changes::<E>::new(network());
    changes.opened(head(1), None);
    let mut newest = changes.newest_on(Arc::default());
    step(&mut fanout);
    let mut owed = || {
        let moved = newest.head.has_changed().unwrap();
        moved.then(|| newest.head.borrow_and_update().unwrap().height)
    };
    assert_eq!(owed(), Some(1));
    for height in 2..=9 {
        changes.wrote(wrote(height, None));
    }
    step(&mut fanout);
    assert_eq!((owed(), owed()), (Some(9), None));
}

#[test]
fn a_session_is_cut_for_one_message_begun_before_the_last_close_and_never_for_many() {
    let (changes, mut fanout) = Changes::<E>::new(network());
    let session = || {
        let writing = Arc::<Writing>::default();
        (writing.clone(), changes.newest_on(writing))
    };
    let (stalled, mut stalled_seat) = session();
    let (slow, mut slow_seat) = session();
    let (steady, mut steady_seat) = session();
    for height in 1..=7 {
        steady.end();
        steady.begin();
        if height == 3 {
            stalled.begin();
        }
        if height == 4 {
            slow.begin();
        }
        changes.wrote(wrote(height, None));
        step(&mut fanout);
    }
    assert!((&mut stalled_seat.cut).now_or_never().is_some());
    assert!((&mut slow_seat.cut).now_or_never().is_none());
    for height in 8..=40 {
        steady.end();
        steady.begin();
        changes.wrote(wrote(height, None));
        step(&mut fanout);
    }
    assert!((&mut slow_seat.cut).now_or_never().is_some());
    assert!((&mut steady_seat.cut).now_or_never().is_none());
}

fn wrote_keys(height: u64, writes: &[(&str, &str)]) -> Wrote<E> {
    let mut programs: BTreeMap<String, BTreeMap<Vec<u8>, Option<Vec<u8>>>> = BTreeMap::new();
    for (program, key) in writes {
        let value = Some(height.to_le_bytes().to_vec());
        programs
            .entry(program.to_string())
            .or_default()
            .insert(key.as_bytes().to_vec(), value);
    }
    let writes = Writes {
        programs,
        local: Default::default(),
    };
    Wrote {
        head: head(height),
        root: abi::Root([0; 32]),
        changed: Arc::new(every_row(&writes)),
        writes: Arc::new(writes),
        places: Arc::default(),
        view: None,
    }
}

#[test]
fn a_watch_socket_that_pulls_late_gets_every_block_since_merged_into_one_then_waits_for_the_next() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let network = Network {
        epoch_length: 1_000,
    };
    let (changes, fanout) = Changes::<E>::new(network);
    runtime.spawn(fan(fanout));
    runtime.block_on(async {
        let pull = changes.pull_on(Arc::default(), "probe".into(), false, Watched::Confirmed);
        changes.wrote(wrote_keys(1, &[("probe", "a"), ("other", "x")]));
        changes.wrote(wrote_keys(2, &[("probe", "a"), ("probe", "b")]));
        let first = pull.next();
        let second = pull.next();
        changes.wrote(wrote_keys(3, &[("other", "y")]));
        changes.hang_up().await;
        let merged = first
            .await
            .expect("a pull with blocks waiting is answered at once");
        assert_eq!(merged.height, 2);
        let newest = Some(2u64.to_le_bytes().to_vec());
        let writes = BTreeMap::from([(b"a".to_vec(), newest.clone()), (b"b".to_vec(), newest)]);
        assert_eq!(merged.writes, writes);
        let written = host::Written::from([
            ("other".to_owned(), BTreeSet::from([b"x".to_vec()])),
            (
                "probe".to_owned(),
                BTreeSet::from([b"a".to_vec(), b"b".to_vec()]),
            ),
        ]);
        assert_eq!(merged.written, written);
        let merged = second
            .await
            .expect("a pull with no block waiting is answered by the next one");
        assert_eq!(merged.height, 3);
        assert!(merged.writes.is_empty());
    });
}

#[test]
fn a_row_written_as_it_was_is_told_and_moves_no_standing_query() {
    let (changes, mut fanout) = Changes::<E>::new(network());
    let pull = changes.pull_on(Arc::default(), "probe".into(), false, Watched::Confirmed);
    let nothing_moved = host::Written::from([("probe".to_owned(), BTreeSet::new())]);
    changes.wrote(Wrote {
        changed: Arc::new(nothing_moved.clone()),
        ..wrote_keys(1, &[("probe", "as it was")])
    });
    step(&mut fanout);
    let mut merged = pull.next();
    step(&mut fanout);
    let merged = (&mut merged).now_or_never().unwrap().unwrap();
    assert!(merged.writes.contains_key(b"as it was".as_slice()));
    assert_eq!(merged.written, nothing_moved);
    let mut read_a_row = host::ReadSet::default();
    read_a_row.point("probe", b"as it was");
    assert!(!read_a_row.touched(&merged.written));
    let mut read_the_root = host::ReadSet::default();
    read_the_root.whole("probe");
    assert!(read_the_root.touched(&merged.written));
}

#[test]
fn what_a_socket_did_not_take_is_counted_for_its_connection_until_it_does() {
    let (changes, mut fanout) = Changes::<E>::new(network());
    let connections = Arc::new(connections::Connections::default());
    let held = connections.open(0);
    let changes = changes.over(Some(&held));
    let written = Follows::Program {
        program: "probe".to_owned(),
        keys: false,
    };
    let mut queued = changes.subscribe(written);
    step(&mut fanout);
    let (quiet, _) = connections.held();
    let long = "k".repeat(1_000);
    for height in 1..=3 {
        changes.wrote(wrote_keys(height, &[("probe", &long)]));
    }
    step(&mut fanout);
    assert!(connections.held().0 >= quiet + 3 * 1_000);
    heard(&mut queued);
    assert_eq!(connections.held().0, quiet);

    let pull = changes.pull_on(Arc::default(), "probe".into(), false, Watched::Confirmed);
    changes.wrote(wrote_keys(5, &[("probe", &long)]));
    changes.wrote(wrote_keys(6, &[("probe", &long), ("other", &long)]));
    step(&mut fanout);
    heard(&mut queued);
    let merged_writes_and_two_keys_moved = 3 * 1_000;
    assert!(connections.held().0 >= quiet + merged_writes_and_two_keys_moved);
    let taking = pull.next();
    step(&mut fanout);
    let merged = taking.now_or_never().unwrap().unwrap();
    assert!(connections.held().0 >= quiet + merged_writes_and_two_keys_moved);
    drop(merged);
    assert_eq!(connections.held().0, quiet);
}

#[test]
fn a_cut_ends_every_socket_and_the_fanout_goes_on_for_the_next() {
    let (changes, mut fanout) = Changes::<E>::new(network());
    let mut heads = changes.subscribe(Follows::Heads);
    let mut program = changes.subscribe(Follows::Program {
        program: "probe".into(),
        keys: false,
    });
    changes.wrote(wrote(8, None));
    step(&mut fanout);
    assert_eq!(heard(&mut heads), ["head 8"]);
    assert_eq!(heard(&mut program), ["ping 8"]);
    let cutting = changes.cut(Some(head(12)), None);
    futures::pin_mut!(cutting);
    assert!(cutting.as_mut().now_or_never().is_none());
    step(&mut fanout);
    assert_eq!(cutting.now_or_never(), Some(()));
    assert_eq!((&mut heads.cut).now_or_never(), Some(Ok(())));
    assert_eq!((&mut program.cut).now_or_never(), Some(Ok(())));
    assert!(heard(&mut heads).is_empty());
    assert!(heard(&mut program).is_empty());
    let mut later = changes.subscribe(Follows::Heads);
    step(&mut fanout);
    assert_eq!(
        heard(&mut later),
        ["head 12"],
        "a socket after the cut opens on the cut's head"
    );
    changes.wrote(wrote(13, None));
    step(&mut fanout);
    assert_eq!(heard(&mut later), ["head 13"]);
    let unheaded = changes.cut(None, None);
    futures::pin_mut!(unheaded);
    assert!(unheaded.as_mut().now_or_never().is_none());
    step(&mut fanout);
    assert_eq!(unheaded.now_or_never(), Some(()));
    let mut last = changes.subscribe(Follows::Heads);
    step(&mut fanout);
    assert!(
        heard(&mut last).is_empty(),
        "a cut with no head leaves no stale one to greet with"
    );
}

#[test]
fn a_confirmed_watch_opens_at_once_on_the_view_the_node_started_on_and_merges_each_block_after() {
    crate::view::tests::founded(|founded| async move {
        let (changes, mut fanout) = Changes::<E>::new(network());
        let started = founded.first.tip().height;
        changes.opened(head(started), Some(founded.first.clone()));
        let confirmed = changes.pull_on(Arc::default(), "probe".into(), false, Watched::Confirmed);
        let flushed = changes.pull_on(Arc::default(), "probe".into(), false, Watched::Flushed);
        let opening = confirmed.next();
        let mut unflushed = flushed.next();
        step(&mut fanout);
        let merged = opening
            .now_or_never()
            .expect("a confirmed watch is answered with no block applied")
            .unwrap();
        assert_eq!(merged.height, started);
        let on_the_started_view = matches!(
            &merged.reading,
            Some(Reading::Confirmed(view)) if Arc::ptr_eq(view, &founded.first)
        );
        assert!(on_the_started_view, "read at the view the node started on");
        assert!(merged.writes.is_empty());
        let flushed_waits = (&mut unflushed).now_or_never().is_none();
        assert!(flushed_waits, "a flushed watch waits for the pool");
        let after = founded.next.tip().height;
        let next = confirmed.next();
        changes.wrote(Wrote {
            view: Some(founded.next.clone()),
            ..wrote_keys(after, &[("probe", "a")])
        });
        step(&mut fanout);
        let merged = next
            .now_or_never()
            .expect("the next block answers")
            .unwrap();
        assert_eq!(merged.height, after);
        let written = Some(after.to_le_bytes().to_vec());
        assert_eq!(merged.writes, BTreeMap::from([(b"a".to_vec(), written)]));
    });
}

#[test]
fn a_watch_waits_where_no_view_is_pinned_at_the_head_and_opens_at_once_after_a_cut() {
    crate::view::tests::founded(|founded| async move {
        let (changes, mut fanout) = Changes::<E>::new(network());
        changes.wrote(wrote(founded.first.tip().height, None));
        let unpinned = changes.pull_on(Arc::default(), "probe".into(), false, Watched::Confirmed);
        let mut waiting = unpinned.next();
        step(&mut fanout);
        let unanswered = (&mut waiting).now_or_never().is_none();
        assert!(
            unanswered,
            "no view is pinned at the head, so the watch waits"
        );
        let readopted = founded.next.tip().height;
        let cutting = changes.cut(Some(head(readopted)), Some(founded.next.clone()));
        futures::pin_mut!(cutting);
        assert!(cutting.as_mut().now_or_never().is_none());
        step(&mut fanout);
        assert_eq!(cutting.now_or_never(), Some(()));
        let reseated = changes.pull_on(Arc::default(), "probe".into(), false, Watched::Confirmed);
        let opening = reseated.next();
        step(&mut fanout);
        let merged = opening
            .now_or_never()
            .expect("a watch after the cut opens on the cut's view")
            .unwrap();
        assert_eq!(merged.height, readopted);
    });
}
