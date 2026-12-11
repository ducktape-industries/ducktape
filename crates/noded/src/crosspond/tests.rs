use std::path::Path;

use super::*;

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

fn opened(dir: &Path) -> Closes<u64> {
    Closes::load(History::open(dir).unwrap(), std::num::NonZeroUsize::MIN).unwrap()
}

fn closes(dir: &Path, epochs: &[u64]) -> Closes<u64> {
    let closes = opened(dir);
    for epoch in epochs {
        closes.keep(closed(*epoch)).unwrap();
    }
    closes
}

fn epochs(closes: &Closes<u64>) -> Vec<u64> {
    let mut epochs: Vec<u64> = closes
        .newest_first()
        .iter()
        .map(|closed| closed.epoch)
        .collect();
    epochs.reverse();
    epochs
}

fn heights(closes: &Closes<u64>) -> Vec<u64> {
    let mut heights: Vec<u64> = closes
        .newest_first()
        .iter()
        .map(|closed| closed.height)
        .collect();
    heights.reverse();
    heights
}

#[test]
fn every_kept_record_is_read_back_whole_when_the_node_opens_its_history_again() {
    let dir = tempfile::tempdir().unwrap();
    drop(closes(dir.path(), &[3, 1, 2]));
    let reopened = opened(dir.path());
    assert_eq!(epochs(&reopened), [1, 2, 3]);
    for epoch in [1, 2, 3] {
        let height = closed(epoch).height;
        assert_eq!(reopened.at(height).as_deref(), Some(&closed(epoch)));
    }
}

#[test]
fn a_record_forgotten_stays_forgotten_when_the_node_opens_again() {
    let dir = tempfile::tempdir().unwrap();
    let closes = closes(dir.path(), &[1, 2, 3, 4]);
    closes.forget_before(closed(3).height).unwrap();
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
    assert_eq!(closes.at(7).as_deref(), Some(&closed(1)));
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

#[test]
fn a_renamed_program_is_proven_under_its_places_root_and_size() {
    let closed = Closed {
        epoch: 2,
        height: 15,
        roots: vec![
            (host::NETWORK.to_owned(), Root([1; 32])),
            ("voice".to_owned(), Root([2; 32])),
        ],
        sizes: BTreeMap::from([(host::NETWORK.to_owned(), 40), ("voice".to_owned(), 9)]),
        validators: vec![vec![2; 32]],
    };
    let place_of = |program: &str| match program {
        "speech" => Some("voice".to_owned()),
        "voice" => None,
        other => Some(other.to_owned()),
    };
    assert_eq!(
        logged_as(&closed, &place_of, "speech").ok(),
        Some(("voice".to_owned(), 9))
    );
    let (roots, _) =
        light::roots::open(&closed.programs().ok().unwrap(), &[host::NETWORK, "voice"]).unwrap();
    let voice = roots.iter().find(|(_, root)| root.program == "voice");
    assert_eq!(
        voice.map(|(_, root)| (root.root, root.size)),
        Some((Root([2; 32]), 9))
    );
    assert!(matches!(
        logged_as(&closed, &place_of, "voice"),
        Err(Unbuilt::Unrooted(15, _))
    ));
    assert!(matches!(
        logged_as(&closed, &place_of, "chat"),
        Err(Unbuilt::Unsized(15, _))
    ));
}

fn stamp(height: u64) -> Opened {
    Opened {
        height,
        block: vec![height as u8],
        certificate: Vec::new(),
    }
}

fn viewed(closes: &Closes<u64>, heights: &[u64]) {
    for height in heights {
        closes.hold_back(inside(3, *height));
        closes.view_at(*height, Some(height * 10));
    }
}

#[test]
fn a_stamped_close_is_the_newest_with_its_own_view_and_the_views_before_it_go() {
    let dir = tempfile::tempdir().unwrap();
    let closes = opened(dir.path());
    viewed(&closes, &[17, 18, 19]);
    assert!(closes.newest().is_none());
    assert!(closes.open(stamp(18)).unwrap());
    let newest = closes.newest().unwrap();
    assert_eq!(newest.closed.height, 18);
    assert_eq!(newest.opened.height, 18);
    assert_eq!(newest.view, 180);
    let waiting: Vec<u64> = closes.views().keys().copied().collect();
    assert_eq!(waiting, [19]);
}

#[test]
fn a_held_close_stays_whole_after_a_later_stamp_replaces_the_newest() {
    let dir = tempfile::tempdir().unwrap();
    let closes = opened(dir.path());
    viewed(&closes, &[17, 18]);
    assert!(closes.open(stamp(17)).unwrap());
    let held = closes.newest().unwrap();
    assert!(closes.open(stamp(18)).unwrap());
    closes.forget_before(18).unwrap();
    assert!(closes.at(17).is_none());
    assert_eq!(closes.newest().unwrap().closed.height, 18);
    let whole = (held.closed.height, held.opened.height, held.view);
    assert_eq!(whole, (17, 17, 170));
}

#[test]
fn a_stamp_of_a_height_the_node_took_no_view_of_leaves_the_newest_close_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let closes = opened(dir.path());
    viewed(&closes, &[17]);
    closes.hold_back(inside(3, 18));
    closes.view_at(18, None);
    assert!(closes.open(stamp(17)).unwrap());
    assert!(closes.open(stamp(18)).unwrap());
    assert_eq!(closes.newest().unwrap().closed.height, 17);
}

#[test]
fn withdrawing_lets_go_of_every_view_the_closes_hold() {
    let dir = tempfile::tempdir().unwrap();
    let history = History::open(dir.path()).unwrap();
    let closes: Closes<Arc<()>> = Closes::load(history, std::num::NonZeroUsize::MIN).unwrap();
    let view = Arc::new(());
    for height in [17, 18] {
        closes.hold_back(inside(3, height));
        closes.view_at(height, Some(view.clone()));
    }
    assert!(closes.open(stamp(17)).unwrap());
    assert_eq!(Arc::strong_count(&view), 3);
    closes.withdraw();
    assert_eq!(Arc::strong_count(&view), 1);
    assert!(closes.newest().is_none());
}
