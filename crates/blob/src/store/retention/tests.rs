use abi::{BlobId, HashKind};

use super::Retention;

fn id(n: u8) -> BlobId {
    crate::id_of(HashKind::Sha256, &crate::frame("part", &[n]).unwrap()).unwrap()
}

fn opened(dir: &tempfile::TempDir) -> Retention {
    Retention::open(dir.path().to_path_buf()).unwrap()
}

fn sorted(mut ids: Vec<BlobId>) -> Vec<BlobId> {
    ids.sort();
    ids
}

#[test]
fn with_no_hold_open_a_release_is_not_kept() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    assert!(!retention.keeps(5).unwrap());
    let held = retention.hold(5, u64::MAX);
    assert!(
        !retention.keeps(5).unwrap(),
        "a release at the held height is applied already"
    );
    assert!(retention.keeps(6).unwrap());
    drop(held);
    assert!(!retention.keeps(6).unwrap());
}

#[test]
fn a_kept_blob_is_due_once_every_hold_below_its_release_ends() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    let low = retention.hold(3, u64::MAX);
    let high = retention.hold(8, u64::MAX);
    retention.keep(&[id(1)], 5).unwrap();
    retention.keep(&[id(2)], 10).unwrap();
    assert!(retention.kept(&id(1)).unwrap() && retention.kept(&id(2)).unwrap());
    assert!(
        retention.due(9).unwrap().is_empty(),
        "the hold at 3 is below both releases"
    );
    drop(low);
    assert_eq!(
        retention.due(9).unwrap(),
        vec![id(1)],
        "only the hold at 8 is left, above 5"
    );
    retention.forget(&[id(1)]).unwrap();
    assert!(!retention.kept(&id(1)).unwrap());
    let again = retention.hold(8, u64::MAX);
    drop(high);
    assert!(
        retention.due(9).unwrap().is_empty(),
        "a second hold at 8 still holds the release at 10"
    );
    drop(again);
    assert_eq!(retention.due(9).unwrap(), vec![id(2)]);
}

#[test]
fn a_signed_hold_and_what_it_keeps_outlive_a_restart_until_the_block_past_its_lapse() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    retention.hold_until(1, 20).unwrap();
    retention.keep(&[id(1)], 4).unwrap();
    retention.keep(&[id(2)], 9).unwrap();
    drop(retention);
    let reopened = opened(&dir);
    assert!(reopened.kept(&id(1)).unwrap() && reopened.kept(&id(2)).unwrap());
    assert!(
        reopened.due(9).unwrap().is_empty(),
        "the hold from 1 still keeps both after the restart"
    );
    assert!(reopened.keeps(20).unwrap());
    assert_eq!(
        sorted(reopened.due(21).unwrap()),
        sorted(vec![id(1), id(2)]),
        "past its lapse both are due"
    );
    assert!(
        !reopened.keeps(20).unwrap(),
        "the block past the lapse removed the hold"
    );
}

#[test]
fn a_hold_of_this_process_ends_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    let held = retention.hold(1, u64::MAX);
    retention.keep(&[id(1)], 4).unwrap();
    assert!(retention.due(9).unwrap().is_empty());
    drop((held, retention));
    let reopened = opened(&dir);
    assert_eq!(reopened.due(9).unwrap(), vec![id(1)]);
}

#[test]
fn a_hold_never_dropped_stops_keeping_once_the_block_passes_where_it_lapses() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    let _never_dropped = retention.hold(3, 10);
    assert!(
        retention.keeps(10).unwrap(),
        "a release at its lapse block is kept"
    );
    retention.keep(&[id(1)], 10).unwrap();
    assert!(retention.due(10).unwrap().is_empty());
    assert!(!retention.keeps(11).unwrap(), "a release past it is not");
    assert_eq!(
        retention.due(11).unwrap(),
        vec![id(1)],
        "and what it kept is due"
    );
}

#[test]
fn due_answers_only_what_the_lowest_live_hold_lets_go() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    retention.hold_until(6, 100).unwrap();
    retention.keep(&[id(1)], 3).unwrap();
    retention.keep(&[id(2)], 6).unwrap();
    retention.keep(&[id(3)], 7).unwrap();
    assert_eq!(
        sorted(retention.due(50).unwrap()),
        sorted(vec![id(1), id(2)]),
        "releases at or below the hold's height are applied by its holder"
    );
    retention.keep(&[id(1)], 9).unwrap();
    assert_eq!(
        retention.due(50).unwrap(),
        vec![id(2)],
        "a blob kept again moves to its newer release"
    );
}

#[test]
fn an_open_folds_the_kept_file_an_older_build_wrote_and_removes_it() {
    let dir = tempfile::tempdir().unwrap();
    let rows: Vec<(BlobId, u64)> = vec![(id(1), 4), (id(2), 7)];
    std::fs::write(dir.path().join(super::RETAINED), abi::encode(&rows)).unwrap();
    let retention = opened(&dir);
    assert!(!dir.path().join(super::RETAINED).exists());
    assert!(retention.kept(&id(1)).unwrap() && retention.kept(&id(2)).unwrap());
    retention.hold_until(5, 100).unwrap();
    assert_eq!(retention.due(6).unwrap(), vec![id(1)]);
}
