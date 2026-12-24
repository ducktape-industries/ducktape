//! A row as one program's log held it at a recorded size: the latest write of its key there, or a
//! given write (or one starting with given bytes) however later the key moved on, each proven
//! under that size's root; a delete or no write reads as absent, a size the log no longer holds as
//! unheld, and a page budget that runs out names where to go on.
use std::collections::BTreeMap;
use std::num::{NonZeroU64, NonZeroUsize};

use abi::Root;
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use state::{Commitment, Log, OpProof, RowAt, Rows, Slot, Storage, Store, Writes};

const KEY: &[u8] = b"sender/1";
const FIRST: &[u8] = b"first";
const SECOND: &[u8] = b"second";

async fn indexed(
    context: deterministic::Context,
    storage: &Storage,
    name: &str,
) -> Commitment<deterministic::Context> {
    let rows = Rows::of(storage, name);
    let (commitment, _) = Commitment::reopen(context, name, rows).await.unwrap();
    commitment
}

fn one(value: Option<&[u8]>) -> BTreeMap<Vec<u8>, Slot> {
    BTreeMap::from([(KEY.to_vec(), value.map(<[u8]>::to_vec))])
}

fn filler(height: u64) -> BTreeMap<Vec<u8>, Slot> {
    (0..64u64)
        .map(|key| {
            let name = format!("filler/{height}/{key}").into_bytes();
            (name, Some(b"x".to_vec()))
        })
        .collect()
}

fn holds(root: &Root, proven: &OpProof, key: &[u8], value: &[u8]) -> bool {
    state_proof::holds(&root.0, proven.location, &proven.proof, key, value)
}

fn written(read: RowAt, root: Root, value: &[u8]) {
    let RowAt::Written { value: read, proof } = read else {
        panic!("the row reads as {read:?}");
    };
    assert_eq!(read, value);
    assert!(holds(&root, &proof, KEY, value));
}

#[test]
fn the_latest_write_at_each_recorded_size_is_proven_under_that_sizes_root() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut commitment = indexed(context.child("egress"), &storage, "rows").await;
        commitment.apply(1, &one(Some(FIRST))).await.unwrap();
        let (first, first_root) = (commitment.log().size(), commitment.root().unwrap());
        commitment.apply(2, &one(Some(SECOND))).await.unwrap();
        let (second, second_root) = (commitment.log().size(), commitment.root().unwrap());
        commitment.apply(3, &one(None)).await.unwrap();
        let (third, third_root) = (commitment.log().size(), commitment.root().unwrap());
        let log = commitment.log();

        let at_first = log.row_at(first, KEY, None, None, None).await.unwrap();
        written(at_first, first_root, FIRST);
        let at_second = log.row_at(second, KEY, None, None, None).await.unwrap();
        written(at_second, second_root, SECOND);
        let at_third = log.row_at(third, KEY, None, None, None).await.unwrap();
        assert_eq!(at_third, RowAt::Absent);
        let given = log
            .row_at(third, KEY, Some(FIRST), None, None)
            .await
            .unwrap();
        written(given, third_root, FIRST);
        let never = log
            .row_at(third, KEY, Some(b"never"), None, None)
            .await
            .unwrap();
        assert_eq!(never, RowAt::Absent);
        let elsewhere = log
            .row_at(third, b"sender/2", None, None, None)
            .await
            .unwrap();
        assert_eq!(elsewhere, RowAt::Absent);
        let started = log
            .row_starting(third, KEY, b"fir", None, None)
            .await
            .unwrap();
        written(started, third_root, FIRST);
        let whole = log
            .row_starting(third, KEY, SECOND, None, None)
            .await
            .unwrap();
        written(whole, third_root, SECOND);
        let unstarted = log
            .row_starting(third, KEY, b"firsts", None, None)
            .await
            .unwrap();
        assert_eq!(unstarted, RowAt::Absent);
    });
}

#[test]
fn a_proof_of_one_value_does_not_hold_another_or_under_another_root() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut commitment = indexed(context.child("egress"), &storage, "rows").await;
        commitment.apply(1, &one(Some(FIRST))).await.unwrap();
        let (size, root) = (commitment.log().size(), commitment.root().unwrap());
        commitment.apply(2, &one(Some(SECOND))).await.unwrap();
        let later = commitment.root().unwrap();
        let log = commitment.log();
        let read = log.row_at(size, KEY, None, None, None);
        let RowAt::Written { proof, .. } = read.await.unwrap() else {
            panic!("the first write is in the log");
        };
        assert!(holds(&root, &proof, KEY, FIRST));
        assert!(!holds(&root, &proof, KEY, SECOND));
        assert!(!holds(&root, &proof, b"sender/2", FIRST));
        assert!(!holds(&later, &proof, KEY, FIRST));
    });
}

#[test]
fn a_size_outside_the_log_is_unheld() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut commitment = indexed(context.child("egress"), &storage, "rows").await;
        commitment.apply(1, &one(Some(FIRST))).await.unwrap();
        let log = commitment.log();
        let past = log.size() + 1;
        let read = log.row_at(past, KEY, None, None, None).await.unwrap();
        assert_eq!(read, RowAt::Unheld);
        let none = log.row_at(0, KEY, None, None, None).await.unwrap();
        assert_eq!(none, RowAt::Unheld);
    });
}

#[test]
fn a_spent_page_budget_names_where_the_next_ask_goes_on_until_the_write() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut commitment = indexed(context.child("egress"), &storage, "rows").await;
        commitment.apply(1, &one(Some(FIRST))).await.unwrap();
        for height in 2..40 {
            commitment.apply(height, &filler(height)).await.unwrap();
        }
        let (size, root) = (commitment.log().size(), commitment.root().unwrap());
        let log = Log::new(commitment.serving(), None);
        let page = Some(NonZeroU64::MIN);
        let unwritten = log.row_at(size, b"never", None, None, page).await.unwrap();
        assert!(matches!(unwritten, RowAt::Before(_)), "{unwritten:?}");
        let mut before = None;
        let read = loop {
            match log.row_at(size, KEY, None, before, page).await.unwrap() {
                RowAt::Before(end) => {
                    assert!(before.is_none_or(|before| end < before));
                    before = Some(end);
                }
                read => break read,
            }
        };
        written(read, root, FIRST);
    });
}

fn churn(height: u64) -> BTreeMap<Vec<u8>, Slot> {
    (0..64u64)
        .map(|key| {
            let name = format!("churn/{key}").into_bytes();
            (name, Some(height.to_be_bytes().to_vec()))
        })
        .collect()
}

async fn deleted_and_churned(
    commitment: &mut Commitment<deterministic::Context>,
    held: bool,
) -> (u64, Root) {
    if held {
        commitment.hold(NonZeroUsize::MIN).unwrap();
    }
    commitment.apply(1, &one(Some(FIRST))).await.unwrap();
    if held {
        commitment.hold(NonZeroUsize::MIN).unwrap();
    }
    let close = (commitment.log().size(), commitment.root().unwrap());
    commitment.apply(2, &one(None)).await.unwrap();
    for height in 3..200 {
        commitment.apply(height, &churn(height)).await.unwrap();
    }
    close
}

#[test]
fn a_held_close_still_proves_a_row_deleted_and_pruned_past_since() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut held = indexed(context.child("held"), &storage, "held").await;
        let (size, root) = deleted_and_churned(&mut held, true).await;
        let log = held.log();
        let read = log.row_at(size, KEY, Some(FIRST), None, None);
        written(read.await.unwrap(), root, FIRST);

        let mut unheld = indexed(context.child("unheld"), &storage, "unheld").await;
        let (size, _) = deleted_and_churned(&mut unheld, false).await;
        let log = unheld.log();
        let read = log.row_at(size, KEY, Some(FIRST), None, None);
        let read = read.await.unwrap();
        assert!(!matches!(read, RowAt::Written { .. }), "{read:?}");
    });
}

async fn churned_from(commitment: &mut Commitment<deterministic::Context>, first: u64) -> u64 {
    for height in first..first + 200 {
        commitment.apply(height, &churn(height)).await.unwrap();
    }
    first + 200
}

async fn deleted_then_closed_twice(
    commitment: &mut Commitment<deterministic::Context>,
    proven_closes: NonZeroUsize,
) -> (u64, Root) {
    commitment.apply(1, &one(Some(FIRST))).await.unwrap();
    commitment.hold(proven_closes).unwrap();
    commitment.apply(2, &one(None)).await.unwrap();
    let next = churned_from(commitment, 3).await;
    commitment.hold(proven_closes).unwrap();
    let next = churned_from(commitment, next).await;
    commitment.hold(proven_closes).unwrap();
    let newest = (commitment.log().size(), commitment.root().unwrap());
    churned_from(commitment, next).await;
    newest
}

#[test]
fn a_row_deleted_before_a_close_still_proves_at_a_newer_close_within_the_proven_closes() {
    deterministic::Runner::default().start(|context| async move {
        let four = NonZeroUsize::new(4).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut kept = indexed(context.child("kept"), &storage, "kept").await;
        let (size, root) = deleted_then_closed_twice(&mut kept, four).await;
        let log = kept.log();
        let read = log.row_at(size, KEY, Some(FIRST), None, None);
        written(read.await.unwrap(), root, FIRST);

        let mut one_close = indexed(context.child("one"), &storage, "one").await;
        let (size, _) = deleted_then_closed_twice(&mut one_close, NonZeroUsize::MIN).await;
        let log = one_close.log();
        let read = log.row_at(size, KEY, Some(FIRST), None, None);
        let read = read.await.unwrap();
        assert!(!matches!(read, RowAt::Written { .. }), "{read:?}");
    });
}

async fn reopened_after_a_delete(
    context: &deterministic::Context,
    storage: &Storage,
    name: &'static str,
    kept_until_held: bool,
) -> (Commitment<deterministic::Context>, u64, Root) {
    let four = NonZeroUsize::new(4).unwrap();
    let mut commitment = indexed(context.child(name), storage, name).await;
    commitment.apply(1, &one(Some(FIRST))).await.unwrap();
    commitment.hold(four).unwrap();
    commitment.apply(2, &one(None)).await.unwrap();
    let next = churned_from(&mut commitment, 3).await;
    commitment.sync().await.unwrap();
    drop(commitment);
    let mut commitment = indexed(context.child(name), storage, name).await;
    if kept_until_held {
        commitment.keep_until_held();
    }
    let next = churned_from(&mut commitment, next).await;
    commitment.hold(four).unwrap();
    let (size, root) = (commitment.log().size(), commitment.root().unwrap());
    churned_from(&mut commitment, next).await;
    (commitment, size, root)
}

#[test]
fn a_reopened_log_kept_until_held_still_proves_a_row_deleted_before_it_reopened() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let (kept, size, root) = reopened_after_a_delete(&context, &storage, "kept", true).await;
        let log = kept.log();
        let read = log.row_at(size, KEY, Some(FIRST), None, None).await;
        written(read.unwrap(), root, FIRST);

        let (bare, size, _) = reopened_after_a_delete(&context, &storage, "bare", false).await;
        let log = bare.log();
        let read = log.row_at(size, KEY, Some(FIRST), None, None).await;
        let read = read.unwrap();
        assert!(!matches!(read, RowAt::Written { .. }), "{read:?}");
    });
}

const APP: &str = "app";

fn in_app(keys: BTreeMap<Vec<u8>, Slot>) -> Writes {
    Writes {
        programs: BTreeMap::from([(APP.to_owned(), keys)]),
        local: Default::default(),
    }
}

#[test]
fn a_rows_newest_write_is_read_where_the_index_names_it_however_much_was_written_since() {
    let dir = tempfile::tempdir().unwrap();
    deterministic::Runner::default().start(|context| async move {
        let storage = Storage::open(dir.path()).unwrap();
        let mut store = Store::open(context, "s", storage, [APP.to_owned()])
            .await
            .unwrap();
        store.commit(0, in_app(one(Some(FIRST)))).await.unwrap();
        let every_op_kept = NonZeroUsize::MIN;
        store.commitment(APP).unwrap().hold(every_op_kept).unwrap();
        store.commit(1, in_app(one(Some(SECOND)))).await.unwrap();
        for height in 2..40 {
            store.commit(height, in_app(filler(height))).await.unwrap();
        }
        let commitment = store.commitment(APP).unwrap();
        let (size, root) = (commitment.size().unwrap(), commitment.root().unwrap());
        let closed = store.indexes().of(APP);
        let log = Log::new(commitment.serving(), Some(closed.clone()));
        let page = Some(NonZeroU64::MIN);
        let newest = log.row_at(size, KEY, None, None, page).await.unwrap();
        written(newest, root, SECOND);
        let given = log.row_at(size, KEY, Some(SECOND), None, page).await;
        written(given.unwrap(), root, SECOND);
        let never = log.row_at(size, b"never", None, None, page).await.unwrap();
        assert_eq!(
            never,
            RowAt::Absent,
            "a key never written is absent at once"
        );
        let older = log.row_at(size, KEY, Some(FIRST), None, page).await;
        written(older.unwrap(), root, FIRST);

        store.commit(40, in_app(one(Some(b"third")))).await.unwrap();
        let commitment = store.commitment(APP).unwrap();
        let at_the_close = Log::new(commitment.serving(), Some(closed));
        let read = at_the_close.row_at(size, KEY, None, None, page).await;
        written(read.unwrap(), root, SECOND);
        let moved_past = commitment.log();
        let read = moved_past.row_at(size, KEY, None, None, None).await;
        written(read.unwrap(), root, SECOND);
    });
}
