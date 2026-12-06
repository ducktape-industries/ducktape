// What the carrier decides for a frame its node took: it stays carried while taken, held or aged,
// any other refusal drops it, and once no block can carry it a block lets it go or it is signed again.
use abi::chain::Tip;
use abi::reason;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use node_client::wire::Tx;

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

fn head(height: u64) -> Head {
    Head {
        height,
        id: [0; 32],
        time: height,
    }
}

fn anchors(frames: Vec<Carried>) -> Vec<u64> {
    let mut anchors: Vec<u64> = frames
        .iter()
        .map(|carried| carried.frame.body.submission().anchor.height)
        .collect();
    anchors.sort_unstable();
    anchors
}

#[test]
fn a_frame_is_settled_only_by_a_head_newer_than_its_anchor_window() {
    let carrying = Carrying::default();
    carrying.take(taken(10));
    carrying.take(taken(20));
    assert!(carrying.unlandable_at(&head(10 + ANCHOR_WINDOW)).is_empty());
    assert_eq!(anchors(carrying.unlandable_at(&head(11 + ANCHOR_WINDOW))), [10]);
    assert_eq!(anchors(carrying.unlandable_at(&head(21 + ANCHOR_WINDOW))), [10, 20]);
    assert_eq!(anchors(carrying.every()), [10, 20]);
}

#[test]
fn a_frame_let_go_is_neither_sent_nor_settled_again() {
    let carrying = Carrying::default();
    let first = taken(10);
    carrying.take(first.clone());
    carrying.take(taken(20));
    carrying.let_go(&first.id());
    assert_eq!(anchors(carrying.every()), [20]);
    assert!(carrying.unlandable_at(&head(11 + ANCHOR_WINDOW)).is_empty());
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

fn located(height: u64) -> Located {
    let tx = Tx {
        hash: [7; 32],
        signer: Vec::new(),
        anchor: Tip {
            height: 3,
            id: [0; 32],
        },
        target: "model".into(),
        size: 0,
        payload: None,
        receipt: None,
    };
    Located {
        height,
        position: 0,
        time: 0,
        tx,
    }
}

#[test]
fn an_unlandable_frame_a_block_holds_is_let_go_one_none_holds_is_signed_again() {
    assert!(matches!(settled(Ok(Some(located(9)))), Settled::InBlock(9)));
    assert!(matches!(settled(Ok(None)), Settled::InNoBlock));
    let unread = Refusal::new(reason::WRONG_STATE, "no");
    let Settled::Unread(told) = settled(Err(unread.clone())) else {
        panic!("a refused lookup is unread");
    };
    assert_eq!(told, unread);
}
