//! A commitment's index lives in rows of its store's database: a reopen goes on from them, replaying
//! only the log past the size they were written at, and reaches the roots a whole replay reaches.
//! Its own binary: it catches the open events through a scoped subscriber.
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::path::Path;
use std::sync::{Arc, Mutex};

use commonware_runtime::{
    Blob as _, Runner as _, Storage as _, Supervisor as _, WriteOptions, deterministic,
};
use state::{Commitment, Log, Reopened, Rows, Slot, Storage, Store, Writes};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};

const APP: &str = "app";
const OTHER: &str = "other";
const BLOCKS: u64 = 40;
const SPANNING: u64 = 600;

fn keys(program: &str, height: u64) -> BTreeMap<Vec<u8>, Slot> {
    (0..16u64)
        .map(|key| {
            let name = format!("{program}/{key}").into_bytes();
            let value = format!("{height}/{key}").into_bytes();
            let deleted = (height + key).is_multiple_of(5);
            (name, (!deleted).then_some(value))
        })
        .collect()
}

fn block(height: u64) -> Writes {
    Writes {
        programs: BTreeMap::from([
            (APP.to_owned(), keys(APP, height)),
            (OTHER.to_owned(), keys(OTHER, height)),
        ]),
        local: Default::default(),
    }
}

fn programs() -> [String; 2] {
    [APP.to_owned(), OTHER.to_owned()]
}

#[derive(Clone, Default)]
struct Opened(Arc<Mutex<BTreeMap<String, String>>>);

#[derive(Default)]
struct Fields {
    program: Option<String>,
    index: Option<String>,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "program" => self.program = Some(value.to_owned()),
            "index" => self.index = Some(value.to_owned()),
            _ => {}
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn Debug) {}
}

impl<S: Subscriber> Layer<S> for Opened {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        let (Some(program), Some(index)) = (fields.program, fields.index) else {
            return;
        };
        self.0.lock().unwrap().insert(program, index);
    }
}

impl Opened {
    fn took(&self) -> BTreeMap<String, String> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

fn each(index: &str) -> BTreeMap<String, String> {
    programs()
        .into_iter()
        .map(|program| (program, index.to_owned()))
        .collect()
}

async fn open(
    context: &deterministic::Context,
    name: &'static str,
    dir: &Path,
) -> Store<deterministic::Context> {
    let storage = Storage::open(dir).unwrap();
    Store::open(context.child(name), name, storage, programs())
        .await
        .unwrap()
}

#[test]
fn a_store_reopened_after_a_crash_goes_on_from_its_rows_to_the_roots_a_whole_replay_reaches() {
    let persisted = tempfile::tempdir().unwrap();
    let whole = tempfile::tempdir().unwrap();
    let (persisted, whole) = (persisted.path(), whole.path());
    let opened = Opened::default();
    let subscriber = tracing_subscriber::registry().with(opened.clone());
    tracing::subscriber::with_default(subscriber, || {
        let (crashed, checkpoint) =
            deterministic::Runner::default().start_and_recover(|context| async move {
                let mut store = open(&context, "persisted", persisted).await;
                for height in 0..BLOCKS {
                    store.commit(height, block(height)).await.unwrap();
                }
                store.roots().unwrap()
            });
        assert_eq!(opened.took(), each("built"));

        let reopened = opened.clone();
        deterministic::Runner::from(checkpoint).start(|context| async move {
            let mut store = open(&context, "persisted", persisted).await;
            assert_eq!(reopened.took(), each("persisted"));
            assert_eq!(store.roots().unwrap(), crashed);
            let mut replayed = open(&context, "whole", whole).await;
            for height in 0..2 * BLOCKS {
                if height >= BLOCKS {
                    store.commit(height, block(height)).await.unwrap();
                }
                replayed.commit(height, block(height)).await.unwrap();
            }
            assert_eq!(store.roots().unwrap(), replayed.roots().unwrap());
        });
    });
}

#[test]
fn rows_blocks_behind_an_unpruned_log_take_only_the_log_past_them_to_the_whole_replays_roots() {
    let behind = tempfile::tempdir().unwrap();
    let ahead = tempfile::tempdir().unwrap();
    let (behind, ahead) = (behind.path(), ahead.path());
    deterministic::Runner::default().start(|context| async move {
        let behind = Storage::open(behind).unwrap();
        let ahead = Storage::open(ahead).unwrap();
        let rows = Rows::of(&behind, "reference");
        let (mut reference, _) = Commitment::reopen(context.child("reference"), "reference", rows)
            .await
            .unwrap();

        let (mut commitment, reopened) =
            Commitment::reopen(context.child("first"), "c", Rows::of(&behind, "c"))
                .await
                .unwrap();
        assert_eq!(reopened, Reopened::Built);
        commitment.keep_until_held();
        for height in 0..BLOCKS {
            commitment.apply(height, &keys(APP, height)).await.unwrap();
            reference.apply(height, &keys(APP, height)).await.unwrap();
        }
        drop(commitment);

        let (mut commitment, reopened) =
            Commitment::reopen(context.child("second"), "c", Rows::of(&ahead, "c"))
                .await
                .unwrap();
        assert_eq!(reopened, Reopened::Built);
        commitment.keep_until_held();
        for height in BLOCKS..2 * BLOCKS {
            commitment.apply(height, &keys(APP, height)).await.unwrap();
            reference.apply(height, &keys(APP, height)).await.unwrap();
        }
        drop(commitment);

        let (mut commitment, reopened) =
            Commitment::reopen(context.child("third"), "c", Rows::of(&behind, "c"))
                .await
                .unwrap();
        assert_eq!(reopened, Reopened::Persisted);
        assert_eq!(commitment.root().unwrap(), reference.root().unwrap());
        for height in 2 * BLOCKS..3 * BLOCKS {
            commitment.apply(height, &keys(APP, height)).await.unwrap();
            reference.apply(height, &keys(APP, height)).await.unwrap();
        }
        assert_eq!(commitment.root().unwrap(), reference.root().unwrap());
        drop(commitment);

        let (commitment, reopened) =
            Commitment::reopen(context.child("fourth"), "c", Rows::of(&behind, "c"))
                .await
                .unwrap();
        assert_eq!(reopened, Reopened::Persisted);
        assert_eq!(commitment.root().unwrap(), reference.root().unwrap());
    });
}

#[test]
fn a_reopen_removes_the_index_dump_an_earlier_build_kept_beside_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    deterministic::Runner::default().start(|context| async move {
        let kept = format!("{}kept", state::partition_prefix("c"));
        {
            let (blob, _) = context.open(&kept, b"index").await.unwrap();
            blob.write_at(0, b"dump".to_vec(), WriteOptions::DONT_CACHE)
                .await
                .unwrap();
            blob.sync().await.unwrap();
        }
        let storage = Storage::open(dir).unwrap();
        Commitment::reopen(context.child("c"), "c", Rows::of(&storage, "c"))
            .await
            .unwrap();
        assert!(
            !context
                .scan(&kept)
                .await
                .is_ok_and(|names| !names.is_empty())
        );
    });
}

#[test]
fn a_reopened_commitment_reads_what_its_oldest_log_blobs_hold() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    deterministic::Runner::default().start(|context| async move {
        let storage = Storage::open(dir).unwrap();
        let early = BTreeMap::from([(b"early".to_vec(), Some(b"kept".to_vec()))]);
        let (mut commitment, _) =
            Commitment::reopen(context.child("first"), "c", Rows::of(&storage, "c"))
                .await
                .unwrap();
        commitment.keep_until_held();
        commitment.apply(0, &early).await.unwrap();
        for height in 1..SPANNING {
            commitment.apply(height, &keys(APP, height)).await.unwrap();
        }
        let root = commitment.root().unwrap();
        let entries = commitment.entries().await.unwrap();
        drop(commitment);

        let (commitment, reopened) =
            Commitment::reopen(context.child("second"), "c", Rows::of(&storage, "c"))
                .await
                .unwrap();
        assert_eq!(reopened, Reopened::Persisted);
        assert_eq!(commitment.root().unwrap(), root);
        assert_eq!(entries.get(b"early".as_slice()), Some(&b"kept".to_vec()));
        assert_eq!(commitment.entries().await.unwrap(), entries);
    });
}

fn torn(dir: &Path, kind: u8) -> usize {
    let options = fluent31::Options {
        wasm_enabled: false,
        ..fluent31::Options::default()
    };
    let db = fluent31::Db::open(dir, options).unwrap();
    let from = [&b"\xffindex\0c\0"[..], &[kind]].concat();
    let to = [&b"\xffindex\0c\0"[..], &[kind + 1]].concat();
    let rows: Vec<_> = db
        .iter(Some(&from), Some(&to), false)
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    let mut batch = fluent31::WriteBatch::new();
    for (key, row) in &rows {
        batch.put(key.clone(), row[..row.len() - 1].to_vec());
    }
    db.write(batch).unwrap();
    rows.len()
}

async fn past_unread_rows(
    context: &deterministic::Context,
    dir: &Path,
    height: u64,
) -> (usize, Commitment<deterministic::Context>) {
    let mut unread = 0;
    loop {
        let storage = Storage::open(dir).unwrap();
        let rows = Rows::of(&storage, "c");
        let (mut commitment, reopened) = Commitment::reopen(context.child("again"), "c", rows)
            .await
            .unwrap();
        unread += usize::from(reopened == Reopened::Built);
        match commitment.apply(height, &keys(APP, height)).await {
            Ok(_) => return (unread, commitment),
            Err(state::Error::Index(_)) => {}
            Err(error) => panic!("{error}"),
        }
    }
}

#[test]
fn a_reader_an_index_row_is_torn_for_reads_the_log_in_its_place() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    deterministic::Runner::default().start(|context| async move {
        let storage = Storage::open(dir).unwrap();
        let rows = Rows::of(&storage, "c");
        let first = Commitment::reopen(context.child("first"), "c", rows).await;
        let (mut commitment, _) = first.unwrap();
        for height in 0..BLOCKS {
            commitment.apply(height, &keys(APP, height)).await.unwrap();
        }
        drop((commitment, storage));
        assert!(torn(dir, b'k') > 0);

        let storage = Storage::open(dir).unwrap();
        let rows = Rows::of(&storage, "c");
        let again = Commitment::reopen(context.child("again"), "c", rows).await;
        let (commitment, _) = again.unwrap();
        let size = commitment.size().unwrap();
        let whole = Log::new(commitment.serving(), None);
        for key in keys(APP, 0).into_keys() {
            let read = commitment.log().row_at(size, &key, None, None, None).await;
            let told = whole.row_at(size, &key, None, None, None).await;
            assert_eq!(read.unwrap(), told.unwrap());
        }
    });
}

#[test]
fn an_index_with_torn_rows_is_built_again_from_the_log_to_the_same_roots() {
    for kind in [b'k', b'c'] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        deterministic::Runner::default().start(|context| async move {
            let beside = tempfile::tempdir().unwrap();
            let rows = Rows::of(&Storage::open(beside.path()).unwrap(), "reference");
            let (mut reference, _) =
                Commitment::reopen(context.child("reference"), "reference", rows)
                    .await
                    .unwrap();
            let storage = Storage::open(dir).unwrap();
            let (mut commitment, _) =
                Commitment::reopen(context.child("first"), "c", Rows::of(&storage, "c"))
                    .await
                    .unwrap();
            for height in 0..BLOCKS {
                commitment.apply(height, &keys(APP, height)).await.unwrap();
                reference.apply(height, &keys(APP, height)).await.unwrap();
            }
            drop((commitment, storage));
            assert!(torn(dir, kind) > 0);

            let (unread, commitment) = past_unread_rows(&context, dir, BLOCKS).await;
            reference.apply(BLOCKS, &keys(APP, BLOCKS)).await.unwrap();
            assert_eq!(unread, 1);
            assert_eq!(commitment.root().unwrap(), reference.root().unwrap());
        });
    }
}
