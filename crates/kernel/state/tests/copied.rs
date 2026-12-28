//! A copy of another node's files becomes a commitment of this node's own, with a log, the places of
//! its operations and a tree made here, and only at the root and the operations its target names.
use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::path::Path;

use commonware_runtime::{
    Blob as _, ReadOptions, Runner as _, Storage as _, Supervisor as _, WriteOptions,
    deterministic, reschedule,
};
use commonware_utils::range::NonEmptyRange;
use state::{
    Commitment, Error, Location, Op, Rows, Storage, Store, SyncTarget, Writes, commitment_name,
};

type Ctx = deterministic::Context;

const OFFSETS: [&str; 2] = ["log_offsets-blobs", "log_offsets-metadata"];

fn partition(name: &str, kind: &str) -> String {
    format!("{}{kind}", state::partition_prefix(name))
}

fn copy(kind: &str) -> String {
    state::copy_of(&partition("joined", kind)).unwrap()
}

async fn laid(context: &Ctx, from: &str, kinds: &[&str]) {
    for kind in kinds {
        let _ = context.remove(&copy(kind), None).await;
        let held = partition(from, kind);
        for name in context.scan(&held).await.unwrap() {
            let (blob, len) = context.open(&held, &name).await.unwrap();
            let read = blob.read_at(0, len as usize, ReadOptions::default());
            let bytes = read.await.unwrap().coalesce().as_ref().to_vec();
            let (blob, _) = context.open(&copy(kind), &name).await.unwrap();
            let options = WriteOptions::DONT_CACHE;
            blob.write_at(0, bytes, options).await.unwrap();
            blob.sync().await.unwrap();
        }
    }
}

async fn laid_whole(context: &Ctx, from: &str) {
    laid(context, from, &["log_data", "merkle-meta"]).await;
    laid(context, from, &OFFSETS).await;
}

async fn new(context: &Ctx, storage: &Storage, name: &'static str) -> Commitment<Ctx> {
    let rows = Rows::of(storage, name);
    let reopened = Commitment::reopen(context.child(name), name, rows).await;
    reopened.unwrap().0
}

async fn pruned(context: &Ctx, storage: &Storage) -> Commitment<Ctx> {
    let mut source = new(context, storage, "source").await;
    let mut height = 0;
    while source.bounds().unwrap().start == 0 {
        writes(&mut source, height).await;
        height += 1;
    }
    source
}

async fn writes(commitment: &mut Commitment<Ctx>, height: u64) {
    let writes = (0..32u64)
        .map(|key| {
            let deleted = (height + key).is_multiple_of(7);
            let value = vec![height as u8; key as usize + 1];
            (key.to_string().into_bytes(), (!deleted).then_some(value))
        })
        .collect();
    commitment.apply(height, &writes).await.unwrap();
}

async fn operations(commitment: &Commitment<Ctx>) -> Vec<Op> {
    let serving = commitment.serving();
    let start = *serving.target.range.start();
    serving.ops(start, NonZeroU64::MAX).await.unwrap()
}

async fn taken_in(context: &Ctx, target: &SyncTarget) -> Result<Commitment<Ctx>, Error> {
    Commitment::take_in(context.child("taking"), "joined", target.clone()).await
}

#[test]
fn a_pruned_logs_copy_is_taken_in_at_its_target_and_goes() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let source = pruned(&context, &Storage::open(dir.path()).unwrap()).await;
        let target = source.target().unwrap();
        let (bounds, held) = (source.bounds().unwrap(), operations(&source).await);
        let entries = source.entries().await.unwrap();
        drop(source);
        laid_whole(&context, "source").await;

        let taken = taken_in(&context, &target).await.unwrap();
        assert_eq!(taken.target().unwrap(), target);
        assert_eq!(taken.bounds().unwrap(), bounds);
        assert!(operations(&taken).await == held);
        assert_eq!(taken.entries().await.unwrap(), entries);
        for kind in ["log_data", "merkle-meta"].into_iter().chain(OFFSETS) {
            let left = context.scan(&copy(kind)).await;
            assert!(left.is_err(), "the copy keeps its {kind}");
        }
        drop(taken);
        let opened = Commitment::open(context.child("opened"), "joined").await;
        assert_eq!(opened.unwrap().target().unwrap(), target);
    });
}

#[test]
fn a_copy_whose_tree_begins_past_its_logs_start_is_taken_in_from_where_its_tree_begins() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut source = new(&context, &storage, "source").await;
        for height in 0..8 {
            writes(&mut source, height).await;
        }
        let mut synced = None;
        for (way, height) in [("first", 8), ("again", 9)] {
            let one = BTreeMap::from([(b"3".to_vec(), Some(b"one".to_vec()))]);
            source.apply(height, &one).await.unwrap();
            drop(synced.take());
            let (target, serving) = (source.target().unwrap(), source.serving());
            let went = Commitment::sync_from(context.child(way), "synced", target, serving);
            synced = Some(went.await.unwrap());
        }
        let synced = synced.unwrap();
        let (target, held) = (synced.target().unwrap(), operations(&synced).await);
        let start = *target.range.start();
        assert!(synced.bounds().unwrap().start < start);
        drop(synced);
        laid_whole(&context, "synced").await;

        let taken = taken_in(&context, &target).await.unwrap();
        assert_eq!(taken.target().unwrap(), target);
        assert_eq!(taken.bounds().unwrap().start, start);
        assert!(operations(&taken).await == held);
    });
}

async fn of_values(context: &Ctx, name: &'static str, values: [&[u8]; 2]) -> SyncTarget {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    let mut commitment = new(context, &storage, name).await;
    let [first, second] = values.map(|value| Some(value.to_vec()));
    let writes = BTreeMap::from([(b"a".to_vec(), first), (b"b".to_vec(), second)]);
    commitment.apply(0, &writes).await.unwrap();
    commitment.target().unwrap()
}

#[test]
fn a_copy_of_other_operations_than_its_target_names_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let target = of_values(&context, "source", [b"1", b"2"]).await;
        let other = of_values(&context, "other", [b"1", b"3"]).await;
        assert_eq!(target.range, other.range);
        laid_whole(&context, "source").await;
        laid(&context, "other", &["log_data"]).await;

        let taken = taken_in(&context, &target).await;
        assert!(matches!(taken.err(), Some(Error::RootMismatch { .. })));
    });
}

#[test]
fn a_copys_operations_are_found_where_the_nodes_own_log_has_them() {
    deterministic::Runner::default().start(|context| async move {
        let target = of_values(&context, "source", [b"1", b"twenty"]).await;
        let other = of_values(&context, "other", [b"twenty", b"1"]).await;
        assert_eq!(target.range, other.range);
        laid_whole(&context, "source").await;
        laid(&context, "other", &OFFSETS).await;

        let taken = taken_in(&context, &target).await.unwrap();
        assert_eq!(taken.target().unwrap(), target);
        let source = Commitment::open(context.child("again"), "source").await;
        let held = operations(&source.unwrap()).await;
        assert!(operations(&taken).await == held);
    });
}

#[test]
fn a_copy_that_begins_past_the_start_its_target_names_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let source = pruned(&context, &Storage::open(dir.path()).unwrap()).await;
        let target = source.target().unwrap();
        drop(source);
        laid_whole(&context, "source").await;
        let from_the_first = NonEmptyRange::new(Location::new(0)..target.range.end()).unwrap();
        let named = SyncTarget {
            root: target.root,
            range: from_the_first,
        };
        let taken = taken_in(&context, &named).await;
        assert!(matches!(taken.err(), Some(Error::Sync(_))));
    });
}

#[test]
fn a_copy_that_says_it_begins_past_where_any_log_can_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let target = of_values(&context, "source", [b"1", b"2"]).await;
        let start = 3 << 62;
        let past_any_log = SyncTarget {
            root: target.root,
            range: NonEmptyRange::new(Location::new(start)..Location::new(start + 1)).unwrap(),
        };
        let far = Commitment::receive(context.child("far"), "far", None, past_any_log).await;
        let commit = [Op::Commit(None, Location::new(0))];
        let far = far.unwrap().append(&commit).await.unwrap();
        drop(far.sync().await.unwrap());
        laid(&context, "far", &["log_data"]).await;
        laid(&context, "far", &OFFSETS).await;
        let name = [start - 1, start].map(u64::to_be_bytes).concat();
        let (blob, _) = context.open(&copy("packs"), &name).await.unwrap();
        blob.sync().await.unwrap();
        drop(blob);

        let taken = taken_in(&context, &target).await;
        assert!(matches!(taken.err(), Some(Error::Sync(_))));
    });
}

const APP: &str = "app";
const ROWS: u32 = 12_000;
const REWRITTEN_UNTIL: u64 = 4;

async fn packed(context: &Ctx, dir: &Path) -> Store<Ctx> {
    let storage = Storage::open(dir).unwrap();
    let opening = Store::open(context.child("store"), "source", storage, [APP.to_owned()]);
    let mut store = opening.await.unwrap();
    for height in 0..8u64 {
        let rows = (0..ROWS).map(|row| {
            let value = height.to_be_bytes().repeat(1 + row as usize % 9);
            let first_of_its_rows = height.max(REWRITTEN_UNTIL);
            let key = [first_of_its_rows, row.into()].map(u64::to_be_bytes);
            (key.concat(), Some(value))
        });
        let writes = Writes {
            programs: BTreeMap::from([(APP.to_owned(), rows.collect())]),
            local: Default::default(),
        };
        store.commit(height, writes).await.unwrap();
        for core in ["the core before", "this core"] {
            store.runs_as(core).unwrap();
        }
        while store.pack().await.unwrap() {
            reschedule().await;
        }
    }
    store
}

#[test]
fn a_copy_in_packs_is_taken_in_whole_and_one_whose_pack_changed_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let store = packed(&context, dir.path()).await;
        let source = store.commitment(APP).unwrap();
        let (target, held) = (source.target().unwrap(), operations(source).await);
        let entries = source.entries().await.unwrap();
        assert!(source.bounds().unwrap().start > 0);
        drop(store);
        let from = commitment_name("source", APP);
        let packs = copy("packs");

        laid_whole(&context, &from).await;
        let without_packs = taken_in(&context, &target).await;
        assert!(matches!(without_packs.err(), Some(Error::Sync(_))));

        laid_whole(&context, &from).await;
        laid(&context, &from, &["packs"]).await;
        let first = context.scan(&packs).await.unwrap().into_iter().min();
        let (blob, size) = context.open(&packs, &first.unwrap()).await.unwrap();
        let changed = blob.write_at(size / 2, vec![0xFF; 64], WriteOptions::default());
        changed.await.unwrap();
        blob.sync().await.unwrap();
        drop(blob);
        assert!(taken_in(&context, &target).await.is_err());

        laid_whole(&context, &from).await;
        laid(&context, &from, &["packs"]).await;
        let taken = taken_in(&context, &target).await.unwrap();
        assert_eq!(taken.target().unwrap(), target);
        assert!(operations(&taken).await == held);
        assert_eq!(taken.entries().await.unwrap(), entries);
        assert!(context.scan(&packs).await.is_err(), "the copy stays");
    });
}
