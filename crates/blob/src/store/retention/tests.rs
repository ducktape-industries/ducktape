use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use abi::{BlobId, HashKind};

use super::{Blobs, Lingering, Mark, Retention};
use crate::store::sweep_tests::{bytes, names, put};
use crate::store::{Result, SWEEP_PAGE, on_disk, on_index_read};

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
        let mut marks = Vec::new();
        for id in ids {
            marks.extend(self.released(id)?.map(|released| Mark {
                released,
                id: *id,
                weighs: None,
            }));
        }
        self.unmark(&marks)
    }
}

fn id(n: u8) -> BlobId {
    crate::id_of(HashKind::Sha256, &crate::frame("part", &[n]).unwrap()).unwrap()
}

fn opened(dir: &tempfile::TempDir) -> Retention {
    Retention::open(dir.path()).unwrap()
}

fn sorted(mut ids: Vec<BlobId>) -> Vec<BlobId> {
    ids.sort();
    ids
}

fn due(retention: &Retention, height: u64) -> Vec<BlobId> {
    let mut index = retention.index();
    let lapsed = index.lapse(height);
    let to = index.due_below(height);
    drop(index);
    retention.unsign(&lapsed).unwrap();
    let marks = retention.first(to, usize::MAX, |_| true).unwrap().1;
    marks.into_iter().map(|mark| mark.id).collect()
}

/// Claims what is due, as `meanwhile` runs between the read of the marks and their taking.
fn claimed(blobs: &Blobs, meanwhile: impl FnOnce(&Blobs) + 'static) -> Vec<BlobId> {
    let mut lands = Some((blobs.clone(), meanwhile));
    on_index_read(move || {
        if let Some((blobs, meanwhile)) = lands.take() {
            assert!(blobs.retention().unlocked(), "the marks are held");
            meanwhile(&blobs);
        }
    });
    let claim = blobs.retention().claim(SWEEP_PAGE, &[]).unwrap();
    claim.map_or(Vec::new(), |claim| claim.asked().unwrap().1)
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
        let (key, value) = row.unwrap();
        let mark = super::marked(&key, &value).unwrap();
        *kept.entry(mark.released).or_default() += 1;
    }
    kept.into_iter().collect()
}

fn signed(retention: &Retention) -> Vec<(u64, u64)> {
    let index = retention.index();
    let held = index.signed.iter();
    held.map(|(lapses_past, from)| (*from, *lapses_past))
        .collect()
}

fn hold_rows(retention: &Retention) -> Vec<(u64, u64)> {
    let holds = (&[super::HOLD][..], &[super::HOLD + 1][..]);
    let rows = retention.db.iter(Some(holds.0), Some(holds.1), false);
    rows.unwrap()
        .map(|row| super::hold_of(&row.unwrap().0).unwrap())
        .collect()
}

/// Every mark below the newest block weighed, as the sweep leaves them, and the bytes counted.
fn weighed(blobs: &Blobs) -> u64 {
    let retention = blobs.retention();
    while !retention.weigh(2, |id| blobs.weighs(id)).unwrap() {}
    retention.index().weighed.bytes
}

fn weights(blobs: &Blobs, ids: &[BlobId]) -> u64 {
    ids.iter().map(|id| blobs.weighs(id).unwrap()).sum()
}

fn part(blobs: &Blobs, n: u64) -> BlobId {
    put(blobs, &bytes(n))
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
fn a_block_waits_for_the_blob_in_hand_alone_and_no_claim_takes_one_it_names() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    let claimed = [id(1), id(2), id(3)];
    let [in_hand, not_come_to, last] = claimed;
    let still_due = id(4);
    retention.keep(&claimed, 1).unwrap();
    retention.keep(&[still_due], 2).unwrap();
    let nothing = |_: &[BlobId]| Ok(BTreeSet::new());
    retention.committed(2, Arc::new(nothing));
    let mut claim = retention.claim(claimed.len(), &[]).unwrap().unwrap();
    let mut going = claim.going(&claimed);
    assert_eq!(going.next(), Some(&in_hand));
    retention.naming(BTreeSet::from([not_come_to]));
    let (waited, next_claim, went_on) = std::thread::scope(|threads| {
        let block = threads.spawn(|| retention.naming(BTreeSet::from([in_hand, still_due])));
        while !retention.index().waited && !block.is_finished() {
            std::thread::yield_now();
        }
        let waited = !block.is_finished();
        (waited, due(&retention, 2), going.next())
    });
    assert!(waited, "the block waits for the one in hand");
    assert_eq!(next_claim, [last], "no claim takes what a block names");
    assert_eq!(went_on, Some(&last), "the block took back the second");
    assert_eq!(going.next(), None);
    drop(going);
    claim.unmark().unwrap();
    retention.committed(3, Arc::new(nothing));
    assert_eq!(due(&retention, 3), vec![not_come_to, still_due]);
}

#[test]
fn a_blob_taken_back_from_a_claim_counts_among_those_kept_again() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    let claimed = [id(1), id(2)];
    retention.keep(&claimed, 1).unwrap();
    let nothing = |_: &[BlobId]| Ok(BTreeSet::new());
    retention.committed(2, Arc::new(nothing));
    retention.weigh(claimed.len() + 1, |_| Ok(10)).unwrap();
    let mut claim = retention.claim_over(0, claimed.len()).unwrap().unwrap();
    assert_eq!(retention.index().weighed.bytes, 0);
    retention.naming(BTreeSet::from([claimed[1]]));
    assert_eq!(retention.index().weighed.bytes, 10);
    assert_eq!(claim.going(&claimed).count(), 1);
    claim.unmark().unwrap();
    assert_eq!(retention.index().weighed.bytes, 10);
    assert!(!retention.kept(&claimed[0]).unwrap());
    assert!(retention.kept(&claimed[1]).unwrap());
}

#[test]
fn a_blob_marked_again_at_the_same_height_once_a_claim_came_to_it_keeps_that_mark() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    let claimed = [id(1), id(2)];
    let [marked_again, left_alone] = claimed;
    let taken = || claimed.map(|id| retention.will_take(&id).unwrap());
    retention.keep(&claimed, 1).unwrap();
    retention.committed(1, names(&[]));
    let mut claim = retention.claim(claimed.len(), &[]).unwrap().unwrap();
    assert_eq!(taken(), [true, true]);
    assert_eq!(claim.going(&claimed).count(), claimed.len());
    assert_eq!(taken(), [false, false]);
    retention.keep(&[marked_again], 1).unwrap();
    assert_eq!(taken(), [true, false]);
    claim.unmark().unwrap();
    assert_eq!(taken(), [true, false]);
    assert!(!retention.kept(&left_alone).unwrap());
    assert!(retention.kept(&marked_again).unwrap());
    assert_eq!(due(&retention, 1), [marked_again]);
}

#[test]
fn a_blob_marked_again_at_the_same_height_as_a_claim_drops_its_mark_keeps_that_mark() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::open(dir.path()).unwrap();
    let released = id(1);
    blobs.retention().keep(&[released], 1).unwrap();
    blobs.retention().committed(1, names(&[]));
    let mut claim = blobs.retention().claim(1, &[]).unwrap().unwrap();
    assert_eq!(claim.going(&[released]).count(), 1);
    let mut lands = Some(blobs.clone());
    on_disk(move |_| {
        if let Some(blobs) = lands.take() {
            blobs.retention().keep(&[released], 1).unwrap();
        }
    });
    claim.unmark().unwrap();
    assert!(blobs.retention().kept(&released).unwrap());
    assert_eq!(due(blobs.retention(), 1), [released]);
}

#[test]
fn a_claim_reads_the_marks_beside_a_block_that_marks_names_and_holds() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::open(dir.path()).unwrap();
    let retention = blobs.retention();
    let [left_alone, marked_again, named] = [id(1), id(2), id(3)];
    let ids = [left_alone, marked_again, named];
    retention.keep(&ids, 1).unwrap();
    retention.committed(2, names(&[]));
    let taken = claimed(&blobs, move |blobs| {
        blobs.retention().keep(&[marked_again], 2).unwrap();
        blobs.retention().naming(BTreeSet::from([named]));
    });
    assert_eq!(taken, [left_alone]);
    retention.committed(2, names(&[]));
    assert_eq!(sorted(due(retention, 2)), sorted(ids.to_vec()));
    let taken = claimed(&blobs, |blobs| std::mem::forget(blobs.hold(0, u64::MAX)));
    assert!(taken.is_empty(), "a hold keeps what the claim only read");
}

#[test]
fn a_mark_that_lands_as_a_claim_reads_none_is_read_by_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::open(dir.path()).unwrap();
    blobs.retention().committed(2, names(&[]));
    let late = id(1);
    let taken = claimed(&blobs, move |blobs| {
        blobs.retention().keep(&[late], 1).unwrap()
    });
    assert!(taken.is_empty());
    assert_eq!(due(blobs.retention(), 2), [late]);
}

#[test]
fn the_holds_that_lapse_past_one_block_are_one_row_from_the_lowest() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    for (from, lapses_past) in [(9, 300), (4, 300), (7, 300), (4, 300), (6, 301)] {
        assert_eq!(retention.hold_until(from, lapses_past).unwrap(), from);
    }
    assert_eq!(signed(&retention), vec![(4, 300), (6, 301)]);
    assert_eq!(hold_rows(&retention), vec![(4, 300), (6, 301)]);
}

#[test]
fn holds_an_older_build_wrote_for_one_block_become_the_lowest_at_the_next_open() {
    let dir = tempfile::tempdir().unwrap();
    let retention = opened(&dir);
    for from in [3, 8, 5] {
        let row = super::hold_key(from, 40);
        retention.db.put(row, Vec::new()).unwrap();
    }
    drop(retention);
    let reopened = opened(&dir);
    assert_eq!(signed(&reopened), vec![(3, 40)]);
    assert_eq!(hold_rows(&reopened), vec![(3, 40)]);
}

#[test]
fn each_kept_blob_is_weighed_once_whatever_is_marked_again_and_however_often_it_opens() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::open(dir.path()).unwrap();
    let ids: Vec<BlobId> = (1..=5).map(|n| part(&blobs, n)).collect();
    let retention = blobs.retention();
    retention.hold_until(0, 100).unwrap();
    retention.keep(&ids[..3], 1).unwrap();
    retention.keep(&ids[3..4], 2).unwrap();
    retention.committed(2, names(&[]));
    assert_eq!(
        weighed(&blobs),
        weights(&blobs, &ids[..3]),
        "the newest block may still mark more, so what it released waits"
    );
    retention.keep(&[ids[0], ids[4]], 3).unwrap();
    assert_eq!(weighed(&blobs), weights(&blobs, &ids[1..3]));
    retention.committed(4, names(&[]));
    assert_eq!(weighed(&blobs), weights(&blobs, &ids));
    drop(blobs);
    let reopened = Blobs::open(dir.path()).unwrap();
    reopened.retention().committed(4, names(&[]));
    assert_eq!(weighed(&reopened), weights(&reopened, &ids));
}

#[test]
fn a_mark_that_lands_below_the_newest_block_counts_from_that_block() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::open(dir.path()).unwrap();
    let retention = blobs.retention();
    retention.hold_until(0, 100).unwrap();
    retention.committed(5, names(&[]));
    assert_eq!(weighed(&blobs), 0);
    let late = part(&blobs, 1);
    retention.keep(&[late], 2).unwrap();
    assert_eq!(kept_at(retention), vec![(5, 1)]);
    retention.committed(6, names(&[]));
    assert_eq!(weighed(&blobs), weights(&blobs, &[late]));
}

#[test]
fn a_claim_that_ends_with_its_marks_leaves_their_bytes_counted() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::open(dir.path()).unwrap();
    let ids: Vec<BlobId> = (1..=3).map(|n| part(&blobs, n)).collect();
    let retention = blobs.retention();
    retention.hold_until(0, 100).unwrap();
    retention.keep(&ids, 1).unwrap();
    retention.committed(2, names(&[]));
    let whole = weighed(&blobs);
    let claim = retention.claim_over(0, SWEEP_PAGE).unwrap().unwrap();
    assert_eq!((claim.len(), retention.index().weighed.bytes), (3, 0));
    drop(claim);
    assert_eq!(weighed(&blobs), whole, "nothing it had in hand left");
    let claim = retention.claim_over(0, SWEEP_PAGE).unwrap().unwrap();
    claim.unmark().unwrap();
    assert_eq!(weighed(&blobs), 0);
}

#[test]
fn a_hold_is_told_how_far_back_it_reaches_and_when_blobs_it_kept_leave() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::open(dir.path()).unwrap();
    let ids: Vec<BlobId> = (1..=4).map(|n| part(&blobs, n)).collect();
    let retention = blobs.retention();
    let mut let_go = retention.let_go();
    assert_eq!(retention.hold_until(0, 100).unwrap(), 0);
    for (id, height) in ids.iter().zip(1..) {
        retention.keep(&[*id], height).unwrap();
    }
    retention.committed(5, names(&[]));
    let all = weighed(&blobs);
    let room = all - 1;
    let claim = retention.claim_over(room, SWEEP_PAGE).unwrap().unwrap();
    assert_eq!(claim.len(), 1, "the oldest alone brings the rest within");
    claim.unmark().unwrap();
    assert!(let_go.has_changed().unwrap());
    assert_eq!(*let_go.borrow_and_update(), 1);
    assert_eq!(retention.hold_until(0, 101).unwrap(), 1);
    assert_eq!(retention.hold_until(3, 101).unwrap(), 3);
    assert!(retention.claim_over(room, SWEEP_PAGE).unwrap().is_none());
    retention.opened(3);
    assert_eq!(*let_go.borrow_and_update(), 3, "a state taken whole");
    drop(blobs);
    let reopened = opened(&dir);
    reopened.opened(5);
    let reaches = |from| reopened.hold_until(from, 102).unwrap();
    assert_eq!(reaches(0), 5, "an earlier process may have deleted these");
    assert_eq!(reaches(6), 6);
}

#[test]
fn what_lingers_is_told_with_the_height_its_lowest_hold_keeps_from() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::open(dir.path()).unwrap();
    let ids: Vec<BlobId> = (1..=3).map(|n| part(&blobs, n)).collect();
    let retention = blobs.retention();
    assert_eq!(retention.lingering(), Lingering::default());
    let oldest = blobs.hold(2, u64::MAX);
    let _newer = blobs.hold(4, u64::MAX);
    for (id, height) in ids.iter().zip(3..) {
        retention.keep(&[*id], height).unwrap();
    }
    retention.committed(6, names(&[]));
    let bytes = weighed(&blobs);
    let told = |held_from| Lingering { bytes, held_from };
    assert_eq!(bytes, weights(&blobs, &ids));
    assert_eq!(retention.lingering(), told(Some(2)));
    drop(oldest);
    assert_eq!(retention.lingering(), told(Some(4)));
    assert_eq!(retention.hold_until(1, 9).unwrap(), 1);
    assert_eq!(retention.lingering(), told(Some(1)));
    retention.committed(10, names(&[]));
    assert_eq!(
        retention.lingering(),
        told(Some(4)),
        "the signed one lapsed"
    );
}
