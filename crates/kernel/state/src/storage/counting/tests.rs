use std::path::Path;

use abi::Entry;

use crate::keys::Keys;
use crate::{Storage, Writes};

const PLACE: &str = "app";

fn rows(program: &str, rows: &[(&str, Option<&str>)]) -> Writes {
    let slots = rows.iter().map(|(key, value)| {
        let value = value.map(|value| value.as_bytes().to_vec());
        (key.as_bytes().to_vec(), value)
    });
    let mut writes = Writes::default();
    writes.programs.insert(program.to_owned(), slots.collect());
    writes
}

/// A step of an op log that brings one key to the place it is followed into.
fn followed(storage: &Storage, keys: &mut Keys, key: &str, at_the_end: bool) {
    let entry = Entry {
        key: key.as_bytes().to_vec(),
        value: b"followed".to_vec(),
    };
    keys.moved(None, Some(&abi::encode(&entry))).unwrap();
    storage.write_rows(keys.staged(at_the_end)).unwrap();
}

/// A store with a namespace no release counted, as an older one leaves it.
fn uncounted(dir: &Path) -> Storage {
    let storage = Storage::open(dir).unwrap();
    let first = [("a", Some("1")), ("b", Some("22")), ("c", Some("333"))];
    storage.commit(1, &rows(PLACE, &first)).unwrap();
    assert_eq!(storage.counted(PLACE).unwrap(), None);
    storage
}

#[test]
fn a_count_takes_in_what_blocks_move_while_it_reads() {
    let dir = tempfile::tempdir().unwrap();
    let storage = uncounted(dir.path());
    let from = storage.begin(PLACE);
    let second = [("a", None), ("b", Some("longer")), ("d", Some("new"))];
    storage.commit(2, &rows(PLACE, &second)).unwrap();
    let other = [("a", Some("of another namespace"))];
    storage.commit(3, &rows("other", &other)).unwrap();
    let last = [("d", None), ("e", Some("")), ("never", None)];
    storage.commit(4, &rows(PLACE, &last)).unwrap();
    assert_eq!(storage.counted(PLACE).unwrap(), None);
    let totals = storage.finish(PLACE, &from).unwrap();
    assert_eq!(totals, storage.read_whole(PLACE).unwrap());
    assert_eq!(storage.counted(PLACE).unwrap(), Some(totals));
    storage.commit(5, &rows(PLACE, &second)).unwrap();
    let moved = storage.read_whole(PLACE).unwrap();
    assert_ne!(moved, totals);
    assert_eq!(storage.counted(PLACE).unwrap(), Some(moved));
}

#[test]
fn a_namespace_cleared_or_followed_from_a_log_leaves_no_row_of_the_count_it_cut() {
    let steps: [fn(&Storage); 5] = [
        |storage| storage.clear(PLACE).unwrap(),
        |storage| storage.empty().unwrap(),
        |storage| {
            let mut keys = Keys::of(storage, PLACE).unwrap();
            followed(storage, &mut keys, "z", false);
        },
        |storage| {
            let mut keys = Keys::of(storage, PLACE).unwrap();
            followed(storage, &mut keys, "z", true);
        },
        |storage| {
            let mut keys = Keys::of(storage, PLACE).unwrap();
            keys.clear().unwrap();
            followed(storage, &mut keys, "z", true);
        },
    ];
    for step in steps {
        let dir = tempfile::tempdir().unwrap();
        let storage = uncounted(dir.path());
        let before = storage.read_whole(PLACE).unwrap();
        let from = storage.begin(PLACE);
        step(&storage);
        let standing = storage.counted(PLACE).unwrap();
        assert_eq!(storage.finish(PLACE, &from).unwrap(), before);
        assert_eq!(storage.counted(PLACE).unwrap(), standing);
        let now = storage.read_whole(PLACE).unwrap();
        assert_ne!(now, before);
        assert_eq!(storage.totals(PLACE).unwrap(), now);
    }
}

#[test]
fn a_count_between_two_steps_of_a_log_leaves_no_row() {
    type Begins = fn(&Storage) -> Keys;
    let begun: [(Begins, bool); 3] = [
        (|storage| Keys::of(storage, PLACE).unwrap(), false),
        (
            |storage| {
                storage.totals(PLACE).unwrap();
                Keys::of(storage, PLACE).unwrap()
            },
            true,
        ),
        (
            |storage| {
                let mut keys = Keys::of(storage, PLACE).unwrap();
                keys.clear().unwrap();
                keys
            },
            true,
        ),
    ];
    for (begun, counted) in begun {
        let dir = tempfile::tempdir().unwrap();
        let storage = uncounted(dir.path());
        let mut keys = begun(&storage);
        followed(&storage, &mut keys, "y", false);
        let between = storage.counted(PLACE).unwrap();
        storage.totals(PLACE).unwrap();
        assert_eq!(storage.counted(PLACE).unwrap(), between);
        let from = storage.begin(PLACE);
        followed(&storage, &mut keys, "z", true);
        drop(keys);
        storage.finish(PLACE, &from).unwrap();
        let now = storage.read_whole(PLACE).unwrap();
        assert_eq!(storage.counted(PLACE).unwrap(), counted.then_some(now));
        assert_eq!(storage.totals(PLACE).unwrap(), now);
    }
}

#[test]
fn a_view_from_before_a_count_reads_its_row() {
    let dir = tempfile::tempdir().unwrap();
    let storage = uncounted(dir.path());
    let view = storage.pinned();
    storage.totals(PLACE).unwrap();
    let other = [("f", Some("a block later"))];
    storage.commit(2, &rows(PLACE, &other)).unwrap();
    assert_eq!(view.counted(PLACE).unwrap(), None);
    let standing = storage.counted(PLACE).unwrap();
    assert_eq!(Some(view.totals(PLACE).unwrap()), standing);
}
