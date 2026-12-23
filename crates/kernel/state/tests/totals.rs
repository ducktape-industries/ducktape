//! What a program holds, read in one row: the row follows every write that moves the program's
//! rows. A store no release counted yet, or one an older release wrote since, opens and follows
//! blocks with nothing counted, and is counted for whoever asks first.
mod common;

use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use state::{Storage, Store, Totals, Writes};

use common::{BLOCKS, block, programs, storage};

fn counted(storage: &Storage, program: &str) -> Totals {
    let mut totals = Totals::default();
    for entry in storage.iter(program, b"", None, false).unwrap() {
        let (key, value) = entry.unwrap();
        totals.keys += 1;
        totals.key_bytes += key.len() as u64;
        totals.value_bytes += value.len() as u64;
    }
    totals
}

fn agrees(storage: &Storage) {
    for program in programs() {
        let totals = storage.totals(&program).unwrap();
        assert_eq!(totals, counted(storage, &program), "{program}");
    }
}

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

fn raw(dir: &std::path::Path) -> fluent31::Db {
    let options = fluent31::Options {
        wasm_enabled: false,
        max_key_size: usize::MAX,
        max_value_size: usize::MAX,
        max_txn_write_bytes: usize::MAX,
        ..fluent31::Options::default()
    };
    fluent31::Db::open(dir.join("state"), options).unwrap()
}

fn kept(db: &fluent31::Db) -> Rows {
    db.iter(Some(b"\xfftotals"), Some(b"\xfftotals\x01"), false)
        .unwrap()
        .map(|row| row.unwrap())
        .collect()
}

fn put_back(dir: &std::path::Path, rows: Rows) {
    let db = raw(dir);
    let mut batch = fluent31::WriteBatch::new();
    let moved = kept(&db);
    assert!(!moved.is_empty());
    moved.into_iter().for_each(|(key, _)| batch.delete(key));
    db.write(batch).unwrap();
    let mut batch = fluent31::WriteBatch::new();
    rows.into_iter()
        .for_each(|(key, value)| batch.put(key, value));
    db.write(batch).unwrap();
}

#[test]
fn a_programs_totals_follow_every_block_and_go_with_it() {
    let dir = tempfile::tempdir().unwrap();
    deterministic::Runner::default().start(|context| async move {
        let mut store = Store::open(context.child("store"), "s", storage(dir.path()), programs())
            .await
            .unwrap();
        for height in 0..BLOCKS {
            store.commit(height, block(height)).await.unwrap();
            agrees(store.storage());
        }
        assert!(store.storage().totals("program3").unwrap().keys > 0);
        store.remove_program("program3").await.unwrap();
        let gone = store.storage().totals("program3").unwrap();
        assert_eq!(gone, Totals::default());
        agrees(store.storage());
    });
}

#[test]
fn a_store_an_older_release_wrote_opens_and_follows_blocks_uncounted_until_it_is_asked() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_owned();
    let runner = deterministic::Runner::default();
    let ((), checkpoint) = runner.start_and_recover(|context| async move {
        let mut store = Store::open(context.child("store"), "s", storage(&path), programs())
            .await
            .unwrap();
        for height in 0..3 {
            store.commit(height, block(height)).await.unwrap();
        }
        store.sync().await.unwrap();
    });
    put_back(dir.path(), Vec::new());
    let path = dir.path().to_owned();
    let runner = deterministic::Runner::from(checkpoint);
    let ((), checkpoint) = runner.start_and_recover(|context| async move {
        let mut store = Store::open(context.child("reopened"), "s", storage(&path), programs())
            .await
            .unwrap();
        store.commit(3, block(3)).await.unwrap();
        store.sync().await.unwrap();
    });
    let stamp: Vec<_> = kept(&raw(dir.path()))
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    assert_eq!(stamp, [b"\xfftotals".to_vec()], "nobody asked");
    let path = dir.path().to_owned();
    let runner = deterministic::Runner::from(checkpoint);
    let ((), _) = runner.start_and_recover(|context| async move {
        let mut store = Store::open(context.child("asked"), "s", storage(&path), programs())
            .await
            .unwrap();
        assert!(store.storage().totals("program3").unwrap().keys > 0);
        agrees(store.storage());
        store.commit(4, block(4)).await.unwrap();
        agrees(store.storage());
        store.sync().await.unwrap();
    });
    assert_eq!(kept(&raw(dir.path())).len(), 1 + programs().len());
}

#[test]
fn a_store_an_older_release_wrote_since_is_counted_again() {
    const GONE: &str = "program3";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_owned();
    let runner = deterministic::Runner::default();
    let ((), checkpoint) = runner.start_and_recover(|context| async move {
        let mut store = Store::open(context.child("store"), "s", storage(&path), programs())
            .await
            .unwrap();
        for height in 0..3 {
            store.commit(height, block(height)).await.unwrap();
        }
        store.sync().await.unwrap();
    });
    let left_behind = kept(&raw(dir.path()));
    let path = dir.path().to_owned();
    let runner = deterministic::Runner::from(checkpoint);
    let ((), checkpoint) = runner.start_and_recover(|context| async move {
        let mut store = Store::open(context.child("older"), "s", storage(&path), programs())
            .await
            .unwrap();
        for height in 3..6 {
            store.commit(height, block(height)).await.unwrap();
        }
        store.remove_program(GONE).await.unwrap();
        store.sync().await.unwrap();
    });
    put_back(dir.path(), left_behind);
    let path = dir.path().to_owned();
    deterministic::Runner::from(checkpoint).start(|context| async move {
        let running = programs().into_iter().filter(|program| program != GONE);
        let mut store = Store::open(context.child("newer"), "s", storage(&path), running)
            .await
            .unwrap();
        agrees(store.storage());
        store.add_program(GONE).await.unwrap();
        store.commit(6, block(6)).await.unwrap();
        agrees(store.storage());
    });
}

#[test]
fn an_install_and_an_advance_leave_the_totals_of_what_they_wrote() {
    let dir = tempfile::tempdir().unwrap();
    let storage = storage(dir.path());
    let written = |height: u64| {
        let mut writes: Writes = block(height);
        for keys in writes.programs.values_mut() {
            keys.retain(|_, value| value.is_some());
        }
        writes
    };
    storage.install(5, &written(5)).unwrap();
    agrees(&storage);
    let replaced = ["program2".to_owned()].into();
    storage.advance(6, &block(6), &replaced).unwrap();
    agrees(&storage);
    storage.install(9, &written(9)).unwrap();
    agrees(&storage);
}

#[test]
fn a_totals_row_of_layout_1_is_read() {
    let dir = tempfile::tempdir().unwrap();
    drop(storage(dir.path()));
    let row = [
        [2, 0, 0, 0, 0, 0, 0, 0],
        [9, 0, 0, 0, 0, 0, 0, 0],
        [0, 1, 0, 0, 0, 0, 0, 0],
    ];
    raw(dir.path())
        .put(b"\xfftotals\0app".as_slice(), row.concat())
        .unwrap();
    let written = Totals {
        keys: 2,
        key_bytes: 9,
        value_bytes: 256,
    };
    assert_eq!(storage(dir.path()).totals("app").unwrap(), written);
}
