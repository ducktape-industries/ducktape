use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use abi::{BlobId, HashKind};

use super::{Blobs, Retention};
use crate::store::Result;

trait ById {
    fn keeps(&self, released: u64) -> bool;
    fn forget(&self, ids: &[BlobId]) -> Result<()>;
}

impl ById for Retention {
    fn keeps(&self, released: u64) -> bool {
        let lowest = self.index().lowest_live(released);
        lowest.is_some_and(|lowest| lowest < released)
    }

    fn forget(&self, ids: &[BlobId]) -> Result<()> {
        let mut rows = Vec::new();
        for id in ids {
            rows.extend(self.released(id)?.map(|released| (released, *id)));
        }
        self.unmark(&rows)
    }
}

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

fn due(retention: &Retention, height: u64) -> Vec<BlobId> {
    let mut index = retention.index();
    let lapsed = index.lapse(height);
    let rows = retention.due(&mut index, height, usize::MAX).unwrap();
    drop(index);
    retention.unsign(&lapsed).unwrap();
    rows.into_iter().map(|(_, id)| id).collect()
}

fn kept_at(retention: &Retention) -> Vec<(u64, usize)> {
    let rows = retention
        .db
        .iter(
            Some(&[super::KEPT][..]),
            Some(&[super::KEPT + 1][..]),
            false,
        )
        .unwrap();
    let mut kept: BTreeMap<u64, usize> = BTreeMap::new();
    for row in rows {
        let (key, _) = row.unwrap();
        let (released, _) = super::kept_row(&key).unwrap();
        *kept.entry(released).or_default() += 1;
    }
    kept.into_iter().collect()
}

fn signed(retention: &Retention) -> Vec<(u64, u64)> {
    retention.index().signed.iter().copied().collect()
}

#[test]
fn with_no_hold_open_a_release_is_not_kept() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::open(dir.path()).unwrap();
    let retention = blobs.retention();
    assert!(!retention.keeps(5));
    let held = blobs.hold(5, u64::MAX);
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
    let blobs = Blobs::open(dir.path()).unwrap();
    let retention = blobs.retention();
    let low = blobs.hold(3, u64::MAX);
    let high = blobs.hold(8, u64::MAX);
    retention.keep(&[id(1)], 5).unwrap();
    retention.keep(&[id(2)], 10).unwrap();
    assert!(retention.kept(&id(1)).unwrap() && retention.kept(&id(2)).unwrap());
    assert!(
        due(retention, 9).is_empty(),
        "the hold at 3 is below both releases"
    );
    drop(low);
    assert_eq!(
        due(retention, 9),
        vec![id(1)],
        "only the hold at 8 is left, above 5"
    );
    retention.forget(&[id(1)]).unwrap();
    assert!(!retention.kept(&id(1)).unwrap());
    let again = blobs.hold(8, u64::MAX);
    drop(high);
    assert!(
        due(retention, 9).is_empty(),
        "a second hold at 8 still holds the release at 10"
    );
    drop(again);
    assert!(
        due(retention, 9).is_empty(),
        "the state at 9 does not say what a release at 10 left unnamed"
    );
    assert_eq!(due(retention, 10), vec![id(2)]);
}

#[test]
fn a_due_blob_is_read_one_row_at_a_time_and_a_forgotten_one_is_due_no_more() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    retention.keep(&[id(1), id(2), id(3)], 4).unwrap();
    let first = due(&retention, 5)[0];
    retention.forget(&[first]).unwrap();
    let left = due(&retention, 5);
    assert_eq!(left.len(), 2);
    assert!(!left.contains(&first));
    assert_eq!(kept_at(&retention), vec![(4, 2)]);
}

#[test]
fn a_read_of_what_is_due_starts_past_every_row_forgotten_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    let first_kept = || retention.index().first_kept.clone();
    retention.keep(&[id(1)], 4).unwrap();
    retention.keep(&[id(2)], 5).unwrap();
    assert_eq!(due(&retention, 9), vec![id(1), id(2)]);
    retention.forget(&[id(1)]).unwrap();
    assert_eq!(due(&retention, 9), vec![id(2)]);
    assert_eq!(first_kept(), super::kept_key(5, &id(2)));
    retention.forget(&[id(2)]).unwrap();
    assert!(due(&retention, 9).is_empty());
    assert_eq!(first_kept(), super::kept_from(10));
    retention.keep(&[id(3)], 7).unwrap();
    retention.keep(&[id(4)], 6).unwrap();
    assert_eq!(
        due(&retention, 9),
        vec![id(4), id(3)],
        "a release kept later at a lower height is read too"
    );
}

#[test]
fn a_hold_that_moves_back_hides_no_row_from_the_read_after_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::open(dir.path()).unwrap();
    let retention = blobs.retention();
    retention.keep(&[id(1)], 4).unwrap();
    retention.keep(&[id(2)], 8).unwrap();
    let high = blobs.hold(6, u64::MAX);
    assert_eq!(due(retention, 9), vec![id(1)]);
    retention.forget(&[id(1)]).unwrap();
    assert!(due(retention, 9).is_empty());
    let low = blobs.hold(2, u64::MAX);
    assert!(due(retention, 9).is_empty());
    drop((high, low));
    assert_eq!(due(retention, 9), vec![id(2)]);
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
        due(&reopened, 9).is_empty(),
        "the hold from 1 still keeps both after the restart"
    );
    assert!(reopened.keeps(20));
    assert_eq!(
        sorted(due(&reopened, 21)),
        sorted(vec![id(1), id(2)]),
        "past its lapse both are due"
    );
    assert!(
        !reopened.keeps(20),
        "the block past the lapse removed the hold"
    );
}

#[test]
fn a_hold_of_this_process_ends_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::open(dir.path()).unwrap();
    let retention = blobs.retention();
    let held = blobs.hold(1, u64::MAX);
    retention.keep(&[id(1)], 4).unwrap();
    assert!(due(retention, 9).is_empty());
    drop((held, blobs));
    let reopened = opened(&dir);
    assert_eq!(due(&reopened, 9), vec![id(1)]);
}

#[test]
fn a_hold_never_dropped_stops_keeping_once_the_block_passes_where_it_lapses() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::open(dir.path()).unwrap();
    let retention = blobs.retention();
    let _never_dropped = blobs.hold(3, 10);
    assert!(retention.keeps(10), "a release at its lapse block is kept");
    retention.keep(&[id(1)], 10).unwrap();
    assert!(due(retention, 10).is_empty());
    assert!(!retention.keeps(11), "a release past it is not");
    assert_eq!(due(retention, 11), vec![id(1)], "and what it kept is due");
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
        sorted(due(&retention, 50)),
        sorted(vec![id(1), id(2)]),
        "releases at or below the hold's height are applied by its holder"
    );
    retention.keep(&[id(1)], 9).unwrap();
    assert_eq!(
        due(&retention, 50),
        vec![id(2)],
        "a blob kept again moves to its newer release"
    );
    assert_eq!(kept_at(&retention), vec![(6, 1), (7, 1), (9, 1)]);
}

#[test]
fn what_lapsed_and_what_is_forgotten_leave_the_index_and_the_rows_together() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    retention.hold_until(2, 5).unwrap();
    retention.hold_until(4, 30).unwrap();
    retention.keep(&[id(1), id(2)], 3).unwrap();
    retention.keep(&[id(3)], 8).unwrap();
    assert_eq!(kept_at(&retention), vec![(3, 2), (8, 1)]);
    assert_eq!(signed(&retention), vec![(2, 5), (4, 30)]);
    assert_eq!(
        sorted(due(&retention, 6)),
        sorted(vec![id(1), id(2)]),
        "the hold from 2 lapsed, and the one from 4 is above the releases at 3"
    );
    assert_eq!(signed(&retention), vec![(4, 30)]);
    retention.forget(&[id(1), id(2)]).unwrap();
    assert_eq!(kept_at(&retention), vec![(8, 1)]);
    assert!(
        due(&retention, 7).is_empty(),
        "the hold from 4 is below the release at 8"
    );
    drop(retention);
    let reopened = opened(&dir);
    assert_eq!(kept_at(&reopened), vec![(8, 1)]);
    assert_eq!(
        signed(&reopened),
        vec![(4, 30)],
        "the lapsed hold's row went with it"
    );
    assert_eq!(due(&reopened, 31), vec![id(3)]);
}

#[test]
fn a_blob_named_twice_in_one_call_is_one_kept_row() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    retention.keep(&[id(1), id(1), id(2)], 3).unwrap();
    assert_eq!(kept_at(&retention), vec![(3, 2)]);
    retention.forget(&[id(1), id(1)]).unwrap();
    assert_eq!(kept_at(&retention), vec![(3, 1)]);
    assert_eq!(due(&retention, 4), vec![id(2)]);
    retention.forget(&[id(2)]).unwrap();
    assert!(kept_at(&retention).is_empty());
    assert!(due(&retention, 5).is_empty());
}

#[test]
fn an_open_folds_the_kept_file_an_older_build_wrote_and_removes_it() {
    let dir = tempfile::tempdir().unwrap();
    let rows: Vec<(BlobId, u64)> = vec![(id(1), 4), (id(2), 7)];
    std::fs::write(dir.path().join(super::RETAINED), abi::encode(&rows)).unwrap();
    let retention = opened(&dir);
    assert!(!dir.path().join(super::RETAINED).exists());
    assert!(retention.kept(&id(1)).unwrap() && retention.kept(&id(2)).unwrap());
    assert_eq!(kept_at(&retention), vec![(4, 1), (7, 1)]);
    retention.hold_until(5, 100).unwrap();
    assert_eq!(due(&retention, 6), vec![id(1)]);
}

#[test]
fn due_reads_which_blobs_are_kept_from_their_rows_alone() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    let kept_row_no_keep_call_counted = super::kept_key(4, &id(1));
    retention
        .db
        .put(kept_row_no_keep_call_counted, Vec::new())
        .unwrap();
    assert_eq!(due(&retention, 5), vec![id(1)]);
}

#[test]
fn a_block_waits_for_the_claim_in_hand_and_no_later_claim_takes_a_blob_it_names() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    let (in_hand, still_due) = (id(1), id(2));
    retention.keep(&[in_hand], 1).unwrap();
    retention.keep(&[still_due], 2).unwrap();
    let nothing = |_: &[BlobId]| Ok(BTreeSet::new());
    retention.committed(2, Arc::new(nothing));
    let claim = retention.claim(1, &[]).unwrap().unwrap();
    std::thread::scope(|block| {
        block.spawn(|| retention.naming(BTreeSet::from([in_hand, still_due])));
        while !retention.index().waited {
            std::thread::yield_now();
        }
        assert!(
            due(&retention, 2).is_empty(),
            "the next claim takes none of what a waiting block names"
        );
        drop(claim);
    });
}
