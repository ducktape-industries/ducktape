// The relay against a scripted sender, and the pools of a few validators whose relays are wired to
// each other.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use bytes::Bytes;
use commonware_actor::{Feedback, Unreliable};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_p2p::{CheckedSender, Delivery, Fate, LimitedSender, Recipients, Refusal, Token};
use commonware_runtime::IoBufs;
use futures::channel::oneshot;
use futures::{FutureExt as _, StreamExt as _};
use host::{SubmissionId, Tip};
use node::block::Filling;
use node::pool::{Before, Order, Weights};
use node::{BLOCK_BYTES, Block, Body, Checked, Frame, Preconfirm, Signing as _, Source, Verified};
use tokio::sync::mpsc;

use super::{Lines, Relay, Relayed, checked};
use crate::turns::Party;

type Pool = node::pool::Pool<Party>;

const NETWORK: &[u8] = b"net";

fn key(seed: u64) -> PublicKey {
    PrivateKey::from_seed(seed).public_key()
}

fn frame(payload: &[u8]) -> Checked {
    let anchor = Tip {
        height: 0,
        id: [0; 32],
    };
    let signer = PrivateKey::from_seed(9);
    let frame = Frame::sign(&signer, NETWORK, anchor, None, "probe", payload.to_vec());
    node::admissible(frame.encode(), NETWORK).unwrap()
}

fn holding(frames: &[&Checked]) -> Pool {
    let weights = Weights {
        each: 0,
        largest: node::BLOCK_BYTES,
    };
    let mut pool = Pool::new(Verified::new(NETWORK), weights);
    for frame in frames {
        admit(&mut pool, frame, Party::Strangers, Source::Client);
    }
    pool
}

fn admit(pool: &mut Pool, frame: &Checked, from: Party, source: Source) {
    pool.admit(frame.clone(), from, source, Preconfirm::Off);
}

type Sent = Vec<(PublicKey, Bytes)>;

#[derive(Clone, Default)]
struct Scripted {
    /// Whether what it carries goes ahead of clients' operations, as the names do.
    ahead: bool,
    linked: Arc<Mutex<HashSet<PublicKey>>>,
    stated: Arc<Mutex<HashSet<PublicKey>>>,
    out_of_quota: Arc<AtomicBool>,
    sent: Arc<Mutex<Sent>>,
    /// The token of the frame handed last, the first one's being 1.
    tokens: Token,
}

impl Scripted {
    fn stating(peers: &[PublicKey]) -> Scripted {
        let scripted = Scripted::default();
        *scripted.stated.lock().unwrap() = peers.iter().cloned().collect();
        scripted
    }

    fn naming(peers: &[PublicKey]) -> Scripted {
        Scripted {
            ahead: true,
            ..Scripted::stating(peers)
        }
    }

    fn links(&self, peer: &PublicKey, link: u64) -> Fate<PublicKey> {
        self.linked.lock().unwrap().insert(peer.clone());
        Fate::Linked {
            peer: peer.clone(),
            link,
        }
    }

    fn cuts(&self, peer: &PublicKey, link: u64) -> Fate<PublicKey> {
        self.linked.lock().unwrap().remove(peer);
        ended(peer, link)
    }

    fn take(&self) -> Sent {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }
}

/// A plain send, which says the same whether or not a link leads to who it is for.
struct Unpaced {
    to: Vec<PublicKey>,
    linked: Arc<Mutex<HashSet<PublicKey>>>,
    sent: Arc<Mutex<Sent>>,
}

impl CheckedSender for Unpaced {
    type PublicKey = PublicKey;

    fn recipients(&self) -> Vec<PublicKey> {
        self.to.clone()
    }

    fn send(self, message: impl Into<IoBufs> + Send, _: bool) -> Unreliable<Feedback> {
        let bytes = Bytes::from(message.into().coalesce());
        let linked = self.linked.lock().unwrap();
        let reached = self.to.into_iter().filter(|peer| linked.contains(peer));
        let mut sent = self.sent.lock().unwrap();
        sent.extend(reached.map(|peer| (peer, bytes.clone())));
        Unreliable::Outcome(Feedback::Ok)
    }
}

impl LimitedSender for Scripted {
    type PublicKey = PublicKey;
    type Checked<'a> = Unpaced;

    fn check(&mut self, recipients: Recipients<PublicKey>) -> Result<Unpaced, SystemTime> {
        let to = match recipients {
            Recipients::One(peer) => vec![peer],
            Recipients::Some(peers) => peers,
            Recipients::All => panic!("the relay names each validator"),
        };
        if self.out_of_quota.load(Ordering::Relaxed) {
            return Err(SystemTime::UNIX_EPOCH);
        }
        Ok(Unpaced {
            to,
            linked: self.linked.clone(),
            sent: self.sent.clone(),
        })
    }

    fn send_stated(
        &mut self,
        peer: PublicKey,
        message: impl Into<IoBufs> + Send,
        priority: bool,
    ) -> Result<Token, Refusal> {
        assert_eq!(
            priority, self.ahead,
            "a frame waits for all else a link carries"
        );
        if !self.states(&peer) {
            return Err(Refusal::NotStated);
        }
        let bytes = Bytes::from(message.into().coalesce());
        self.sent.lock().unwrap().push((peer, bytes));
        self.tokens += 1;
        Ok(self.tokens)
    }

    fn states(&self, peer: &PublicKey) -> bool {
        self.stated.lock().unwrap().contains(peer)
    }
}

fn credited(peer: &PublicKey, link: u64, amount: u64) -> Fate<PublicKey> {
    Fate::Credited {
        peer: peer.clone(),
        link,
        amount,
    }
}

fn queued(peer: &PublicKey, link: u64, token: Token) -> Fate<PublicKey> {
    Fate::Queued {
        peer: peer.clone(),
        token,
        link,
    }
}

fn refused(peer: &PublicKey, token: Token) -> Fate<PublicKey> {
    Fate::Refused {
        peer: peer.clone(),
        token,
        why: Refusal::NoSubchannel,
    }
}

fn ended(peer: &PublicKey, link: u64) -> Fate<PublicKey> {
    Fate::Ended {
        peer: peer.clone(),
        link,
    }
}

/// A relay whose links carry no names.
fn over(me: PublicKey, frames: &Scripted, validators: &[PublicKey]) -> Relay<Scripted> {
    Relay::new(me, frames.clone(), Scripted::naming(&[]), validators)
}

fn others_hold(relay: &Relay<Scripted>, pool: &Pool, frame: &Checked) -> bool {
    let held = pool.get(&frame.submission().id()).unwrap();
    relay.others_hold()(held)
}

fn to(peer: &PublicKey, frames: &[&Checked]) -> Sent {
    frames
        .iter()
        .map(|frame| (peer.clone(), frame.shared()))
        .collect()
}

/// The message that names `frames` to `peer`.
fn naming(peer: &PublicKey, frames: &[&Checked]) -> (PublicKey, Bytes) {
    let ids = frames.iter().flat_map(|frame| frame.submission().id());
    (peer.clone(), ids.collect())
}

#[test]
fn a_validator_is_handed_no_more_than_it_has_room_for_and_the_rest_as_it_makes_room() {
    let validator = key(1);
    let sender = Scripted::stating(std::slice::from_ref(&validator));
    let mut relay = over(key(0), &sender, &[key(0), validator.clone()]);
    let (first, second, third) = (frame(b"1"), frame(b"2"), frame(b"3"));
    let pool = holding(&[&first, &second, &third]);

    relay.hear(credited(&validator, 1, 2));
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&validator, &[&first, &second]));
    relay.send(&pool, 0);
    assert!(sender.take().is_empty());

    relay.hear(credited(&validator, 1, 1));
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&validator, &[&third]));
}

#[test]
fn a_new_link_takes_every_held_frame_again_and_word_of_the_old_link_changes_nothing() {
    let validator = key(1);
    let sender = Scripted::stating(std::slice::from_ref(&validator));
    let mut relay = over(key(0), &sender, std::slice::from_ref(&validator));
    let (first, second) = (frame(b"1"), frame(b"2"));
    let mut pool = holding(&[&first]);

    relay.hear(credited(&validator, 1, 9));
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&validator, &[&first]));

    admit(&mut pool, &second, Party::Strangers, Source::Client);
    relay.hear(credited(&validator, 2, 9));
    relay.hear(ended(&validator, 1));
    relay.hear(credited(&validator, 1, 9));
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&validator, &[&first, &second]));
    relay.send(&pool, 0);
    assert!(sender.take().is_empty());
}

#[test]
fn a_validator_seated_later_takes_the_frames_held_since_before() {
    let (early, late) = (key(1), key(2));
    let sender = Scripted::stating(&[early.clone(), late.clone()]);
    let mut relay = over(key(0), &sender, std::slice::from_ref(&early));
    let (given, relayed) = (frame(b"1"), frame(b"2"));
    let mut pool = holding(&[&given]);
    admit(&mut pool, &relayed, Party::Strangers, Source::Peer(key(3)));
    relay.hear(credited(&early, 1, 9));
    relay.hear(credited(&late, 2, 9));
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&early, &[&given]));

    relay.seat(&[early, late.clone()]);
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&late, &[&given]));
}

#[test]
fn what_a_client_gave_with_no_link_up_goes_to_each_validator_as_its_first_link_comes_up() {
    let (first, second) = (key(1), key(2));
    let sender = Scripted::default();
    let mut relay = over(key(0), &sender, &[first.clone(), second.clone()]);
    let given = frame(b"1");
    let pool = holding(&[&given]);
    relay.send(&pool, 0);
    assert!(sender.take().is_empty());

    relay.hear(sender.links(&first, 1));
    relay.send_to(&first, &pool);
    assert_eq!(sender.take(), to(&first, &[&given]));
    relay.send(&pool, 0);
    assert!(sender.take().is_empty(), "the second has no link yet");

    relay.hear(sender.links(&second, 2));
    relay.send_to(&second, &pool);
    assert_eq!(sender.take(), to(&second, &[&given]));
}

#[test]
fn a_link_that_states_nothing_takes_each_frame_once_and_the_next_link_takes_all_again() {
    let validator = key(1);
    let sender = Scripted::default();
    let mut relay = over(key(0), &sender, std::slice::from_ref(&validator));
    let (first, second) = (frame(b"1"), frame(b"2"));
    let mut pool = holding(&[&first]);
    relay.hear(sender.links(&validator, 1));
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&validator, &[&first]));
    relay.seat(std::slice::from_ref(&validator));
    admit(&mut pool, &second, Party::Strangers, Source::Client);
    relay.send(&pool, 1);
    assert_eq!(sender.take(), to(&validator, &[&second]));

    relay.hear(sender.cuts(&validator, 1));
    relay.hear(sender.links(&validator, 2));
    relay.hear(ended(&validator, 1));
    relay.send(&pool, 1);
    assert_eq!(sender.take(), to(&validator, &[&first, &second]));
    assert!(others_hold(&relay, &pool, &first), "it tells nothing");
}

#[test]
fn a_link_that_begins_to_state_takes_again_what_it_carried_plain() {
    let validator = key(1);
    let sender = Scripted::stating(std::slice::from_ref(&validator));
    let mut relay = over(key(0), &sender, std::slice::from_ref(&validator));
    let given = frame(b"1");
    let pool = holding(&[&given]);
    relay.hear(sender.links(&validator, 1));
    relay.send_to(&validator, &pool);
    assert_eq!(sender.take(), to(&validator, &[&given]));

    relay.hear(credited(&validator, 1, 9));
    relay.hear(sender.links(&validator, 1));
    relay.send_to(&validator, &pool);
    assert_eq!(sender.take(), to(&validator, &[&given]));
    assert!(!others_hold(&relay, &pool, &given));
    relay.hear(queued(&validator, 1, 1));
    relay.hear(credited(&validator, 1, 1));
    assert!(others_hold(&relay, &pool, &given));
}

#[test]
fn what_the_channel_had_no_room_for_goes_first_the_next_time() {
    let validator = key(1);
    let sender = Scripted::default();
    let mut relay = over(key(0), &sender, std::slice::from_ref(&validator));
    let (first, second) = (frame(b"1"), frame(b"2"));
    let mut pool = holding(&[&first]);
    sender.out_of_quota.store(true, Ordering::Relaxed);
    relay.hear(sender.links(&validator, 1));
    relay.send(&pool, 0);
    assert!(sender.take().is_empty());

    sender.out_of_quota.store(false, Ordering::Relaxed);
    admit(&mut pool, &second, Party::Strangers, Source::Client);
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&validator, &[&first, &second]));
}

#[test]
fn a_frame_a_validator_had_no_room_for_is_handed_again_after_the_next_block_unless_that_carried_it()
{
    let validator = key(1);
    let sender = Scripted::stating(std::slice::from_ref(&validator));
    let mut relay = over(key(0), &sender, std::slice::from_ref(&validator));
    let (first, second, third) = (frame(b"1"), frame(b"2"), frame(b"3"));
    let mut pool = holding(&[&first, &second, &third]);

    relay.hear(credited(&validator, 1, 9));
    relay.send(&pool, 0);
    assert_eq!(sender.take().len(), 3);
    relay.hear(refused(&validator, 1));
    relay.hear(refused(&validator, 2));
    relay.send(&pool, 0);
    assert!(sender.take().is_empty(), "nothing made room there yet");

    pool.remove(&[first.submission().id()]);
    relay.send(&pool, 1);
    assert_eq!(sender.take(), to(&validator, &[&second]));
    relay.send(&pool, 2);
    assert!(sender.take().is_empty(), "it was taken this time");
}

#[test]
fn where_a_validator_has_not_room_for_all_a_crowd_is_handed_beside_the_others() {
    let validator = key(1);
    let sender = Scripted::stating(std::slice::from_ref(&validator));
    let mut relay = over(key(0), &sender, std::slice::from_ref(&validator));
    let (first, second, third) = (frame(b"1"), frame(b"2"), frame(b"3"));
    let newcomer = frame(b"4");
    let mut pool = holding(&[&first, &second, &third]);
    admit(&mut pool, &newcomer, Party::Account(7), Source::Client);

    relay.hear(credited(&validator, 1, 2));
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&validator, &[&first, &newcomer]));
    relay.hear(credited(&validator, 1, 2));
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&validator, &[&second, &third]));
}

#[test]
fn a_crowd_from_one_member_keeps_no_other_waiting() {
    let refused = Arc::new(Mutex::new(Vec::new()));
    let relayed = |member, byte| {
        let refused = refused.clone();
        Relayed {
            peer: key(member),
            frame: Bytes::from(vec![byte]),
            delivery: Delivery::new(move || refused.lock().unwrap().push(byte)),
        }
    };
    let mut lines = Lines::new(2);
    let mut opened = Vec::new();
    for (member, byte) in [(1, 1), (1, 2), (1, 3), (2, 4)] {
        lines.join(relayed(member, byte), |read| opened.push(read));
    }
    let mut waiting = opened.iter_mut().map(|read| {
        let frames = std::iter::from_fn(|| read.try_recv().ok());
        frames.map(|relayed| relayed.frame[0]).collect()
    });
    let crowd: Vec<u8> = waiting.next().unwrap();
    let other: Vec<u8> = waiting.next().unwrap();
    assert_eq!((crowd, other), (vec![1, 2], vec![4]));
    assert_eq!(*refused.lock().unwrap(), [3]);
}

#[test]
fn a_quorum_holds_a_frame_once_enough_with_this_node_have_read_it_and_kept_it() {
    let validators = [key(1), key(2), key(3)];
    let [first, second, third] = &validators;
    let seats = [key(0), key(1), key(2), key(3)];
    let mut relay = over(key(0), &Scripted::stating(&validators), &seats);
    let given = frame(b"1");
    let pool = holding(&[&given]);
    for validator in &validators {
        relay.hear(credited(validator, 1, 9));
    }
    relay.send(&pool, 0);
    for (validator, token) in validators.iter().zip(1..) {
        relay.hear(queued(validator, 1, token));
    }
    relay.hear(credited(first, 1, 1));
    assert!(!others_hold(&relay, &pool, &given));
    relay.hear(credited(second, 1, 1));
    assert!(others_hold(&relay, &pool, &given));
    relay.hear(refused(second, 2));
    assert!(!others_hold(&relay, &pool, &given));
    relay.hear(credited(third, 1, 1));
    assert!(others_hold(&relay, &pool, &given));
}

#[test]
fn room_made_by_a_frame_that_was_refused_says_nothing_of_the_next() {
    let validator = key(1);
    let sender = Scripted::stating(std::slice::from_ref(&validator));
    let mut relay = over(key(0), &sender, std::slice::from_ref(&validator));
    let (first, second) = (frame(b"1"), frame(b"2"));
    let pool = holding(&[&first, &second]);
    relay.hear(credited(&validator, 1, 9));
    relay.send(&pool, 0);
    relay.hear(queued(&validator, 1, 1));
    relay.hear(queued(&validator, 1, 2));

    relay.hear(refused(&validator, 1));
    relay.hear(credited(&validator, 1, 1));
    assert!(!others_hold(&relay, &pool, &first));
    assert!(!others_hold(&relay, &pool, &second));
    relay.hear(credited(&validator, 1, 1));
    assert!(!others_hold(&relay, &pool, &first));
    assert!(others_hold(&relay, &pool, &second));
}

#[test]
fn a_validator_that_tells_nothing_holds_no_frame_back_and_a_new_link_tells_anew() {
    let validator = key(1);
    let sender = Scripted::stating(std::slice::from_ref(&validator));
    let mut relay = over(key(0), &sender, std::slice::from_ref(&validator));
    let given = frame(b"1");
    let pool = holding(&[&given]);
    assert!(others_hold(&relay, &pool, &given));

    relay.hear(credited(&validator, 1, 9));
    relay.send(&pool, 0);
    assert!(!others_hold(&relay, &pool, &given));
    relay.hear(ended(&validator, 1));
    assert!(others_hold(&relay, &pool, &given));

    relay.hear(credited(&validator, 2, 9));
    relay.hear(queued(&validator, 2, 1));
    relay.send(&pool, 0);
    relay.hear(queued(&validator, 2, 2));
    relay.hear(credited(&validator, 2, 1));
    let of_the_link_before = "what was handed before the link was known went on it first";
    assert!(!others_hold(&relay, &pool, &given), "{of_the_link_before}");
    relay.hear(credited(&validator, 2, 1));
    assert!(others_hold(&relay, &pool, &given));
}

#[test]
fn a_seat_counts_what_its_validator_has_read_from_when_it_is_taken_until_it_is_left() {
    let (early, late) = (key(1), key(2));
    let sender = Scripted::stating(&[early.clone(), late.clone()]);
    let mut relay = over(key(0), &sender, std::slice::from_ref(&early));
    let given = frame(b"1");
    let pool = holding(&[&given]);
    relay.hear(credited(&early, 1, 9));
    relay.hear(credited(&late, 2, 9));
    relay.send_to(&late, &pool);
    assert!(sender.take().is_empty());
    relay.send_to(&early, &pool);
    relay.hear(queued(&early, 1, 1));
    relay.hear(credited(&early, 1, 1));
    assert!(others_hold(&relay, &pool, &given));

    relay.seat(&[early.clone(), late.clone()]);
    assert!(!others_hold(&relay, &pool, &given));
    relay.send(&pool, 0);
    relay.hear(queued(&late, 2, 2));
    relay.hear(credited(&late, 2, 1));
    assert!(others_hold(&relay, &pool, &given));

    relay.seat(std::slice::from_ref(&late));
    assert!(others_hold(&relay, &pool, &given));
}

#[test]
fn a_frame_is_named_to_who_read_it_once_a_quorum_did_and_to_whoever_reads_it_later() {
    let validators = [key(1), key(2), key(3)];
    let [first, second, third] = &validators;
    let seats = [key(0), key(1), key(2), key(3)];
    let (frames, names) = (
        Scripted::stating(&validators),
        Scripted::naming(&validators),
    );
    let mut relay = Relay::new(key(0), frames, names.clone(), &seats);
    let (one, two) = (frame(b"1"), frame(b"2"));
    let pool = holding(&[&one, &two]);
    for validator in &validators {
        relay.hear(credited(validator, 1, 9));
        relay.hear_of_names(credited(validator, 1, 1));
    }
    relay.send(&pool, 0);
    for (validator, token) in validators.iter().zip([1, 3, 5]) {
        relay.hear(queued(validator, 1, token));
        relay.hear(queued(validator, 1, token + 1));
    }
    relay.hear(credited(first, 1, 1));
    relay.send_to(first, &pool);
    assert!(
        names.take().is_empty(),
        "one has read it, of the two it takes"
    );

    relay.hear(credited(second, 1, 2));
    relay.send_to(second, &pool);
    let mut named = names.take();
    named.sort();
    let mut both = [naming(first, &[&one]), naming(second, &[&one])];
    both.sort();
    assert_eq!(named, both);

    relay.hear(credited(first, 1, 1));
    relay.send_to(first, &pool);
    assert!(names.take().is_empty(), "neither has room for more names");
    relay.hear(credited(third, 1, 2));
    relay.send_to(third, &pool);
    assert_eq!(names.take(), [naming(third, &[&one, &two])]);
    relay.hear_of_names(credited(first, 1, 1));
    relay.send_to(first, &pool);
    assert_eq!(names.take(), [naming(first, &[&two])]);
}

#[test]
fn a_member_that_is_no_validator_names_what_a_whole_quorum_of_them_read() {
    let validators = [key(1), key(2), key(3), key(4)];
    let (frames, names) = (
        Scripted::stating(&validators),
        Scripted::naming(&validators),
    );
    let mut relay = Relay::new(key(0), frames, names.clone(), &validators);
    let given = frame(b"1");
    let pool = holding(&[&given]);
    for validator in &validators {
        relay.hear(credited(validator, 1, 9));
        relay.hear_of_names(credited(validator, 1, 9));
    }
    relay.send(&pool, 0);
    for (validator, token) in validators.iter().zip(1..) {
        relay.hear(queued(validator, 1, token));
    }
    for validator in &validators[..2] {
        relay.hear(credited(validator, 1, 1));
        relay.send_to(validator, &pool);
        assert!(names.take().is_empty());
    }
    relay.hear(credited(&validators[2], 1, 1));
    relay.send_to(&validators[2], &pool);
    assert_eq!(names.take().len(), 3);
}

#[test]
fn a_link_that_ends_leaves_fewer_to_wait_for_and_the_rest_are_told_at_once() {
    let validators = [key(1), key(2)];
    let [silent, reader] = &validators;
    let (frames, names) = (
        Scripted::stating(&validators),
        Scripted::naming(&validators),
    );
    let mut relay = Relay::new(key(0), frames, names.clone(), &[key(0), key(1), key(2)]);
    let given = frame(b"1");
    let pool = holding(&[&given]);
    for validator in &validators {
        relay.hear(credited(validator, 1, 9));
        relay.hear_of_names(credited(validator, 1, 9));
    }
    relay.send(&pool, 0);
    relay.hear(queued(reader, 1, 2));
    relay.hear(credited(reader, 1, 1));
    relay.send_to(reader, &pool);
    assert!(names.take().is_empty());
    relay.hear(ended(silent, 1));
    relay.send_to(silent, &pool);
    assert_eq!(names.take(), [naming(reader, &[&given])]);
}

#[test]
fn what_a_member_handed_over_is_held_once_it_says_so_or_can_say_it_no_more() {
    let (giver, older) = (key(1), key(2));
    let others = [giver.clone(), older.clone()];
    let names = Scripted::naming(std::slice::from_ref(&giver));
    let seats = [key(0), giver.clone(), older.clone()];
    let mut relay = Relay::new(key(0), Scripted::stating(&others), names, &seats);
    for peer in &others {
        relay.hear(credited(peer, 1, 9));
    }
    relay.hear_of_names(credited(&giver, 1, 9));
    let (first, second, third) = (frame(b"1"), frame(b"2"), frame(b"3"));
    let mut pool = holding(&[]);
    for (frame, from) in [(&first, &giver), (&second, &giver), (&third, &older)] {
        let source = Source::Peer(from.clone());
        admit(&mut pool, frame, Party::Strangers, source);
        relay.took(frame.submission().id(), from.clone());
    }
    assert!(!others_hold(&relay, &pool, &first));
    let names_nothing = "a build from before the names hands its frames to all";
    assert!(others_hold(&relay, &pool, &third), "{names_nothing}");

    relay.named(&first.submission().id());
    assert!(others_hold(&relay, &pool, &first));
    assert!(!others_hold(&relay, &pool, &second));

    relay.hear(ended(&giver, 1));
    assert!(others_hold(&relay, &pool, &second), "nobody will name it");
    relay.hear(credited(&giver, 2, 9));
    relay.hear_of_names(credited(&giver, 2, 9));
    let back = "the member that comes back may hold nothing of it";
    assert!(others_hold(&relay, &pool, &second), "{back}");
}

#[test]
fn a_validator_by_itself_waits_for_nobody() {
    let (me, resident) = (key(0), key(1));
    let names = Scripted::naming(std::slice::from_ref(&resident));
    let frames = Scripted::stating(std::slice::from_ref(&resident));
    let mut relay = Relay::new(me.clone(), frames, names, std::slice::from_ref(&me));
    relay.hear(credited(&resident, 1, 9));
    let (given, handed) = (frame(b"1"), frame(b"2"));
    let mut pool = holding(&[&given]);
    let source = Source::Peer(resident.clone());
    admit(&mut pool, &handed, Party::Strangers, source);
    relay.took(handed.submission().id(), resident);
    assert!(others_hold(&relay, &pool, &given));
    assert!(others_hold(&relay, &pool, &handed));
}

/// A sixteenth of a block and of a pool, so that a pool full of large frames is a few megabytes.
const PART: usize = BLOCK_BYTES / 16;
/// What a frame weighs beside its bytes.
const EACH: usize = 1 << 10;
const LINK: u64 = 1;
/// The account whose operations crowd every validator.
const CROWD: Party = Party::Account(7);

/// A block that holds all but a sixteenth of what it may.
fn all_but_a_part() -> Filling {
    let tip = Tip {
        height: 0,
        id: [0; 32],
    };
    let rest = vec![0; BLOCK_BYTES - PART - 64];
    Filling::of(&Block::next(tip, 0, vec![rest]))
}

struct Validator {
    key: PublicKey,
    pool: Pool,
    relay: Relay<Scripted>,
    frames: Scripted,
    names: Scripted,
    /// How many frames went on its links.
    queued: Token,
    /// How many blocks it is behind with applying them.
    behind: usize,
    /// The blocks agreed on that it has not applied: each one's height and what it holds.
    agreed: VecDeque<(u64, HashMap<SubmissionId, usize>)>,
    applied: u64,
    landed: HashSet<SubmissionId>,
}

impl Validator {
    fn among(me: &PublicKey, seats: &[PublicKey], behind: usize) -> Validator {
        let others: Vec<PublicKey> = seats.iter().filter(|seat| *seat != me).cloned().collect();
        let (frames, names) = (Scripted::stating(&others), Scripted::naming(&others));
        let mut relay = Relay::new(me.clone(), frames.clone(), names.clone(), seats);
        for other in &others {
            relay.hear(credited(other, LINK, 1_024));
            relay.hear_of_names(credited(other, LINK, 64));
        }
        let weights = Weights {
            each: EACH,
            largest: PART,
        };
        Validator {
            key: me.clone(),
            pool: Pool::new(Verified::new(NETWORK), weights),
            relay,
            frames,
            names,
            queued: 0,
            behind,
            agreed: VecDeque::new(),
            applied: 0,
            landed: HashSet::new(),
        }
    }

    fn takes(&mut self, operation: &Checked, source: Source) -> bool {
        let has_place = self.pool.has_place(&CROWD, &source, operation);
        if has_place {
            admit(&mut self.pool, operation, CROWD, source);
        }
        has_place
    }

    fn is_handed(&mut self, giver: &PublicKey, operation: &Checked) -> bool {
        let id = operation.submission().id();
        if self.landed.contains(&id) || self.pool.get(&id).is_some() {
            return true;
        }
        let takes = self.takes(operation, Source::Peer(giver.clone()));
        if takes {
            self.relay.took(id, giver.clone());
        }
        takes
    }

    fn apply(&mut self) {
        let Some((height, block)) = self.agreed.pop_front() else {
            return;
        };
        let block: Vec<SubmissionId> = block.into_keys().collect();
        self.pool.remove(&block);
        self.landed.extend(block);
        self.applied = height;
    }
}

/// Validators that keep no step with each other: between two blocks each line brings one to three
/// frames, and a validator is up to two blocks behind with applying them.
struct Wired {
    validators: Vec<Validator>,
    operations: Vec<Checked>,
    /// The frames on the line from one validator to another, each with its token there.
    on_the_way: BTreeMap<(usize, usize), VecDeque<(Token, Bytes)>>,
    refused: usize,
    height: u64,
}

impl Wired {
    fn of(validators: u64) -> Wired {
        let seats: Vec<PublicKey> = (0..validators).map(key).collect();
        let validators = seats.iter().enumerate();
        Wired {
            validators: validators
                .map(|(at, me)| Validator::among(me, &seats, at % 3))
                .collect(),
            operations: Vec::new(),
            on_the_way: BTreeMap::new(),
            refused: 0,
            height: 0,
        }
    }

    fn operation(&mut self, bytes: usize) -> Checked {
        let body = Body {
            scheme: abi::Scheme::Ed25519,
            signer: key(9).as_ref().to_vec(),
            network: NETWORK.to_vec(),
            anchor: Tip {
                height: 0,
                id: [0; 32],
            },
            salt: Some(self.operations.len() as u64),
            target: "probe".into(),
            payload: vec![0; bytes],
            client: None,
        };
        let operation = node::played(body, NETWORK).unwrap();
        self.operations.push(operation.clone());
        operation
    }

    /// The one account gives every validator as many operations of `bytes` as its pool takes.
    fn crowd(&mut self, bytes: usize) {
        for at in 0..self.validators.len() {
            loop {
                let operation = self.operation(bytes);
                if !self.validators[at].takes(&operation, Source::Client) {
                    break;
                }
            }
        }
    }

    fn hand_over(&mut self) {
        for validator in &mut self.validators {
            validator.relay.send(&validator.pool, validator.applied);
        }
        self.goes_on_the_lines();
        let lines: Vec<(usize, usize)> = self.on_the_way.keys().copied().collect();
        for (from, to) in lines {
            let brings = 1 + (from + 2 * to + self.height as usize) % 3;
            for _ in 0..brings {
                let on_the_way = self.on_the_way.get_mut(&(from, to));
                let Some((token, frame)) = on_the_way.and_then(VecDeque::pop_front) else {
                    break;
                };
                self.hand(from, to, token, &frame);
            }
        }
        self.goes_on_the_lines();
    }

    /// Puts each frame a relay sent on its line, and brings the names at once.
    fn goes_on_the_lines(&mut self) {
        for from in 0..self.validators.len() {
            for (to, frame) in self.validators[from].frames.take() {
                let giver = &mut self.validators[from];
                giver.queued += 1;
                let token = giver.queued;
                giver.relay.hear(queued(&to, LINK, token));
                let line = (from, self.seat_of(&to));
                let on_the_way = self.on_the_way.entry(line).or_default();
                on_the_way.push_back((token, frame));
            }
            for (to, ids) in self.validators[from].names.take() {
                let at = self.seat_of(&to);
                self.validators[at].relay.named(&ids);
                let giver = &mut self.validators[from];
                giver.relay.hear_of_names(credited(&to, LINK, 1));
            }
        }
    }

    fn hand(&mut self, from: usize, to: usize, token: Token, frame: &[u8]) {
        let number = Frame::decode(frame).unwrap().body.salt.unwrap();
        let operation = self.operations[number as usize].clone();
        let giver = self.validators[from].key.clone();
        let reader = self.validators[to].key.clone();
        let is_taken = self.validators[to].is_handed(&giver, &operation);
        let giver = &mut self.validators[from];
        if !is_taken {
            self.refused += 1;
            giver.relay.hear(refused(&reader, token));
        }
        giver.relay.hear(credited(&reader, LINK, 1));
        giver.relay.send_to(&reader, &giver.pool);
    }

    fn seat_of(&self, key: &PublicKey) -> usize {
        let mut validators = self.validators.iter();
        validators.position(|at| at.key == *key).unwrap()
    }

    /// Everybody agrees on the next maker's block. Answers how many frames it holds.
    fn block(&mut self) -> usize {
        self.height += 1;
        let maker = &self.validators[self.height as usize % self.validators.len()];
        let agreed = maker.agreed.iter();
        let before = Before {
            blocks: agreed.map(|(height, block)| (*height, block)).collect(),
            running: maker.applied + 1,
        };
        let block = maker.pool.next_block(
            self.height,
            all_but_a_part(),
            &before,
            Order::Turns,
            maker.relay.others_hold(),
        );
        let weighed = block
            .into_iter()
            .map(|held| (held.id, EACH + held.frame().len()));
        let block: HashMap<SubmissionId, usize> = weighed.collect();
        for validator in &mut self.validators {
            validator.agreed.push_back((self.height, block.clone()));
            if validator.agreed.len() > validator.behind {
                validator.apply();
            }
        }
        block.len()
    }
}

#[test]
fn one_accounts_operations_all_land_though_they_fill_every_pool_and_no_two_validators_keep_step() {
    for validators in [4, 10] {
        let mut wired = Wired::of(validators);
        wired.crowd(100 << 10);
        let given: usize = (wired.validators.iter())
            .map(|validator| validator.pool.given_by_clients(0).count())
            .sum();
        let mut landed = 0;
        while landed < given {
            wired.hand_over();
            landed += wired.block();
            let in_time = wired.height <= 4 * validators;
            assert!(in_time, "{landed} of {given} landed");
        }
        assert_eq!(wired.refused, 0, "what one took has a place at each other");
    }
}

#[test]
fn the_largest_operation_is_not_passed_for_ever_by_its_accounts_crowd_at_every_validator() {
    let mut wired = Wired::of(4);
    for _ in 0..9 {
        let operation = wired.operation(100 << 10);
        assert!(wired.validators[0].takes(&operation, Source::Client));
    }
    let largest = wired.operation(PART - (4 << 10));
    let id = largest.submission().id();
    assert!(wired.validators[0].takes(&largest, Source::Client));
    while !wired.validators[0].landed.contains(&id) {
        wired.crowd(100 << 10);
        wired.hand_over();
        wired.block();
        let turns = "it lands as its validator makes a block, by the third at the latest";
        assert!(wired.height <= 12, "{turns}");
    }
    assert_eq!(wired.refused, 0);
}

#[test]
fn relayed_frames_are_checked_beside_each_other_and_taken_in_the_order_they_came() {
    let (reading, read) = mpsc::channel(3);
    for byte in [1, 2, 3] {
        let relayed = Relayed {
            peer: key(1),
            frame: Bytes::from(vec![byte]),
            delivery: Delivery::none(),
        };
        assert!(reading.try_send(relayed).is_ok());
    }
    drop(reading);
    let begun = RefCell::new(Vec::new());
    let (over, slow) = oneshot::channel::<()>();
    let slow = slow.shared();
    let check = |frame: Bytes| {
        begun.borrow_mut().push(frame[0]);
        let waits = (frame[0] == 1).then(|| slow.clone());
        async move {
            if let Some(slow) = waits {
                let _ = slow.await;
            }
        }
    };
    let mut taken = pin!(checked(read, 2, check));
    assert!(taken.next().now_or_never().is_none());
    assert_eq!(*begun.borrow(), [1, 2]);
    over.send(()).unwrap();
    let order = taken.map(|(relayed, ())| relayed.frame[0]).collect();
    let order: Vec<u8> = order.now_or_never().unwrap();
    assert_eq!(order, [1, 2, 3]);
}
