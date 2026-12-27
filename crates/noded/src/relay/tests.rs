// The relay against a scripted sender.

use std::cell::RefCell;
use std::collections::HashSet;
use std::pin::pin;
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
use host::Tip;
use node::pool::Weights;
use node::{Checked, Frame, Preconfirm, Signing as _, Source, Verified};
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

type Sent = Vec<(PublicKey, Vec<u8>)>;

#[derive(Clone, Default)]
struct Scripted {
    stated: Arc<Mutex<HashSet<PublicKey>>>,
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

    fn take(&self) -> Sent {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }
}

struct Unpaced {
    to: Vec<PublicKey>,
    sent: Arc<Mutex<Sent>>,
}

impl CheckedSender for Unpaced {
    type PublicKey = PublicKey;

    fn recipients(&self) -> Vec<PublicKey> {
        self.to.clone()
    }

    fn send(self, message: impl Into<IoBufs> + Send, _: bool) -> Unreliable<Feedback> {
        let bytes = message.into().coalesce().as_ref().to_vec();
        let mut sent = self.sent.lock().unwrap();
        for peer in self.to {
            sent.push((peer, bytes.clone()));
        }
        Unreliable::Outcome(Feedback::Ok)
    }
}

impl LimitedSender for Scripted {
    type PublicKey = PublicKey;
    type Checked<'a> = Unpaced;

    fn check(&mut self, recipients: Recipients<PublicKey>) -> Result<Unpaced, SystemTime> {
        let Recipients::Some(to) = recipients else {
            panic!("the relay names each validator");
        };
        Ok(Unpaced {
            to,
            sent: self.sent.clone(),
        })
    }

    fn send_stated(
        &mut self,
        peer: PublicKey,
        message: impl Into<IoBufs> + Send,
        _: bool,
    ) -> Result<Token, Refusal> {
        if !self.states(&peer) {
            return Err(Refusal::NotStated);
        }
        let bytes = message.into().coalesce().as_ref().to_vec();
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

fn to(peer: &PublicKey, frames: &[&Checked]) -> Sent {
    frames
        .iter()
        .map(|frame| (peer.clone(), frame.frame().to_vec()))
        .collect()
}

#[test]
fn a_validator_is_handed_no_more_than_it_has_room_for_and_the_rest_as_it_makes_room() {
    let validator = key(1);
    let sender = Scripted::stating(std::slice::from_ref(&validator));
    let mut relay = Relay::new(key(0), sender.clone(), &[key(0), validator.clone()]);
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
    let mut relay = Relay::new(key(0), sender.clone(), std::slice::from_ref(&validator));
    let (first, second) = (frame(b"1"), frame(b"2"));
    let mut pool = holding(&[&first]);

    relay.hear(credited(&validator, 1, 9));
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&validator, &[&first]));

    admit(&mut pool, &second, Party::Strangers, Source::Client);
    relay.hear(credited(&validator, 2, 9));
    relay.hear(Fate::Ended {
        peer: validator.clone(),
        link: 1,
    });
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
    let mut relay = Relay::new(key(0), sender.clone(), std::slice::from_ref(&early));
    let (given, relayed) = (frame(b"1"), frame(b"2"));
    let mut pool = holding(&[&given]);
    admit(&mut pool, &relayed, Party::Strangers, Source::Peer);
    relay.hear(credited(&early, 1, 9));
    relay.hear(credited(&late, 2, 9));
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&early, &[&given]));

    relay.seat(&[early, late.clone()]);
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&late, &[&given]));
}

#[test]
fn a_validator_whose_link_states_nothing_takes_each_frame_once_an_epoch() {
    let validator = key(1);
    let sender = Scripted::default();
    let mut relay = Relay::new(key(0), sender.clone(), std::slice::from_ref(&validator));
    let given = frame(b"1");
    let pool = holding(&[&given]);
    relay.send(&pool, 0);
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&validator, &[&given]));

    relay.seat(std::slice::from_ref(&validator));
    relay.send(&pool, 0);
    assert_eq!(sender.take(), to(&validator, &[&given]));
}

#[test]
fn a_frame_a_validator_had_no_room_for_is_handed_again_after_the_next_block_unless_that_carried_it()
{
    let validator = key(1);
    let sender = Scripted::stating(std::slice::from_ref(&validator));
    let mut relay = Relay::new(key(0), sender.clone(), std::slice::from_ref(&validator));
    let (first, second, third) = (frame(b"1"), frame(b"2"), frame(b"3"));
    let mut pool = holding(&[&first, &second, &third]);
    let refused = |token| Fate::Refused {
        peer: validator.clone(),
        token,
        why: Refusal::Closed,
    };

    relay.hear(credited(&validator, 1, 9));
    relay.send(&pool, 0);
    assert_eq!(sender.take().len(), 3);
    relay.hear(refused(1));
    relay.hear(refused(2));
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
    let mut relay = Relay::new(key(0), sender.clone(), std::slice::from_ref(&validator));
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
