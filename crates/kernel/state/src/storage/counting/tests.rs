use std::path::Path;

use super::*;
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
fn a_namespace_cleared_or_written_whole_leaves_no_row_of_the_count_it_cut() {
    let whole = rows(PLACE, &[("z", Some("written whole"))]);
    let steps: [fn(&Storage, &Writes); 4] = [
        |storage, _| storage.clear(PLACE).unwrap(),
        |storage, whole| storage.install(9, whole).unwrap(),
        |storage, whole| {
            storage
                .advance(9, whole, &[PLACE.to_owned()].into())
                .unwrap()
        },
        |storage, whole| storage.advance(9, whole, &Default::default()).unwrap(),
    ];
    for step in steps {
        let dir = tempfile::tempdir().unwrap();
        let storage = uncounted(dir.path());
        let before = storage.read_whole(PLACE).unwrap();
        let from = storage.begin(PLACE);
        step(&storage, &whole);
        let standing = storage.counted(PLACE).unwrap();
        assert_eq!(storage.finish(PLACE, &from).unwrap(), before);
        assert_eq!(storage.counted(PLACE).unwrap(), standing);
        let now = storage.read_whole(PLACE).unwrap();
        assert_ne!(now, before);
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
