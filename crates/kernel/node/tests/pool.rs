use std::collections::HashMap;

use abi::Outcome;
use abi::Receipt;
use abi::Scheme;
use commonware_cryptography::{Signer as _, ed25519};
use host::{Submission, SubmissionId, Tip};
use keyscheme::testkit::{eth_key, eth_proof, eth_pubkey};
use node::block::{Filling, LACKED_BYTES};
use node::pool::{Before, Held, Order, Weights};
use node::{
    Block, Body, Checked, FRAME_NAMESPACE, Frame, Preconfirm, Signing as _, Source, Verified,
};

type Pool = node::pool::Pool<u64>;

const NETWORK: &[u8] = b"net";
const ALICE: u64 = 1;
const BOB: u64 = 2;
const CAROL: u64 = 3;
/// What every small frame weighs in a pool that counts nothing but frames.
const EACH: usize = 1 << 20;
const MIB: usize = 1 << 20;

fn tip(anchor: u64) -> Tip {
    Tip {
        height: anchor,
        id: [anchor as u8; 32],
    }
}

fn checked(signer: u64, anchor: u64, payload: &[u8]) -> Checked {
    let key = ed25519::PrivateKey::from_seed(signer);
    let frame = Frame::sign(&key, NETWORK, tip(anchor), None, "probe", payload.to_vec());
    node::admissible(frame.encode(), NETWORK).unwrap()
}

/// A pool one block's worth of which is `frames` small frames, and which so holds twice as many.
fn carrying(frames: usize) -> (Pool, Verified) {
    let verified = Verified::new(NETWORK);
    let weights = Weights {
        each: EACH,
        largest: frames * EACH + EACH / 2,
    };
    (Pool::new(verified.clone(), weights), verified)
}

fn empty() -> (Pool, Verified) {
    carrying(100)
}

fn applied() -> Receipt {
    Receipt {
        program: "probe".into(),
        outcome: Outcome::Applied { output: Vec::new() },
        events: Vec::new(),
        nested: Vec::new(),
    }
}

/// The member with this number, as the one a frame came from.
fn member(number: u64) -> Source {
    Source::Peer(ed25519::PrivateKey::from_seed(number).public_key())
}

fn admit(pool: &mut Pool, signer: u64, anchor: u64, payload: &[u8]) -> Submission {
    let checked = checked(signer, anchor, payload);
    pool.admit(checked.clone(), signer, member(0), Preconfirm::Off);
    checked.submission().clone()
}

/// Admits `n` small frames of `signer`, numbered from `from`, and answers their ids.
fn crowd(pool: &mut Pool, signer: u64, from: u8, n: u8) -> Vec<SubmissionId> {
    large(pool, signer, from, n, 1)
}

/// Admits `n` frames of `signer` of `bytes` each, numbered from `from`, and answers their ids.
fn large(pool: &mut Pool, signer: u64, from: u8, n: u8, bytes: usize) -> Vec<SubmissionId> {
    (from..from + n)
        .map(|n| admit(pool, signer, 0, &vec![n; bytes]).id())
        .collect()
}

fn filling() -> Filling {
    Filling::of(&Block::next(tip(0), 0, Vec::new()))
}

fn ordered(pool: &Pool) -> Vec<Submission> {
    let height = 6;
    let before = Before::default();
    pool.next_block(height, filling(), &before, Order::Arrival, |_| true)
        .into_iter()
        .map(|held| held.submission().clone())
        .collect()
}

fn next(pool: &Pool, before: &Before<'_>, order: Order) -> Vec<SubmissionId> {
    let carried = pool.next_block(1, filling(), before, order, |_| true);
    carried.into_iter().map(|held| held.id).collect()
}

fn two_proofs_of_one_body() -> (Checked, Checked) {
    let key = eth_key(9);
    let body = Body {
        scheme: Scheme::Secp256k1,
        signer: eth_pubkey(&key),
        network: NETWORK.to_vec(),
        anchor: tip(0),
        salt: None,
        target: "probe".into(),
        payload: b"a0".to_vec(),
        client: None,
    };
    let proof = eth_proof(&key, FRAME_NAMESPACE, &body.preimage());
    let mut raw_parity = proof.clone();
    raw_parity[64] -= 27;
    let first = Frame {
        body: body.clone(),
        proof,
    };
    let second = Frame {
        body,
        proof: raw_parity,
    };
    (
        node::admissible(first.encode(), NETWORK).unwrap(),
        node::admissible(second.encode(), NETWORK).unwrap(),
    )
}

#[test]
fn while_nobody_waits_the_order_is_arrival() {
    let (mut pool, _) = empty();
    let alice_late = admit(&mut pool, ALICE, 3, b"a1");
    let bob = admit(&mut pool, BOB, 0, b"b0");
    let alice_early = admit(&mut pool, ALICE, 0, b"a0");

    assert_eq!(ordered(&pool), vec![alice_late, bob, alice_early]);
}

#[test]
fn in_turns_a_crowd_goes_beside_the_others_and_each_partys_frames_in_the_order_they_came() {
    let (mut pool, _) = empty();
    let alice = large(&mut pool, ALICE, 0, 6, 3 * MIB);
    let bob = large(&mut pool, BOB, 0, 2, 3 * MIB);
    let carol = large(&mut pool, CAROL, 0, 1, 3 * MIB);

    let block = next(&pool, &Before::default(), Order::Turns);
    assert_eq!(block, [alice[0], bob[0], carol[0], alice[1], bob[1]]);
    let block = next(&pool, &Before::default(), Order::Arrival);
    assert_eq!(
        block,
        [alice[0], alice[1], bob[0], bob[1], carol[0]],
        "what goes is the same, as it came"
    );
}

#[test]
fn a_party_that_had_nothing_waiting_goes_beside_the_first_and_not_ahead_of_all_for_its_absence() {
    let (mut pool, _) = empty();
    let alice = large(&mut pool, ALICE, 0, 4, 7 * MIB);
    pool.remove(&alice[..2]);
    let bob = large(&mut pool, BOB, 0, 2, 7 * MIB);
    let block = next(&pool, &Before::default(), Order::Turns);
    assert_eq!(block, [alice[2], bob[0]]);
}

#[test]
fn a_frame_a_block_has_no_place_for_holds_back_its_party_and_nobody_else() {
    let (mut pool, _) = empty();
    let small = admit(&mut pool, ALICE, 0, &vec![1; 2 * MIB]).id();
    let large = admit(&mut pool, ALICE, 0, &vec![0; 15 * MIB]).id();
    let after = admit(&mut pool, ALICE, 0, &vec![2; 2 * MIB]).id();
    let bob = crowd(&mut pool, BOB, 0, 1);
    let block = next(&pool, &Before::default(), Order::Turns);
    assert_eq!(block, [small, bob[0]]);
    pool.remove(&[small, bob[0]]);
    assert_eq!(next(&pool, &Before::default(), Order::Turns), [large]);
    pool.remove(&[large]);
    assert_eq!(next(&pool, &Before::default(), Order::Turns), [after]);
}

#[test]
fn a_block_carries_a_frame_of_each_of_many_and_no_count_of_frames_fills_it() {
    let (mut pool, _) = carrying(4);
    let many: Vec<SubmissionId> = (1..=12)
        .flat_map(|signer| crowd(&mut pool, signer, 0, 1))
        .collect();
    assert_eq!(next(&pool, &Before::default(), Order::Turns), many);
}

#[test]
fn a_block_leaves_out_what_the_blocks_before_it_carry_and_a_crowd_waits_for_its_own_in_them() {
    let (mut pool, _) = carrying(4);
    let alice = crowd(&mut pool, ALICE, 0, 8);
    let carried = |ids: &[SubmissionId]| -> HashMap<SubmissionId, usize> {
        ids.iter().map(|id| (*id, EACH)).collect()
    };
    let running = carried(&alice[..4]);
    let before = Before {
        blocks: vec![(1, &running)],
        running: 1,
    };
    assert_eq!(next(&pool, &before, Order::Turns), alice[4..]);

    let waiting = carried(&alice[4..]);
    let before = Before {
        blocks: vec![(2, &waiting), (1, &running)],
        running: 1,
    };
    pool.remove(&alice[..4]);
    let late = crowd(&mut pool, ALICE, 8, 2);
    assert!(next(&pool, &before, Order::Turns).is_empty());
    let bob = crowd(&mut pool, BOB, 0, 3);
    assert_eq!(
        next(&pool, &before, Order::Turns),
        bob[..2],
        "up to its even share of what waits to run"
    );
    let ran = Before {
        blocks: vec![(2, &waiting)],
        running: 2,
    };
    let block = [&bob[..], &late[..]].concat();
    assert_eq!(next(&pool, &ran, Order::Turns), block);
}

#[test]
fn the_pool_holds_two_blocks_worth_and_past_it_only_what_keeps_to_an_even_share() {
    let (mut pool, _) = carrying(4);
    let has_place = |pool: &mut Pool, signer: u64, payload: &[u8]| {
        pool.has_place(&signer, &Source::Client, &checked(signer, 0, payload))
    };
    assert!(has_place(&mut pool, ALICE, &[0]));
    let alice = crowd(&mut pool, ALICE, 0, 8);
    assert!(!has_place(&mut pool, ALICE, &[8]));
    crowd(&mut pool, BOB, 0, 4);
    assert!(!has_place(&mut pool, BOB, &[4]));
    assert!(has_place(&mut pool, CAROL, &vec![0; EACH]));

    pool.remove(&alice[..5]);
    assert!(has_place(&mut pool, ALICE, &[8]));
    assert!(has_place(&mut pool, BOB, &[4]));
}

/// How many of a crowd's frames the pool takes from `source`, the first of them this one.
fn fills(pool: &mut Pool, source: &Source, first: u8) -> usize {
    let takes = |n: &u8| {
        let checked = checked(ALICE, 0, &[*n]);
        let has_place = pool.has_place(&ALICE, source, &checked);
        if has_place {
            pool.admit(checked, ALICE, source.clone(), Preconfirm::Off);
        }
        has_place
    };
    (first..first + 40).take_while(takes).count()
}

#[test]
fn what_a_member_hands_over_has_twice_the_room_it_has_there_whatever_else_is_held_here() {
    let (mut pool, verified) = carrying(4);
    let (first, second) = (member(1), member(2));
    assert_eq!(fills(&mut pool, &Source::Client, 0), 8, "9 MiB of them");
    assert_eq!(fills(&mut pool, &first, 50), 17, "18 MiB");
    assert_eq!(fills(&mut pool, &second, 100), 17);
    let newcomer = checked(BOB, 0, &[0]);
    for source in [&Source::Client, &first] {
        assert!(pool.has_place(&BOB, source, &newcomer), "beside the crowd");
    }

    let held: Vec<SubmissionId> = pool.line().map(|held| held.id).collect();
    pool.remove(&held[..8]);
    assert_eq!(fills(&mut pool, &Source::Client, 0), 0, "all here counts");
    pool.remove(&held);
    assert_eq!((pool.len(), verified.len()), (0, 0));
    assert_eq!(fills(&mut pool, &first, 50), 17);
}

#[test]
fn a_block_holds_all_that_a_quorum_does_and_little_of_the_rest() {
    let (mut pool, _) = empty();
    let half = LACKED_BYTES / 2 - 1_000;
    let alone = large(&mut pool, ALICE, 0, 3, half);
    let known = large(&mut pool, BOB, 0, 2, 3 * MIB);
    let too_large = large(&mut pool, CAROL, 0, 1, LACKED_BYTES);
    let block = |pool: &Pool, held: &[SubmissionId]| -> Vec<SubmissionId> {
        let others_hold = |frame: &Held<u64>| held.contains(&frame.id);
        let before = Before::default();
        let carried = pool.next_block(1, filling(), &before, Order::Arrival, others_hold);
        carried.into_iter().map(|held| held.id).collect()
    };
    assert_eq!(block(&pool, &known), [&alone[..2], &known[..]].concat());
    let told = [&known[..], &too_large[..], &alone[..1]].concat();
    let all = [&alone[..], &known[..], &too_large[..]].concat();
    assert_eq!(block(&pool, &told), all);
}

#[test]
fn a_frame_whose_anchor_is_not_applied_takes_its_partys_room_once_and_lands_after_it_is() {
    let (mut pool, verified) = carrying(1);
    let ahead = checked(ALICE, 5, b"a5");
    let id = ahead.submission().id();
    pool.admit_unanchored(ahead.clone(), ALICE, member(0));
    pool.admit_unanchored(ahead.clone(), ALICE, member(0));
    assert_eq!((pool.len(), verified.len()), (1, 1));
    let beside = crowd(&mut pool, ALICE, 0, 1);
    assert!(!pool.has_place(&ALICE, &Source::Client, &checked(ALICE, 0, b"a1")));
    pool.remove(&beside);
    assert!(ordered(&pool).is_empty());

    pool.line_up(&id);
    assert_eq!(ordered(&pool), [ahead.submission().clone()]);
    pool.remove(&[id]);
    assert_eq!((pool.len(), verified.len()), (0, 0));
}

#[test]
fn a_frame_to_be_preconfirmed_goes_nowhere_unpredicted_and_its_partys_next_waits_with_it() {
    let (mut pool, _) = empty();
    let asked = checked(ALICE, 0, b"a0");
    let id = asked.submission().id();
    pool.admit(asked, ALICE, Source::Client, Preconfirm::On);
    let after = checked(ALICE, 0, b"a1");
    pool.admit(after.clone(), ALICE, Source::Client, Preconfirm::Off);
    let elsewhere = crowd(&mut pool, ALICE, 1, 1);
    let bob = crowd(&mut pool, BOB, 0, 1);
    assert_eq!(
        next(&pool, &Before::default(), Order::Arrival),
        [elsewhere[0], bob[0]],
        "what she gave another node came in no order with it"
    );
    assert_eq!(pool.given_by_clients(0).count(), 1);
    let first = |pool: &Pool| pool.next_to_predict(Order::Arrival).map(|held| held.id);
    assert_eq!(first(&pool), Some(id));

    pool.predict(&id, applied());
    assert_eq!(first(&pool), None);
    let all = [id, after.submission().id(), elsewhere[0], bob[0]];
    assert_eq!(next(&pool, &Before::default(), Order::Arrival), all);
    assert_eq!(pool.given_by_clients(0).count(), 2);

    pool.predict_again();
    assert_eq!(first(&pool), Some(id), "over the next block");
    assert_eq!(next(&pool, &Before::default(), Order::Arrival), all);
    pool.predict(&id, applied());
    assert_eq!(pool.given_by_clients(0).count(), 2, "it is given once");
}

#[test]
fn over_a_new_block_what_others_had_predicted_comes_back_before_the_layer_is_whole_and_a_crowds_after()
 {
    let (mut pool, _) = carrying(3);
    let asked = |pool: &mut Pool, signer: u64, n: u8| {
        let checked = checked(signer, 0, &[n]);
        let id = checked.submission().id();
        pool.admit(checked, signer, Source::Client, Preconfirm::On);
        pool.predict(&id, applied());
        id
    };
    let alice: Vec<_> = (0..5).map(|n| asked(&mut pool, ALICE, n)).collect();
    let bob = asked(&mut pool, BOB, 0);
    assert!(pool.caught_up(Order::Arrival));

    pool.predict_again();
    assert!(!pool.caught_up(Order::Turns));
    pool.predict(&alice[0], applied());
    assert!(!pool.caught_up(Order::Turns), "bob's is not back");
    pool.predict(&bob, applied());
    assert!(pool.caught_up(Order::Turns), "alice is past her share");
    assert!(
        !pool.caught_up(Order::Arrival),
        "where nobody waits, all is"
    );
    pool.pass(&alice[1]);
    pool.remove(&alice[2..]);
    assert!(pool.caught_up(Order::Arrival));
    assert!(!pool.predicting());
}

#[test]
fn one_body_is_held_once_whatever_bytes_carry_it_and_only_its_first_bytes_count_as_verified() {
    let (mut pool, verified) = empty();
    let (first, second) = two_proofs_of_one_body();
    assert_ne!(first.frame(), second.frame());
    let id = first.submission().id();
    assert_eq!(second.submission().id(), id);

    pool.admit(first.clone(), ALICE, member(0), Preconfirm::Off);
    pool.admit(second, ALICE, member(0), Preconfirm::Off);
    assert_eq!(pool.len(), 1);
    assert_eq!(
        verified.len(),
        1,
        "a second valid proof for a held id does not grow the map"
    );
    assert_eq!(pool.get(&id).unwrap().frame(), first.frame());

    pool.remove(&[id]);
    assert_eq!((pool.len(), verified.len()), (0, 0));
}

#[test]
fn removing_drops_the_named_frames_and_keeps_the_rest_in_order() {
    let (mut pool, verified) = empty();
    let first = admit(&mut pool, ALICE, 5, b"first");
    let carried = admit(&mut pool, ALICE, 0, b"carried");
    let last = admit(&mut pool, CAROL, 1, b"last");

    pool.remove(&[carried.id()]);
    assert_eq!(ordered(&pool), vec![first.clone(), last]);
    assert!(pool.get(&carried.id()).is_none());
    assert_eq!(verified.len(), 2);

    pool.remove(&[first.id(), carried.id()]);
    assert_eq!(pool.len(), 1);
    assert_eq!(verified.len(), 1);
}

#[test]
fn a_frame_checked_for_another_network_is_held_and_never_counts_as_verified() {
    let verified = Verified::new(b"another network");
    let weights = Weights {
        each: 0,
        largest: EACH,
    };
    let mut pool = Pool::new(verified.clone(), weights);
    admit(&mut pool, ALICE, 0, b"a0");
    assert_eq!(pool.len(), 1);
    assert!(verified.is_empty());
}

#[test]
fn a_dropped_pool_leaves_nothing_counted_as_verified() {
    let (mut pool, verified) = empty();
    admit(&mut pool, ALICE, 0, b"a0");
    assert_eq!(verified.len(), 1);
    drop(pool);
    assert!(verified.is_empty());
}

#[test]
fn a_frame_a_client_gave_is_told_by_its_number_and_a_relayed_one_never_is() {
    let (mut pool, _) = empty();
    let first = checked(ALICE, 0, b"a0");
    let last = checked(CAROL, 0, b"c0");
    pool.admit(first.clone(), ALICE, Source::Client, Preconfirm::Off);
    admit(&mut pool, BOB, 0, b"b0");
    pool.admit(last.clone(), CAROL, Source::Client, Preconfirm::Off);

    let given = |pool: &Pool, from| -> Vec<_> {
        let given = pool.given_by_clients(from);
        given
            .map(|(number, held)| (number, held.shared()))
            .collect()
    };
    assert_eq!(given(&pool, 0), [(0, first.shared()), (1, last.shared())]);
    assert_eq!(given(&pool, 1), [(1, last.shared())]);
    assert!(given(&pool, 2).is_empty());

    pool.remove(&[first.submission().id()]);
    assert_eq!(given(&pool, 0), [(1, last.shared())]);
}
