//! What a store says its commitments touched is what a copy of their files, kept from ask to ask,
//! has to take: every file that differs on the disk is named, and none that was only read.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::pin::pin;

use commonware_runtime::{Runner as _, Supervisor as _, tokio};
use futures::StreamExt as _;
use state::{Storage, Store, Touched, Tuning, Writes, commitment_name, partition_prefix};

const BUSY: &str = "busy";
const QUIET: &str = "quiet";

type Files = BTreeMap<PathBuf, Vec<u8>>;

fn block(height: u64, program: &str) -> Writes {
    let keys = (0..512u64).map(|key| {
        let deleted = (key + height).is_multiple_of(7);
        let value = format!("{height}/{key}").into_bytes();
        (key.to_string().into_bytes(), (!deleted).then_some(value))
    });
    Writes {
        programs: BTreeMap::from([(program.to_owned(), keys.collect())]),
        local: Default::default(),
    }
}

fn runner(runtime: &Path) -> tokio::Runner {
    tokio::Runner::new(tokio::Config::new().with_storage_directory(runtime))
}

async fn opened(context: tokio::Context, dir: &Path) -> Store<tokio::Context> {
    let storage = Storage::open(&dir.join("state")).unwrap();
    let programs = [BUSY.to_owned(), QUIET.to_owned()];
    let store = Store::open(context.child("store"), "s", storage, programs);
    store.await.unwrap()
}

fn files(runtime: &Path) -> Files {
    let mut files = Files::new();
    for partition in state::commitments(runtime, "s").unwrap() {
        for entry in std::fs::read_dir(runtime.join(&partition)).unwrap() {
            let entry = entry.unwrap();
            let file = Path::new(&partition).join(entry.file_name());
            files.insert(file, std::fs::read(entry.path()).unwrap());
        }
    }
    files
}

fn differing(before: &Files, after: &Files) -> BTreeSet<PathBuf> {
    let named = before.keys().chain(after.keys());
    named
        .filter(|file| before.get(*file) != after.get(*file))
        .cloned()
        .collect()
}

fn of(store: &Store<tokio::Context>, program: &str) -> Option<Touched> {
    let prefix = partition_prefix(&commitment_name("s", program));
    store.touched().remove(&prefix)
}

fn only(touched: Option<Touched>) -> BTreeSet<PathBuf> {
    match touched {
        Some(Touched::Only(files)) => files,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_store_names_every_file_that_differs_since_it_was_asked_and_none_it_only_read() {
    let temp = tempfile::tempdir().unwrap();
    let (dir, runtime) = (temp.path().to_owned(), temp.path().join("runtime"));
    runner(&runtime).start({
        let dir = dir.clone();
        |context| async move {
            let mut store = opened(context, &dir).await;
            store.commitment(BUSY).unwrap().keep_until_held();
            store.commit(0, block(0, QUIET)).await.unwrap();
            for height in 1..16 {
                store.commit(height, block(height, BUSY)).await.unwrap();
            }
            store.sync().await.unwrap();
        }
    });
    let partitions = runtime.clone();
    runner(&runtime).start(|context| async move {
        let mut store = opened(context, &dir).await;
        assert_eq!(of(&store, BUSY), Some(Touched::Any), "nobody had asked");
        let serving = store.commitment(BUSY).unwrap().serving();
        let bounds = serving.bounds();
        let several = 2 * Tuning::default().items_per_section.get();
        assert!(bounds.end - bounds.start > several, "{bounds:?}");
        let mut read = pin!(serving.replay(bounds.clone()).await.unwrap());
        let mut ops = 0;
        while let Some(batch) = read.next().await {
            ops += batch.unwrap().len() as u64;
        }
        assert_eq!(ops, bounds.end - bounds.start);
        assert!(only(of(&store, BUSY)).is_empty(), "a read touches nothing");

        let (mut made, mut removed) = (0, 0);
        let mut before = files(&partitions);
        for height in 16..80 {
            store.commit(height, block(height, BUSY)).await.unwrap();
            let after = files(&partitions);
            let mut touched = store.touched();
            let quiet = touched.remove(&partition_prefix(&commitment_name("s", QUIET)));
            assert!(only(quiet).is_empty());
            let touched = only(touched.into_values().next());
            let differing = differing(&before, &after);
            assert!(
                differing.is_subset(&touched),
                "block {height} changed {:?} unsaid",
                differing.difference(&touched).collect::<Vec<_>>()
            );
            made += after
                .keys()
                .filter(|file| !before.contains_key(*file))
                .count();
            removed += before
                .keys()
                .filter(|file| !after.contains_key(*file))
                .count();
            before = after;
        }
        assert!(made > 0, "the log enters a new section");
        assert!(removed > 0, "the log leaves an old one");
    });
}

#[test]
fn a_program_new_since_the_ask_says_any_and_one_that_is_gone_is_not_named() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_owned();
    runner(&dir.join("runtime")).start(|context| async move {
        let mut store = opened(context, &dir).await;
        store.touched();
        store.add_program("new").await.unwrap();
        assert_eq!(of(&store, "new"), Some(Touched::Any));
        store.remove_program("new").await.unwrap();
        assert_eq!(of(&store, "new"), None);
        store.remove_program(QUIET).await.unwrap();
        store.add_program(QUIET).await.unwrap();
        assert_eq!(of(&store, QUIET), Some(Touched::Any), "it starts over");
        store.commit(0, block(0, BUSY)).await.unwrap();
        store.forget_touched();
        assert_eq!(of(&store, BUSY), Some(Touched::Any), "nobody asks any more");
    });
}
