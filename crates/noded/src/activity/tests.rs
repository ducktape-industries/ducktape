use std::sync::atomic::Ordering;
use std::sync::mpsc;

use super::*;

fn record(height: u64, position: u32, signer: u8, account: Option<u64>, target: &str) -> Record {
    Record {
        height,
        position,
        signer: vec![signer, 0, signer],
        account,
        target: target.to_owned(),
        applied: position.is_multiple_of(2),
    }
}

fn block(height: u64, records: Vec<Record>) -> Block {
    Block {
        height,
        time: height * 1000,
        records,
        refused: Vec::new(),
        settles: false,
    }
}

fn chain() -> Vec<Block> {
    vec![
        block(
            1,
            vec![
                record(1, 0, 1, Some(1), "chat"),
                record(1, 1, 2, None, "chat"),
                record(1, 2, 1, Some(1), "chat"),
            ],
        ),
        block(
            2,
            vec![
                record(2, 0, 0, Some(2), "files"),
                record(2, 1, 1, Some(1), "files"),
            ],
        ),
        block(3, Vec::new()),
        block(4, vec![record(4, 5, 2, Some(1), "chat")]),
    ]
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
}

const LAG: Lag = Lag { from: 0, epoch: 2 };

fn opened<S>(dir: &Path, seed: S) -> Result<Index>
where
    S: FnOnce() -> Result<Seed> + Send + 'static,
{
    Index::open(dir, LAG, seed)
}

fn seed(height: u64, rows: Vec<Entry>) -> Seed {
    let page = move |scan: &Scan| {
        let most = scan.limit.unwrap() as usize;
        let rows = rows.iter().filter(|row| scan.admits(&row.key));
        Ok(rows.take(most).cloned().collect())
    };
    Seed {
        height,
        rows: Box::new(page),
    }
}

fn rows_of(index: &Index) -> Vec<Entry> {
    let rows = index.reads().db.iter(None, None, false).unwrap();
    rows.map(|row| {
        let (key, value) = row.unwrap();
        Entry { key, value }
    })
    .collect()
}

fn empty() -> Result<Seed> {
    Ok(seed(0, Vec::new()))
}

fn indexed_to(index: &Index, height: u64) -> Indexed {
    let there =
        |standing: &Standing| matches!(standing, Standing::Open(span) if span.height == height);
    let Standing::Open(span) = stood(index, there) else {
        unreachable!("waited for an open index")
    };
    span
}

fn stood(index: &Index, there: impl FnMut(&Standing) -> bool) -> Standing {
    let mut standing = index.reads().standing;
    let reached = runtime().block_on(standing.wait_for(there));
    reached.unwrap().clone()
}

fn fed(dir: &Path, blocks: Vec<Block>) -> Index {
    let index = opened(dir, empty).unwrap();
    let top = blocks.last().map_or(0, |block| block.height);
    for block in blocks {
        index.offer(block);
    }
    indexed_to(&index, top);
    index
}

fn asked(index: &Index, query: Query) -> std::result::Result<Reply, Refusal> {
    index.reads().read(query).unwrap()
}

fn queries(page: PageRequest) -> Vec<Query> {
    vec![
        Query::Acted {
            account: 1,
            page: page.clone(),
        },
        Query::Acted {
            account: 3,
            page: page.clone(),
        },
        Query::Used { page },
    ]
}

fn resumed_with(query: &Query, after: Option<Vec<u8>>) -> Query {
    let again = |page: &PageRequest| PageRequest {
        after: after.clone(),
        limit: page.limit,
    };
    match query {
        Query::Frames { page } => Query::Frames { page: again(page) },
        Query::Signed { key, page } => Query::Signed {
            key: key.clone(),
            page: again(page),
        },
        Query::Acted { account, page } => Query::Acted {
            account: *account,
            page: again(page),
        },
        Query::Used { page } => Query::Used { page: again(page) },
        Query::Indexed => Query::Indexed,
        Query::Refusal { .. } => query.clone(),
    }
}

fn next_of(reply: &Reply) -> Option<Vec<u8>> {
    match reply {
        Reply::Frames(page) => page.next.clone(),
        Reply::Used(page) => page.next.clone(),
        Reply::Indexed(_) | Reply::Refusal(_) => None,
    }
}

fn every_page(index: &Index, query: &Query) -> Vec<Reply> {
    let mut pages = Vec::new();
    let mut next = None;
    loop {
        let reply = asked(index, resumed_with(query, next)).unwrap();
        next = next_of(&reply);
        pages.push(reply);
        if next.is_none() {
            return pages;
        }
    }
}

fn frames_of(pages: Vec<Reply>, limit: Option<u64>) -> Vec<Frame> {
    let last = pages.len() - 1;
    let mut frames = Vec::new();
    for (at, page) in pages.into_iter().enumerate() {
        let Reply::Frames(page) = page else {
            panic!("Acted answers frames");
        };
        let short = limit.is_some_and(|limit| page.items.len() < limit as usize);
        assert!(!short || at == last, "only the last page is short");
        frames.extend(page.items);
    }
    frames
}

#[test]
fn an_accounts_frames_come_newest_first_a_page_at_a_time_and_the_counts_by_program() {
    let dir = tempfile::tempdir().unwrap();
    let index = fed(dir.path(), chain());
    let mut acted: Vec<Frame> = chain()
        .into_iter()
        .flat_map(|block| {
            let time = block.time;
            block.records.into_iter().map(move |record| (time, record))
        })
        .filter(|(_, record)| record.account == Some(1))
        .map(|(time, record)| Frame {
            height: record.height,
            position: record.position,
            time,
            signer: record.signer,
            target: record.target,
            applied: record.applied,
        })
        .collect();
    acted.reverse();
    for limit in [None, Some(1), Some(2), Some(3)] {
        let page = PageRequest { after: None, limit };
        let one = Query::Acted {
            account: 1,
            page: page.clone(),
        };
        assert_eq!(frames_of(every_page(&index, &one), limit), acted);
        let none = Query::Acted { account: 3, page };
        assert_eq!(frames_of(every_page(&index, &none), limit), []);
    }
    let Reply::Used(used) = asked(
        &index,
        Query::Used {
            page: PageRequest::default(),
        },
    )
    .unwrap() else {
        panic!("Used answers counts");
    };
    let counts: Vec<(u64, &str, u64)> = used
        .items
        .iter()
        .map(|used| (used.account, used.program.as_str(), used.frames))
        .collect();
    assert_eq!(counts, [(1, "chat", 3), (1, "files", 1), (2, "files", 1)]);
    assert_eq!(
        asked(&index, Query::Indexed),
        Ok(Reply::Indexed(Indexed { from: 1, height: 4 }))
    );
}

#[test]
fn a_cursor_stays_in_its_listing() {
    let dir = tempfile::tempdir().unwrap();
    let index = fed(dir.path(), chain());
    let first = asked(
        &index,
        Query::Acted {
            account: 1,
            page: PageRequest {
                after: None,
                limit: Some(1),
            },
        },
    )
    .unwrap();
    let elsewhere = Query::Used {
        page: PageRequest {
            after: next_of(&first),
            limit: None,
        },
    };
    assert_eq!(asked(&index, elsewhere).unwrap_err().reason, reason::STALE);
    let garbage = Query::Acted {
        account: 1,
        page: PageRequest {
            after: Some(vec![1]),
            limit: None,
        },
    };
    assert_eq!(
        asked(&index, garbage).unwrap_err().reason,
        reason::INVALID_INPUT
    );
}

#[test]
fn a_seeded_index_answers_as_the_one_it_was_seeded_from_and_goes_on_alike() {
    let root = tempfile::tempdir().unwrap();
    let fed_one = fed(&root.path().join("fed"), chain());
    let rows = rows_of(&fed_one);
    let seeded_one = opened(&root.path().join("seeded"), move || Ok(seed(4, rows))).unwrap();
    indexed_to(&seeded_one, 4);
    let fifth = || {
        block(
            5,
            vec![
                record(5, 0, 1, Some(1), "chat"),
                record(5, 1, 3, Some(3), "board"),
            ],
        )
    };
    for index in [&fed_one, &seeded_one] {
        index.offer(fifth());
        indexed_to(index, 5);
    }
    for limit in [None, Some(2)] {
        for query in queries(PageRequest { after: None, limit }) {
            assert_eq!(
                every_page(&fed_one, &query),
                every_page(&seeded_one, &query),
                "{query:?}"
            );
        }
    }
    assert_eq!(
        asked(&seeded_one, Query::Indexed),
        Ok(Reply::Indexed(Indexed { from: 1, height: 5 }))
    );
}

#[test]
fn a_seed_is_taken_a_page_and_a_batch_at_a_time_however_much_it_holds() {
    let root = tempfile::tempdir().unwrap();
    let frames = 2 * MOST_LISTED + 1;
    let records = (0..frames).map(|position| record(1, position, 1, Some(1), "chat"));
    let whole = rows_of(&fed(
        &root.path().join("fed"),
        vec![block(1, records.collect())],
    ));
    let sizes = whole.iter().map(|row| row.key.len() + row.value.len());
    let largest_row = sizes.max().unwrap();
    let bound = 1 << 10;
    let (db, _) = spanned(&root.path().join("seeded")).unwrap();
    let seeded = seeded(&db, seed(1, whole.clone()), bound, || false)
        .unwrap()
        .unwrap();
    assert_eq!(seeded.span, Indexed { from: 1, height: 1 });
    assert_eq!(seeded.rows, u64::from(frames) + 1);
    assert!(
        seeded.largest_batch < bound + largest_row,
        "{}",
        seeded.largest_batch
    );
    let taken = db.iter(None, None, false).unwrap().map(|row| {
        let (key, value) = row.unwrap();
        Entry { key, value }
    });
    assert_eq!(taken.collect::<Vec<_>>(), whole);
}

#[test]
fn a_seeding_cut_between_batches_is_taken_again_and_leaves_no_row_behind() {
    let root = tempfile::tempdir().unwrap();
    let mut longer = chain();
    longer.push(block(5, vec![record(5, 0, 1, Some(7), "chat")]));
    let gone = rows_of(&fed(&root.path().join("gone"), longer));
    let dir = root.path().join("seeded");
    let (db, _) = spanned(&dir).unwrap();
    let whole = seed(5, gone);
    let cut = Seed {
        height: whole.height,
        rows: Box::new(move |scan| {
            if scan.lo.starts_with(USED) {
                return Err(Error::Corrupt("the seed was cut".to_owned()));
            }
            (whole.rows)(scan)
        }),
    };
    assert!(seeded(&db, cut, 1, || false).is_err());
    assert!(db.iter(None, None, false).unwrap().next().is_some());
    db.flush().unwrap();
    drop(db);
    let whole = rows_of(&fed(&root.path().join("whole"), chain()));
    let taken = whole.clone();
    let index = opened(&dir, move || Ok(seed(4, taken))).unwrap();
    assert_eq!(indexed_to(&index, 4), Indexed { from: 1, height: 4 });
    assert_eq!(rows_of(&index), whole);
}

#[test]
fn a_seeding_stops_at_its_next_page_once_its_node_closes_and_leaves_no_span() {
    let root = tempfile::tempdir().unwrap();
    let whole = rows_of(&fed(&root.path().join("whole"), chain()));
    let (db, _) = spanned(&root.path().join("seeded")).unwrap();
    let pages = std::cell::Cell::new(0);
    let closes_after_a_page = || pages.replace(pages.get() + 1) > 0;
    let cut = seeded(&db, seed(4, whole), 1, closes_after_a_page).unwrap();
    assert!(cut.is_none());
    assert!(db.iter(None, None, false).unwrap().next().is_some());
    assert_eq!(span_at(&db, &db.snapshot()).unwrap(), None);
}

#[test]
fn an_index_seeded_with_no_rows_holds_history_from_the_next_block() {
    let dir = tempfile::tempdir().unwrap();
    let index = opened(dir.path(), || Ok(seed(9, Vec::new()))).unwrap();
    assert_eq!(
        indexed_to(&index, 9),
        Indexed {
            from: 10,
            height: 9
        }
    );
}

#[test]
fn a_block_indexed_already_is_skipped_and_a_missed_one_moves_the_history_on() {
    let dir = tempfile::tempdir().unwrap();
    let index = fed(dir.path(), chain());
    index.offer(block(2, vec![record(2, 0, 0, Some(2), "files")]));
    index.offer(block(7, vec![record(7, 0, 0, Some(2), "files")]));
    assert_eq!(indexed_to(&index, 7), Indexed { from: 7, height: 7 });
    let Reply::Used(used) = asked(
        &index,
        Query::Used {
            page: PageRequest::default(),
        },
    )
    .unwrap() else {
        panic!("Used answers counts");
    };
    let files = used
        .items
        .iter()
        .find(|used| used.account == 2)
        .map(|used| used.frames);
    assert_eq!(files, Some(2), "block 2 counted once, block 7 once");
}

#[test]
fn a_stalled_index_takes_every_block_without_holding_its_feeder() {
    let dir = tempfile::tempdir().unwrap();
    let (release, stalled) = mpsc::channel::<()>();
    let index = opened(dir.path(), move || {
        stalled.recv().unwrap();
        empty()
    })
    .unwrap();
    for block in chain() {
        index.offer(block);
    }
    assert_eq!(index.standing(), Standing::Opening);
    assert!(
        index.lagging.load(Ordering::Relaxed),
        "four blocks behind is past an epoch of two"
    );
    assert_eq!(
        asked(&index, Query::Indexed).unwrap_err().reason,
        reason::NOT_YET
    );
    release.send(()).unwrap();
    assert_eq!(indexed_to(&index, 4), Indexed { from: 1, height: 4 });
    index.offer(block(5, Vec::new()));
    assert!(
        !index.lagging.load(Ordering::Relaxed),
        "an index that caught up is no longer behind"
    );
}

#[test]
fn an_index_that_did_not_open_says_why_and_never_to_ask_again() {
    let dir = tempfile::tempdir().unwrap();
    let unseeded = || Err(Error::Corrupt("a seed row does not decode".to_owned()));
    let index = opened(dir.path(), unseeded).unwrap();
    let failed = |standing: &Standing| matches!(standing, Standing::Failed(_));
    let Standing::Failed(why) = stood(&index, failed) else {
        unreachable!("waited for a failed index")
    };
    assert!(why.contains("a seed row does not decode"), "{why}");
    let refusal_of = Query::Refusal {
        height: 1,
        position: 0,
    };
    for query in [Query::Indexed, refusal_of] {
        let refusal = asked(&index, query).unwrap_err();
        assert_eq!(refusal.reason, reason::CORRUPT);
        assert!(refusal.sentence.contains(&why), "{}", refusal.sentence);
    }
    for block in chain() {
        index.offer(block);
    }
    assert!(
        !index.lagging.load(Ordering::Relaxed),
        "an index that is gone is not behind"
    );
    runtime().block_on(index.close());
}

#[test]
fn an_index_pacing_an_epoch_behind_logs_its_lag_once_until_it_catches_up() {
    let epoch = 2;
    let lags = [1, 3, 2, 3, 2, 3, 2, 1, 2, 3, 0, 3];
    let mut behind = false;
    let mut logged = Vec::new();
    for (at, lag) in lags.into_iter().enumerate() {
        let step = lagged(behind, lag, epoch);
        behind = step.behind;
        if step.logs {
            logged.push(at);
        }
    }
    assert_eq!(
        logged,
        [1, 9, 11],
        "once each time it falls behind, never while pacing an epoch back"
    );
}

#[test]
fn a_closed_index_reopens_where_it_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let index = fed(dir.path(), chain());
    runtime().block_on(index.close());
    drop(index);
    let reopened = opened(dir.path(), || {
        panic!("an index that holds a height is not seeded")
    })
    .unwrap();
    assert_eq!(reopened.held_through_at_open(), Some(4));
    assert_eq!(indexed_to(&reopened, 4), Indexed { from: 1, height: 4 });
}

#[test]
fn an_index_that_begins_from_a_seed_held_no_block() {
    let dir = tempfile::tempdir().unwrap();
    let index = opened(dir.path(), empty).unwrap();
    assert_eq!(index.held_through_at_open(), None);
}

#[test]
fn an_accounts_refused_frame_keeps_why_and_an_applied_one_keeps_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let records = vec![
        record(1, 0, 1, Some(1), "chat"),
        record(1, 1, 1, Some(1), "chat"),
        record(1, 3, 2, None, "chat"),
    ];
    let refusal = Refusal::new(reason::UNAUTHORIZED, "not yours");
    let receipt = |outcome| Receipt {
        program: "chat".into(),
        outcome,
        events: Vec::new(),
        nested: Vec::new(),
    };
    let receipts = [
        receipt(Outcome::Applied { output: Vec::new() }),
        receipt(Outcome::Rejected(refusal.clone())),
        receipt(Outcome::Applied { output: Vec::new() }),
        receipt(Outcome::Rejected(refusal.clone())),
    ];
    let refused = refused(&records, &receipts);
    assert_eq!(refused, [(1, refusal.clone())], "of no account, nothing");
    let index = fed(
        dir.path(),
        vec![Block {
            height: 1,
            time: 1000,
            records,
            refused,
            settles: true,
        }],
    );
    let why = |position| {
        asked(
            &index,
            Query::Refusal {
                height: 1,
                position,
            },
        )
    };
    assert_eq!(why(1), Ok(Reply::Refusal(Some(refusal))));
    assert_eq!(why(0), Ok(Reply::Refusal(None)));
    assert_eq!(why(9), Ok(Reply::Refusal(None)));
}

fn rows_under(index: &Index, prefix: &[u8]) -> usize {
    let reads = index.reads();
    let end = abi::prefix_end(prefix);
    reads
        .db
        .iter(Some(prefix), end.as_deref(), false)
        .unwrap()
        .count()
}

#[test]
fn a_block_keeps_no_frame_network_wide_or_by_signing_key_and_both_listings_name_the_blocks_route() {
    let dir = tempfile::tempdir().unwrap();
    let index = fed(dir.path(), chain());
    assert_eq!(rows_under(&index, FRAMES), 0);
    assert_eq!(rows_under(&index, SIGNED), 0);
    let unkept = [
        Query::Frames {
            page: PageRequest::default(),
        },
        Query::Signed {
            key: vec![1, 0, 1],
            page: PageRequest::default(),
        },
    ];
    for query in unkept {
        let refused = asked(&index, query).unwrap_err();
        assert_eq!(refused.reason, reason::UNSUPPORTED, "{refused:?}");
        assert!(refused.sentence.contains("/v1/blocks"), "{refused:?}");
    }
}

#[test]
fn rows_an_earlier_release_kept_are_listed_and_name_their_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let index = fed(dir.path(), vec![block(1, Vec::new())]);
    runtime().block_on(index.close());
    drop(index);
    let acted = [
        [1, 0, 0, 0, 0, 0, 0, 0].as_slice(),
        &[3, 0, 0, 0],
        &[232, 3, 0, 0, 0, 0, 0, 0],
        &[2, 0, 0, 0, 5, 6],
        &[4, 0, 0, 0],
        b"chat",
        &[0],
    ];
    let refused = [[5, 0, 0, 0].as_slice(), b"stale", &[3, 0, 0, 0], b"old"];
    let at = newest(1, 3);
    let options = Options {
        wasm_enabled: false,
        max_key_size: usize::MAX,
        max_value_size: usize::MAX,
        max_txn_write_bytes: usize::MAX,
        ..Options::default()
    };
    let db = fluent31::Db::open(dir.path(), options).unwrap();
    db.put([ACTED, &7u64.to_be_bytes(), &at].concat(), acted.concat())
        .unwrap();
    db.put([REFUSED, &at].concat(), refused.concat()).unwrap();
    db.flush().unwrap();
    drop(db);
    let index = opened(dir.path(), empty).unwrap();
    indexed_to(&index, 1);
    let page = PageRequest {
        after: None,
        limit: None,
    };
    let Ok(Reply::Frames(listed)) = asked(&index, Query::Acted { account: 7, page }) else {
        panic!("the rows are listed");
    };
    let frame = Frame {
        height: 1,
        position: 3,
        time: 1000,
        signer: vec![5, 6],
        target: "chat".into(),
        applied: false,
    };
    assert_eq!(listed.items, [frame]);
    let why = Query::Refusal {
        height: 1,
        position: 3,
    };
    let refusal = Refusal::new("stale", "old");
    assert_eq!(asked(&index, why), Ok(Reply::Refusal(Some(refusal))));
}

#[test]
fn an_index_opened_over_frames_kept_network_wide_and_by_signing_key_lets_them_go_and_answers_acted()
{
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = spanned(dir.path()).unwrap();
    for block in chain() {
        let span = Indexed {
            from: 1,
            height: block.height,
        };
        written(&db, &block, span).unwrap();
        let mut batch = WriteBatch::new();
        for record in &block.records {
            let frame = Frame {
                height: record.height,
                position: record.position,
                time: block.time,
                signer: record.signer.clone(),
                target: record.target.clone(),
                applied: record.applied,
            };
            let at = newest(frame.height, frame.position);
            batch.put(
                [SIGNED, &escaped(&frame.signer), &at].concat(),
                abi::encode(&frame),
            );
            batch.put([FRAMES, &at].concat(), abi::encode(&frame));
        }
        db.write(batch).unwrap();
    }
    db.flush().unwrap();
    drop(db);
    let index = opened(dir.path(), || {
        panic!("an index that holds a height is not seeded")
    })
    .unwrap();
    index.offer(block(5, vec![record(5, 0, 1, Some(1), "chat")]));
    indexed_to(&index, 5);
    assert_eq!(rows_under(&index, FRAMES), 0);
    assert_eq!(rows_under(&index, SIGNED), 0);
    let acted = Query::Acted {
        account: 1,
        page: PageRequest::default(),
    };
    let Reply::Frames(acted) = asked(&index, acted).unwrap() else {
        panic!("Acted answers frames");
    };
    let places: Vec<(u64, u32)> = acted
        .items
        .iter()
        .map(|frame| (frame.height, frame.position))
        .collect();
    assert_eq!(places, [(5, 0), (4, 5), (2, 1), (1, 2), (1, 0)]);
}

#[test]
fn a_page_holds_at_most_the_rows_a_list_answers_whatever_it_asks() {
    let dir = tempfile::tempdir().unwrap();
    let frames = 0..=MOST_LISTED;
    let records = frames.map(|position| record(1, position, 1, Some(1), "chat"));
    let index = fed(dir.path(), vec![block(1, records.collect())]);
    for limit in [None, Some(u64::MAX)] {
        let page = PageRequest { after: None, limit };
        let first = asked(&index, Query::Acted { account: 1, page }).unwrap();
        let Reply::Frames(listed) = &first else {
            panic!("an account's frames answer as such");
        };
        assert_eq!(listed.items.len(), MOST_LISTED as usize);
        assert!(next_of(&first).is_some());
    }
}
