use std::path::Path;

use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::simplex::types::{Finalization, Finalize, Proposal};
use commonware_consensus::types::{Epoch, Round, View};
use commonware_cryptography::certificate::Signers;
use commonware_cryptography::{Digestible as _, Hasher as _, Sha256, Signer as _, ed25519};
use commonware_utils::ordered::Set;
use futures::FutureExt as _;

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

fn finalized(block: &Block) -> Certificate {
    let key = ed25519::PrivateKey::from_seed(1);
    let seats = Set::try_from(vec![key.public_key()]).unwrap();
    let roster = consensus::Roster::new(b"sample".to_vec(), Some(key), |_| None);
    roster.seat(3, seats);
    let scheme = roster.scheme(3).unwrap();
    let round = Round::new(Epoch::new(3), View::new(1));
    let proposal = Proposal::new(round, View::new(0), block.digest());
    let vote: Finalize<Scheme, node::Digest> = Finalize::sign(&scheme, proposal.clone()).unwrap();
    let signers = Signers::new(1, [vote.attestation.signer]).unwrap();
    Finalization {
        proposal,
        certificate: ed25519::certificate::Certificate {
            signers,
            signatures: vec![vote.attestation.signature],
        },
    }
}

fn stamping(height: u64, stamped: Option<u64>) -> Block {
    let parent = host::Tip {
        height: height - 1,
        id: [0; 32],
    };
    let mut block = Block::next(parent, 0, Vec::new());
    if let Some(height) = stamped {
        let root = [height as u8; 32];
        block.settle(node::Settled { height, root });
    }
    block
}

#[test]
fn a_final_block_opens_the_close_it_stamps_before_the_node_has_a_close_of_its_own_height() {
    let dir = tempfile::tempdir().unwrap();
    let closes = opened(dir.path());
    viewed(&closes, &[17]);
    let block = stamping(18, Some(17));
    let certificate = finalized(&block);
    let (closed, opening) = closes.opened_by(&block, &certificate).unwrap().unwrap();
    assert_eq!((closed.height, opening.height), (17, 17));
    assert_eq!(opening.block, block.encode().to_vec());
    assert_eq!(opening.certificate, certificate.encode().to_vec());
    let newest = closes.newest().unwrap();
    assert_eq!((newest.closed.height, newest.view), (17, 170));
}

#[test]
fn a_headed_block_opens_its_close_with_its_heading_alone_and_no_byte_of_what_it_carries() {
    let dir = tempfile::tempdir().unwrap();
    let closes = opened(dir.path());
    viewed(&closes, &[17]);
    let mut block = stamping(18, Some(17));
    let said = b"what somebody wrote";
    let holds_it = |bytes: &[u8]| bytes.windows(said.len()).any(|run| run == said);
    block.form = node::Form::Headed;
    block.frames.insert(0, said.repeat(4_000).into());
    assert!(holds_it(&block.encode()));
    let certificate = finalized(&block);
    let (_, opening) = closes.opened_by(&block, &certificate).unwrap().unwrap();
    assert_eq!(Sha256::hash(&[&opening.block]), block.digest());
    let (kept, newest) = (closes.opening(17).unwrap(), closes.newest().unwrap());
    for proven_with in [&opening, &kept, &newest.opened] {
        assert!(proven_with.block.len() < 200, "{}", proven_with.block.len());
        assert!(!holds_it(&proven_with.block));
        assert!(!holds_it(&proven_with.certificate));
    }
}

#[test]
fn a_late_stamp_opens_the_close_it_names_and_leaves_the_later_ones_to_be_stamped() {
    let dir = tempfile::tempdir().unwrap();
    let closes = opened(dir.path());
    viewed(&closes, &[16, 17, 18]);
    let late = stamping(19, Some(17));
    let (closed, _) = closes.opened_by(&late, &finalized(&late)).unwrap().unwrap();
    assert_eq!(closed.height, 17);
    let next = stamping(20, Some(18));
    assert!(
        closes
            .opened_by(&next, &finalized(&next))
            .unwrap()
            .is_some()
    );
    assert_eq!(closes.newest().unwrap().closed.height, 18);
}

#[test]
fn a_block_that_stamps_nothing_or_a_close_the_node_never_held_opens_none() {
    let dir = tempfile::tempdir().unwrap();
    let closes = opened(dir.path());
    viewed(&closes, &[17]);
    for block in [stamping(18, None), stamping(18, Some(16))] {
        let opened = closes.opened_by(&block, &finalized(&block)).unwrap();
        assert!(opened.is_none());
    }
    assert!(closes.newest().is_none());
}

#[test]
fn an_epoch_close_a_restarted_node_kept_opens_by_the_block_it_is_given_again() {
    let dir = tempfile::tempdir().unwrap();
    drop(closes(dir.path(), &[3]));
    let reopened = opened(dir.path());
    let block = stamping(24, Some(23));
    for _ in 0..2 {
        let opened = reopened.opened_by(&block, &finalized(&block)).unwrap();
        assert_eq!(opened.unwrap().0.height, 23);
    }
    assert_eq!(reopened.newest_opened().unwrap().0.height, 23);
}

#[test]
fn a_reader_waits_for_a_close_at_its_floor_and_hears_it_as_it_is_opened() {
    let dir = tempfile::tempdir().unwrap();
    let closes = opened(dir.path());
    viewed(&closes, &[17, 18]);
    assert!(closes.open(stamp(17)).unwrap());
    let held = closes.reaching(Some(17), 18).now_or_never().unwrap();
    assert_eq!(held.unwrap().closed.height, 17);
    let mut waiting = Box::pin(closes.reaching(Some(18), 18));
    assert!(waiting.as_mut().now_or_never().is_none());
    assert!(closes.open(stamp(18)).unwrap());
    let reached = waiting.now_or_never().unwrap().unwrap();
    assert_eq!((reached.closed.height, reached.view), (18, 180));
}

#[test]
fn a_reader_that_names_no_floor_or_one_past_the_tip_is_answered_the_newest_close_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let closes = opened(dir.path());
    viewed(&closes, &[17]);
    assert!(closes.open(stamp(17)).unwrap());
    for floor in [None, Some(19)] {
        let answered = closes.reaching(floor, 18).now_or_never().unwrap();
        assert_eq!(answered.unwrap().closed.height, 17);
    }
}

#[test]
fn a_reader_of_a_node_that_holds_no_close_or_lets_it_go_waits_for_none() {
    let dir = tempfile::tempdir().unwrap();
    let closes = opened(dir.path());
    let unheld = closes.reaching(Some(17), 18).now_or_never().unwrap();
    assert!(unheld.is_none());
    viewed(&closes, &[17]);
    assert!(closes.open(stamp(17)).unwrap());
    let mut waiting = Box::pin(closes.reaching(Some(18), 18));
    assert!(waiting.as_mut().now_or_never().is_none());
    closes.withdraw();
    assert!(waiting.now_or_never().unwrap().is_none());
}
