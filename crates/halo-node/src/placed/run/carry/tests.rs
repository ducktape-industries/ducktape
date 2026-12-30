// What the carrier decides for a frame its node took: it stays carried while taken, held or aged, any
// other refusal drops it, and at a head each frame it carries is looked up by itself and nothing else.
use abi::chain::Tip;
use abi::reason;
use abi::role::halo::SUBMIT_LANDED;
use chain_frame::frame::Signing as _;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;

use super::*;
use crate::placed::counting::{Counting, Whose};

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
    counted(&Counting::default(), carrying, carried)
}

fn counted(counting: &Counting, carrying: &Carrying, carried: &Carried) -> oneshot::Receiver<Fate> {
    let (run, fate) = oneshot::channel();
    let landing = counting.asker("model").asks(SUBMIT_LANDED);
    carrying.take(carried.clone(), Submitter { run, landing });
    fate
}

fn refusal() -> Refusal {
    Refusal::new(reason::UNAUTHORIZED, "no such key")
}

fn lost(fate: &mut oneshot::Receiver<Fate>) -> String {
    let fate = fate.try_recv().expect("the run is told");
    fate.expect_err("no block is known to hold its op")
}

async fn asked_at_a_head(carrying: &Carrying) -> Vec<u64> {
    let asked = Mutex::new(Vec::new());
    let placed = |held: &Carried| {
        asked.lock().unwrap().push(held.anchored());
        async { Ok(Placing::Landable) }
    };
    let placings = placed_each(carrying.every(), placed).await;
    let anchors: Vec<u64> = placings.iter().map(|(held, _)| held.anchored()).collect();
    assert_eq!(anchors, *asked.lock().unwrap());
    anchors
}

#[tokio::test]
async fn a_halo_that_carries_nothing_asks_its_node_nothing_at_a_head() {
    let carrying = Carrying::default();
    assert_eq!(asked_at_a_head(&carrying).await, [0; 0]);
    let landed = taken(10);
    let _fate = submitted(&carrying, &landed);
    carrying.let_go(&landed.id(), &Ok(()));
    assert_eq!(asked_at_a_head(&carrying).await, [0; 0]);
}

#[tokio::test]
async fn a_head_asks_once_for_each_frame_carried_and_for_no_other() {
    let carrying = Carrying::default();
    let _fates = [
        submitted(&carrying, &taken(10)),
        submitted(&carrying, &taken(20)),
    ];
    let mut asked = asked_at_a_head(&carrying).await;
    asked.sort_unstable();
    assert_eq!(asked, [10, 20]);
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
fn an_op_waits_for_a_block_until_it_is_told_its_fate_whether_its_run_still_goes_or_not() {
    let (carrying, counting) = (Carrying::default(), Counting::default());
    let landings = || {
        let asked = counting.asked(Whose::Everyones).remove(0);
        assert_eq!(asked.ask, SUBMIT_LANDED);
        (asked.waiting, asked.answered, asked.refused)
    };
    let (held, lost) = (taken(10), taken(20));
    drop(counted(&counting, &carrying, &held));
    let _fate = counted(&counting, &carrying, &lost);
    assert_eq!(landings(), (2, 0, 0));
    signed_again(&carrying, held, taken(300).frame);
    assert_eq!(landings(), (2, 0, 0));
    in_block(&carrying, &taken(300), 301);
    assert_eq!(landings(), (1, 1, 0));
    dropped(&carrying, &lost, &refusal());
    assert_eq!(landings(), (0, 2, 1));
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
