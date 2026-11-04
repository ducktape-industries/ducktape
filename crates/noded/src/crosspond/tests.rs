use std::path::Path;

use super::*;
use crate::history::Durability;

fn closed(epoch: u64) -> Closed {
    Closed {
        epoch,
        height: epoch * 8 - 1,
        roots: vec![("crosspond".to_owned(), Root([epoch as u8; 32]))],
        sizes: BTreeMap::from([("crosspond".to_owned(), epoch * 3)]),
        validators: vec![vec![epoch as u8; 32]],
    }
}

fn inside(epoch: u64, height: u64) -> Closed {
    Closed {
        height,
        ..closed(epoch)
    }
}

fn opened(dir: &Path) -> Closes {
    Closes::load(
        History::open(dir, Durability::EachBlock).unwrap(),
        std::num::NonZeroUsize::MIN,
    )
    .unwrap()
}

fn closes(dir: &Path, epochs: &[u64]) -> Closes {
    let closes = opened(dir);
    for epoch in epochs {
        closes.keep(closed(*epoch)).unwrap();
    }
    closes
}

fn epochs(closes: &Closes) -> Vec<u64> {
    let mut epochs: Vec<u64> = closes
        .newest_first()
        .iter()
        .map(|closed| closed.epoch)
        .collect();
    epochs.reverse();
    epochs
}

fn heights(closes: &Closes) -> Vec<u64> {
    let mut heights: Vec<u64> = closes
        .newest_first()
        .iter()
        .map(|closed| closed.height)
        .collect();
    heights.reverse();
    heights
}

const ONE: NetworkId = [1; 32];
const TWO: NetworkId = [2; 32];

#[test]
fn a_record_goes_once_every_linked_network_holds_a_header_of_its_height_or_later() {
    let dir = tempfile::tempdir().unwrap();
    let closes = closes(dir.path(), &[1, 2, 3, 4]);
    closes.held(ONE, closed(3).height, [ONE, TWO]).unwrap();
    assert_eq!(epochs(&closes), [1, 2, 3, 4]);
    closes.held(TWO, closed(2).height, [ONE, TWO]).unwrap();
    assert_eq!(epochs(&closes), [2, 3, 4]);
    closes.held(TWO, closed(4).height, [ONE, TWO]).unwrap();
    assert_eq!(epochs(&closes), [3, 4]);
    assert_eq!(closes.of(3).map(|closed| closed.height), Some(23));
    assert_eq!(closes.of(2), None);
}

#[test]
fn no_record_goes_while_no_network_is_linked() {
    let dir = tempfile::tempdir().unwrap();
    let closes = closes(dir.path(), &[1, 2]);
    closes.held(ONE, closed(2).height, []).unwrap();
    assert_eq!(epochs(&closes), [1, 2]);
}

#[test]
fn every_kept_record_is_read_back_whole_when_the_node_opens_its_history_again() {
    let dir = tempfile::tempdir().unwrap();
    drop(closes(dir.path(), &[3, 1, 2]));
    let reopened = opened(dir.path());
    assert_eq!(epochs(&reopened), [1, 2, 3]);
    for epoch in [1, 2, 3] {
        assert_eq!(reopened.of(epoch).as_deref(), Some(&closed(epoch)));
    }
}

#[test]
fn a_record_dropped_once_every_link_holds_its_height_stays_dropped_when_the_node_opens_again() {
    let dir = tempfile::tempdir().unwrap();
    let closes = closes(dir.path(), &[1, 2, 3, 4]);
    closes.held(ONE, closed(3).height, [ONE]).unwrap();
    drop(closes);
    let reopened = opened(dir.path());
    assert_eq!(epochs(&reopened), [3, 4]);
    reopened.keep(closed(5)).unwrap();
    drop(reopened);
    assert_eq!(epochs(&opened(dir.path())), [3, 4, 5]);
}

#[test]
fn an_epoch_keeps_its_first_close_and_its_newest() {
    let dir = tempfile::tempdir().unwrap();
    let closes = closes(dir.path(), &[1]);
    for height in [8, 9, 11] {
        closes.keep(inside(1, height)).unwrap();
    }
    assert_eq!(heights(&closes), [7, 11]);
    assert_eq!(closes.of(1).map(|closed| closed.height), Some(7));
    assert_eq!(closes.at(11).as_deref(), Some(&inside(1, 11)));
    assert_eq!(closes.at(9), None);
    drop(closes);
    assert_eq!(heights(&opened(dir.path())), [7, 11]);
}

#[test]
fn the_block_after_a_close_is_its_opening_and_goes_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let closes = closes(dir.path(), &[1]);
    closes.keep(inside(1, 9)).unwrap();
    let after = |height| Opened {
        height,
        block: vec![height as u8],
        certificate: Vec::new(),
    };
    closes.open(after(9)).unwrap();
    closes.open(after(10)).unwrap();
    assert_eq!(closes.opening(10), None);
    assert_eq!(
        closes.newest_opened().map(|(closed, _)| closed.height),
        Some(9)
    );
    closes.keep(inside(1, 12)).unwrap();
    assert_eq!(closes.opening(9), None);
    assert_eq!(closes.newest_opened(), None);
    drop(closes);
    assert_eq!(heights(&opened(dir.path())), [7, 12]);
}

#[test]
fn a_stamped_close_is_kept_only_with_the_block_that_stamped_it() {
    let dir = tempfile::tempdir().unwrap();
    let closes = closes(dir.path(), &[1]);
    let stamping = |height: u64| Opened {
        height,
        block: vec![height as u8 + 2],
        certificate: Vec::new(),
    };
    closes.hold_back(inside(1, 9));
    closes.hold_back(inside(1, 10));
    assert!(!closes.open(stamping(8)).unwrap());
    assert_eq!(heights(&closes), [7]);
    assert!(closes.open(stamping(10)).unwrap());
    assert_eq!(heights(&closes), [7, 10]);
    assert_eq!(
        closes.opening(10).map(|opened| opened.block.clone()),
        Some(vec![12])
    );
    assert!(!closes.open(stamping(9)).unwrap());
}

#[test]
fn every_height_after_a_stamp_stays_for_a_later_one_and_every_earlier_one_goes() {
    let dir = tempfile::tempdir().unwrap();
    let closes = closes(dir.path(), &[1]);
    let stamping = |height: u64| Opened {
        height,
        block: vec![height as u8],
        certificate: Vec::new(),
    };
    closes.hold_back(inside(1, 9));
    closes.hold_back(inside(1, 10));
    closes.hold_back(inside(1, 11));
    closes.hold_back(inside(1, 12));
    assert!(closes.open(stamping(9)).unwrap());
    assert!(closes.open(stamping(11)).unwrap());
    assert!(!closes.open(stamping(10)).unwrap());
    assert!(closes.open(stamping(12)).unwrap());
    assert_eq!(heights(&closes), [7, 12]);
}
