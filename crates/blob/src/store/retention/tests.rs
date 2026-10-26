use abi::{BlobId, HashKind};

use super::Retention;

fn id(n: u8) -> BlobId {
    crate::id_of(HashKind::Sha256, &crate::frame("part", &[n]).unwrap()).unwrap()
}

fn opened(dir: &tempfile::TempDir) -> Retention {
    Retention::open(dir.path().to_path_buf()).unwrap()
}

#[test]
fn with_no_hold_open_a_release_is_not_kept() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    assert!(!retention.keeps(5));
    let held = retention.hold(5);
    assert!(
        !retention.keeps(5),
        "a release at the held height is applied already"
    );
    assert!(retention.keeps(6));
    drop(held);
    assert!(!retention.keeps(6));
}

#[test]
fn a_kept_blob_is_due_once_every_hold_below_its_release_ends() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    let low = retention.hold(3);
    let high = retention.hold(8);
    retention.keep(id(1), 5).unwrap();
    retention.keep(id(2), 10).unwrap();
    assert!(retention.kept(&id(1)) && retention.kept(&id(2)));
    assert!(
        retention.due().is_empty(),
        "the hold at 3 is below both releases"
    );
    drop(low);
    assert_eq!(
        retention.due(),
        vec![id(1)],
        "only the hold at 8 is left, above 5"
    );
    retention.forget(&[id(1)]).unwrap();
    assert!(!retention.kept(&id(1)));
    let again = retention.hold(8);
    drop(high);
    assert!(
        retention.due().is_empty(),
        "a second hold at 8 still holds the release at 10"
    );
    drop(again);
    assert_eq!(retention.due(), vec![id(2)]);
}

#[test]
fn kept_blobs_outlive_a_restart_and_are_all_due_since_no_hold_survives_it() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    let _held = retention.hold(1);
    retention.keep(id(1), 4).unwrap();
    retention.keep(id(2), 9).unwrap();
    let reopened = opened(&dir);
    assert!(reopened.kept(&id(1)) && reopened.kept(&id(2)));
    let mut due = reopened.due();
    due.sort();
    let mut both = vec![id(1), id(2)];
    both.sort();
    assert_eq!(due, both);
    reopened.forget(&both).unwrap();
    assert!(
        !dir.path().join(super::RETAINED).exists(),
        "nothing kept leaves no file"
    );
}
