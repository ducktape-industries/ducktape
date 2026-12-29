use abi::chain::Tip;
use chain_frame::block::{BLOCK_BYTES, Form, Settled};
use commonware_codec::Encode as _;
use commonware_consensus::types::{Epoch, View};
use commonware_cryptography::{Hasher as _, Sha256, Signer as _, ed25519};
use commonware_p2p::Refusal;

use super::*;

const ROUND: Round = Round::new(Epoch::new(0), View::new(7));

fn member(seed: u64) -> PublicKey {
    ed25519::PrivateKey::from_seed(seed).public_key()
}

fn frame(byte: u8) -> Bytes {
    Bytes::from(vec![byte; 100])
}

/// A block of one frame for each of these bytes.
fn block(bytes: &[u8]) -> Block {
    let parent = Tip {
        height: 1,
        id: [0; 32],
    };
    let frames = bytes.iter().map(|byte| frame(*byte).to_vec()).collect();
    Block::next(parent, 5, frames)
}

fn list(block: &Block) -> List {
    List::of(ROUND, block.digest(), block)
}

/// The one step taken, an ask, as the list it is of and the places it names.
fn asked(steps: Vec<Step>) -> (u64, Vec<u32>) {
    match steps.as_slice() {
        [Step::Ask { list, ask, .. }] => (*list, ask.places.clone()),
        other => panic!("{other:?} where one ask was due"),
    }
}

fn built(steps: Vec<Step>) -> Block {
    match steps.as_slice() {
        [Step::Built { block, .. }] => block.inner().clone(),
        other => panic!("{other:?} where a block was due"),
    }
}

/// Lists over a table in which the frames of `held` have arrived, and what holds them there.
fn over(held: &[u8]) -> (Lists, Arrived, Vec<Bytes>) {
    let arrived = Arrived::default();
    let kept = held.iter().map(|byte| arrived.keep(frame(*byte))).collect();
    (Lists::new(arrived.clone(), 2), arrived, kept)
}

fn arrives(lists: &mut Lists, byte: u8) -> Vec<Step> {
    let frame = frame(byte);
    let name = Sha256::hash(&[&frame]);
    lists.arrived(name, &frame)
}

fn credited(peer: &PublicKey, link: u64) -> Fate<PublicKey> {
    Fate::Credited {
        peer: peer.clone(),
        link,
        amount: 1,
    }
}

#[test]
fn a_list_whose_frames_have_all_arrived_is_the_block_at_once_with_nothing_asked() {
    let (mut lists, _, _kept) = over(&[1, 2, 3]);
    let mut whole = block(&[1, 2, 3, 2]);
    whole.settle(Settled {
        height: 1,
        root: [9; 32],
    });
    for form in [Form::Whole, Form::Headed] {
        whole.form = form;
        assert_eq!(built(lists.listed(member(1), list(&whole))), whole);
    }
}

#[test]
fn a_list_of_a_headings_lines_makes_no_block_though_it_has_the_blocks_id() {
    let (mut lists, _, _kept) = over(&[1]);
    let mut headed = block(&[1]);
    headed.form = Form::Headed;
    let heading = headed.heading();
    let line = Settled {
        height: 0,
        root: [0; 32],
    };
    let forged = List {
        round: ROUND,
        id: Sha256::hash(&[&heading]),
        head: block(&[]).encode(),
        parts: vec![Part::Whole(
            heading.slice(heading.len() - line.frame().len()..),
        )],
    };
    assert_eq!(forged.id, headed.digest());
    assert!(lists.listed(member(2), forged).is_empty());
    assert_eq!(built(lists.listed(member(1), list(&headed))), headed);
}

#[test]
fn what_a_list_lacks_is_asked_for_once_and_whichever_way_it_comes_makes_the_block() {
    let (mut lists, _, _kept) = over(&[1, 3]);
    let whole = block(&[1, 2, 3, 4]);
    let (number, places) = asked(lists.listed(member(1), list(&whole)));
    assert_eq!(places, [1, 3]);
    lists.sent(number, 1);
    assert!(lists.listed(member(1), list(&whole)).is_empty());
    assert!(lists.told(&credited(&member(1), 0)).is_empty());
    assert!(arrives(&mut lists, 4).is_empty());
    assert_eq!(built(arrives(&mut lists, 2)), whole);
    assert!(arrives(&mut lists, 2).is_empty());
}

#[test]
fn one_frame_two_lists_wait_for_goes_into_both() {
    let (mut lists, _, _kept) = over(&[1]);
    let (one, other) = (block(&[1, 2]), block(&[2, 1]));
    assert_eq!(asked(lists.listed(member(1), list(&one))).1, [1]);
    assert_eq!(asked(lists.listed(member(2), list(&other))).1, [0]);
    let steps = arrives(&mut lists, 2);
    let both = steps.iter().map(|step| match step {
        Step::Built { from, block, .. } => (from.clone(), block.inner().clone()),
        Step::Ask { .. } => panic!("nothing is lacking"),
    });
    let both: Vec<_> = both.collect();
    assert_eq!(both, [(member(1), one), (member(2), other)]);
}

#[test]
fn an_ask_whose_link_ended_is_asked_over_the_next_and_one_nobody_read_is_not() {
    let maker = member(1);
    let (mut lists, _, _kept) = over(&[1]);
    let (number, _) = asked(lists.listed(maker.clone(), list(&block(&[1, 2, 3]))));
    lists.sent(number, 1);
    let queued = |token, link| Fate::Queued {
        peer: maker.clone(),
        token,
        link,
    };
    assert!(lists.told(&queued(1, 0)).is_empty());
    assert!(arrives(&mut lists, 2).is_empty());
    let ended = Fate::Ended {
        peer: maker.clone(),
        link: 0,
    };
    let (again, lacking) = asked(lists.told(&ended));
    assert_eq!((again, lacking), (number, vec![2]));

    lists.unsent(number);
    assert!(lists.told(&credited(&member(2), 4)).is_empty());
    assert_eq!(asked(lists.told(&credited(&maker, 1))), (number, vec![2]));
    lists.sent(number, 2);
    assert!(lists.told(&credited(&maker, 1)).is_empty());

    let refused = |token, why| Fate::Refused {
        peer: maker.clone(),
        token,
        why,
    };
    assert_eq!(asked(lists.told(&refused(2, Refusal::NoLink))).0, number);
    lists.sent(number, 3);
    assert!(lists.told(&refused(3, Refusal::NoSubchannel)).is_empty());
    assert!(lists.told(&credited(&maker, 1)).is_empty());
}

#[test]
fn a_maker_that_answered_is_not_asked_again_and_the_block_still_waits_for_the_rest() {
    let (mut lists, _, _kept) = over(&[1]);
    let whole = block(&[1, 2]);
    let (number, _) = asked(lists.listed(member(1), list(&whole)));
    lists.sent(number, 1);
    lists.told(&Fate::Queued {
        peer: member(1),
        token: 1,
        link: 0,
    });
    lists.answered(&member(1), &whole.digest());
    let ended = Fate::Ended {
        peer: member(1),
        link: 0,
    };
    assert!(lists.told(&ended).is_empty());
    assert_eq!(built(arrives(&mut lists, 2)), whole);
}

#[test]
fn a_list_that_is_not_of_its_block_makes_none() {
    let maker = member(1);
    let (mut lists, _, _kept) = over(&[1, 2]);
    let whole = block(&[1, 2]);
    let listed = list(&whole);

    let mut another = listed.clone();
    another.id = block(&[2, 1]).digest();
    assert!(lists.listed(maker.clone(), another).is_empty());

    let mut longer = listed.clone();
    if let Part::Named { length, .. } = &mut longer.parts[0] {
        *length += 1;
    }
    assert!(lists.listed(maker.clone(), longer).is_empty());

    let mut carrying = listed.clone();
    carrying.head = whole.encode();
    assert!(lists.listed(maker.clone(), carrying).is_empty());

    let mut unread = listed.clone();
    unread.head = Bytes::from_static(b"no head");
    assert!(lists.listed(maker.clone(), unread).is_empty());

    assert_eq!(built(lists.listed(maker, listed)), whole);
}

#[test]
fn a_list_of_more_than_a_chain_carries_is_asked_nothing_about() {
    let (mut lists, _, _kept) = over(&[]);
    let mut swollen = list(&block(&[1, 2, 3]));
    for part in &mut swollen.parts {
        if let Part::Named { length, .. } = part {
            *length = (BLOCK_BYTES / 2) as u32;
        }
    }
    assert!(lists.listed(member(1), swollen).is_empty());
    assert!(lists.coming.is_empty());
}

#[test]
fn a_members_oldest_list_gives_way_to_its_newest_and_to_no_other_members() {
    let (mut lists, arrived, _kept) = over(&[]);
    let mut told = arrived.told();
    lists.listed(member(2), list(&block(&[9])));
    for byte in [1, 2, 3] {
        asked(lists.listed(member(1), list(&block(&[byte]))));
    }
    for byte in [1, 2, 9] {
        drop(arrived.keep(frame(byte)));
    }
    let mut steps = Vec::new();
    while let Ok((name, frame)) = told.try_recv() {
        steps.extend(lists.arrived(name, &frame));
    }
    let made = steps.iter().map(|step| match step {
        Step::Built { block, .. } => block.inner().clone(),
        Step::Ask { .. } => panic!("nothing is asked again"),
    });
    assert_eq!(made.collect::<Vec<_>>(), [block(&[2]), block(&[9])]);

    lists.track(&Set::default());
    assert!(lists.coming.is_empty());
    assert!(lists.of.is_empty());
    assert!(lists.wanted.is_empty());
}
