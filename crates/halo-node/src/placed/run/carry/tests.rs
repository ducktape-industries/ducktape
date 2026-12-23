// What the carrier decides for a frame its node took: it stays carried while taken, held or aged, any
// other refusal drops it, a block read lets it go, and only a window read whole without it signs again.
use abi::chain::Tip;
use abi::reason;
use chain_frame::frame::Signing as _;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;

use super::*;

fn taken(anchored: u64) -> Carried {
    let anchor = Tip {
        height: anchored,
        id: [0; 32],
    };
    let op = anchored.to_le_bytes().to_vec();
    let key = PrivateKey::from_seed(1);
    let frame = Frame::sign(&key, b"duckpond", anchor, None, "model", op.clone());
    Carried {
        frame,
        program: "model".into(),
        op,
    }
}

fn submitted(carrying: &Carrying, carried: &Carried) -> oneshot::Receiver<Fate> {
    let (run, fate) = oneshot::channel();
    carrying.take(carried.clone(), run);
    fate
}

fn refusal() -> Refusal {
    Refusal::new(reason::UNAUTHORIZED, "no such key")
}

fn lost(fate: &mut oneshot::Receiver<Fate>) -> String {
    let fate = fate.try_recv().expect("the run is told");
    fate.expect_err("no block is known to hold its op")
}

fn head(height: u64) -> Head {
    Head {
        height,
        id: [0; 32],
        time: height,
    }
}

fn summary(carried: &Carried, height: u64) -> TxSummary {
    TxSummary {
        height,
        position: 0,
        time: height,
        hash: carried.id(),
        signer: Vec::new(),
        anchor: carried.frame.body.submission().anchor,
        target: "model".into(),
        size: 0,
        applied: Some(true),
    }
}

fn listed(txs: Vec<TxSummary>, lowest: u64) -> Listed {
    Listed {
        txs,
        lowest: Some(lowest),
    }
}

fn read_through(read: &mut Read, height: u64, txs: Vec<TxSummary>, lowest: u64) {
    let unread = read
        .unread(&head(height + 1))
        .expect("a newer head leaves blocks to read");
    read.took(unread, listed(txs, lowest));
}

#[test]
fn the_first_head_reads_one_anchor_window_back_and_each_later_head_reads_on_from_the_last() {
    let mut read = Read::default();
    let first = read.unread(&head(1000)).expect("nothing is read yet");
    assert_eq!(
        first,
        Unread {
            first: 1000 - ANCHOR_WINDOW,
            last: 999
        }
    );
    read.took(first, listed(Vec::new(), 1));
    assert_eq!(read.unread(&head(1000)), None);
    assert_eq!(
        read.unread(&head(1003)),
        Some(Unread {
            first: 1000,
            last: 1002
        })
    );
}

#[test]
fn a_carried_frame_a_read_block_holds_is_let_go_without_any_lookup() {
    let mut read = Read::default();
    let carried = taken(500);
    read_through(&mut read, 510, vec![summary(&carried, 505)], 1);
    assert_eq!(judged(&read, &carried), Judged::InBlock(505));
}

#[test]
fn a_frame_taken_after_the_block_holding_it_was_read_is_still_let_go() {
    let mut read = Read::default();
    let carried = taken(500);
    read_through(&mut read, 501, vec![summary(&carried, 501)], 1);
    read_through(&mut read, 600, Vec::new(), 1);
    read.forget_older_than_a_window();
    assert_eq!(judged(&read, &carried), Judged::InBlock(501));
}

#[test]
fn a_frame_stays_landable_until_the_last_block_that_could_hold_it_is_read() {
    let mut read = Read::default();
    let carried = taken(500);
    assert_eq!(judged(&read, &carried), Judged::Landable);
    read_through(&mut read, 500 + ANCHOR_WINDOW - 1, Vec::new(), 1);
    assert_eq!(judged(&read, &carried), Judged::Landable);
    read_through(&mut read, 500 + ANCHOR_WINDOW, Vec::new(), 1);
    assert_eq!(judged(&read, &carried), Judged::InNoBlock);
}

#[test]
fn a_frame_no_block_of_its_whole_window_holds_is_signed_again_even_when_read_in_one_late_pass() {
    let mut read = Read::default();
    let carried = taken(500);
    read_through(&mut read, 500, Vec::new(), 1);
    read_through(&mut read, 500 + ANCHOR_WINDOW + 40, Vec::new(), 1);
    assert_eq!(judged(&read, &carried), Judged::InNoBlock);
}

#[test]
fn a_frame_whose_window_holds_a_block_the_node_no_longer_lists_is_never_signed_again() {
    let mut read = Read::default();
    let carried = taken(500);
    read_through(&mut read, 400, Vec::new(), 1);
    read_through(&mut read, 2000, Vec::new(), 2000 - 1024);
    assert_eq!(
        read.span,
        Some(Span {
            from: 976,
            through: 2000
        })
    );
    assert_eq!(judged(&read, &carried), Judged::Unknown);
}

#[test]
fn a_frame_anchored_before_the_first_read_block_is_never_signed_again() {
    let mut read = Read::default();
    let carried = taken(100);
    read_through(&mut read, 110 + ANCHOR_WINDOW, Vec::new(), 1);
    assert_eq!(judged(&read, &carried), Judged::Unknown);
}

#[test]
fn a_listing_without_a_lowest_height_reads_nothing() {
    let mut read = Read::default();
    let unread = read.unread(&head(10)).expect("nothing is read yet");
    read.took(
        unread,
        Listed {
            txs: Vec::new(),
            lowest: None,
        },
    );
    assert_eq!(read.span, None);
    assert_eq!(read.unread(&head(10)), Some(unread));
}

#[test]
fn reading_keeps_one_anchor_window_of_landings_back_from_the_newest_block() {
    let mut read = Read::default();
    let old = taken(10);
    let recent = taken(800);
    read_through(
        &mut read,
        801,
        vec![summary(&old, 11), summary(&recent, 801)],
        1,
    );
    read_through(&mut read, 1000, Vec::new(), 1);
    read.forget_older_than_a_window();
    assert_eq!(
        read.span,
        Some(Span {
            from: 1000 - ANCHOR_WINDOW,
            through: 1000
        })
    );
    assert!(!read.landed.contains_key(&old.id()));
    assert_eq!(judged(&read, &recent), Judged::InBlock(801));
}

#[test]
fn a_frame_let_go_is_neither_sent_nor_settled_again() {
    let carrying = Carrying::default();
    let first = taken(10);
    let _fates = [
        submitted(&carrying, &first),
        submitted(&carrying, &taken(20)),
    ];
    carrying.let_go(&first.id(), &Ok(()));
    let anchors: Vec<u64> = carrying.every().iter().map(Carried::anchored).collect();
    assert_eq!(anchors, [20]);
}

#[test]
fn a_run_is_told_why_the_halo_let_go_of_a_frame_no_block_is_known_to_hold() {
    let carrying = Carrying::default();
    let refused = taken(10);
    let mut fate = submitted(&carrying, &refused);
    dropped(&carrying, &refused, &refusal());
    let why = lost(&mut fate);
    assert!(why.contains("no such key"), "{why}");
    let unjudged = taken(20);
    let mut fate = submitted(&carrying, &unjudged);
    unknown(&carrying, &[unjudged]);
    let why = lost(&mut fate);
    assert!(why.contains("unknown"), "{why}");
    assert!(carrying.every().is_empty());
}

#[test]
fn a_run_whose_frame_a_block_holds_is_told_it_landed_even_when_it_was_signed_again() {
    let carrying = Carrying::default();
    let first = taken(10);
    let mut fate = submitted(&carrying, &first);
    signed_again(&carrying, first, taken(300).frame);
    assert_eq!(fate.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    for again in carrying.every() {
        in_block(&carrying, &again, 301);
    }
    assert_eq!(fate.try_recv(), Ok(Ok(())));
}

#[test]
fn every_run_that_submitted_one_op_at_one_head_is_told_what_became_of_its_frame() {
    let carrying = Carrying::default();
    let op = taken(10);
    let mut first = submitted(&carrying, &op);
    let posting = carrying.every().remove(0);
    let mut second = submitted(&carrying, &op);
    assert_eq!(first.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    dropped(&carrying, &posting, &refusal());
    assert_eq!(lost(&mut first), lost(&mut second));
    let (mut first, mut second) = (submitted(&carrying, &op), submitted(&carrying, &op));
    in_block(&carrying, &op, 12);
    assert_eq!(first.try_recv(), Ok(Ok(())));
    assert_eq!(second.try_recv(), Ok(Ok(())));
}

#[test]
fn two_frames_of_one_op_signed_again_at_one_head_are_one_whose_fate_both_runs_are_told() {
    let carrying = Carrying::default();
    let (early, late) = (taken(10), taken(20));
    let mut first = submitted(&carrying, &early);
    let mut second = submitted(&carrying, &late);
    let again = taken(300);
    signed_again(&carrying, early, again.frame.clone());
    signed_again(&carrying, late, again.frame.clone());
    assert_eq!(carrying.every().len(), 1);
    dropped(&carrying, &again, &refusal());
    assert_eq!(lost(&mut first), lost(&mut second));
}

#[test]
fn a_frame_taken_held_or_aged_stays_carried_and_any_other_refusal_drops_it() {
    assert!(matches!(kept(Sent::Landed), Kept::Carrying));
    assert!(matches!(kept(Sent::AgedOut), Kept::Carrying));
    let refused = Refusal::new(reason::UNAUTHORIZED, "no");
    let Kept::Dropped(told) = kept(Sent::Refused(refused.clone())) else {
        panic!("a refusal that is neither held nor aged drops the frame");
    };
    assert_eq!(told, refused);
}
