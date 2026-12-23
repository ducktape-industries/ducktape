// The relay against a scripted sender.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use commonware_actor::{Feedback, Unreliable};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_p2p::{CheckedSender, Fate, LimitedSender, Recipients, Refusal, Token};
use commonware_runtime::IoBufs;
use host::Tip;
use node::pool::Pool;
use node::{Checked, Frame, Signing as _, Source, Verified};

use super::Relay;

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
    let mut pool = Pool::new(Verified::new(NETWORK));
    for frame in frames {
        pool.admit((*frame).clone(), None, Source::Client);
    }
    pool
}

type Sent = Vec<(PublicKey, Vec<u8>)>;

#[derive(Clone, Default)]
struct Scripted {
    stated: Arc<Mutex<HashSet<PublicKey>>>,
    sent: Arc<Mutex<Sent>>,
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
        Ok(0)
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
    relay.send(&pool);
    assert_eq!(sender.take(), to(&validator, &[&first, &second]));
    relay.send(&pool);
    assert!(sender.take().is_empty());

    relay.hear(credited(&validator, 1, 1));
    relay.send(&pool);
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
    relay.send(&pool);
    assert_eq!(sender.take(), to(&validator, &[&first]));

    pool.admit(second.clone(), None, Source::Client);
    relay.hear(credited(&validator, 2, 9));
    relay.hear(Fate::Ended {
        peer: validator.clone(),
        link: 1,
    });
    relay.hear(credited(&validator, 1, 9));
    relay.send(&pool);
    assert_eq!(sender.take(), to(&validator, &[&first, &second]));
    relay.send(&pool);
    assert!(sender.take().is_empty());
}

#[test]
fn a_validator_seated_later_takes_the_frames_held_since_before() {
    let (early, late) = (key(1), key(2));
    let sender = Scripted::stating(&[early.clone(), late.clone()]);
    let mut relay = Relay::new(key(0), sender.clone(), std::slice::from_ref(&early));
    let (given, relayed) = (frame(b"1"), frame(b"2"));
    let mut pool = holding(&[&given]);
    pool.admit(relayed, None, Source::Peer);
    relay.hear(credited(&early, 1, 9));
    relay.hear(credited(&late, 2, 9));
    relay.send(&pool);
    assert_eq!(sender.take(), to(&early, &[&given]));

    relay.seat(&[early, late.clone()]);
    relay.send(&pool);
    assert_eq!(sender.take(), to(&late, &[&given]));
}

#[test]
fn a_validator_whose_link_states_nothing_takes_each_frame_once_an_epoch() {
    let validator = key(1);
    let sender = Scripted::default();
    let mut relay = Relay::new(key(0), sender.clone(), std::slice::from_ref(&validator));
    let given = frame(b"1");
    let pool = holding(&[&given]);
    relay.send(&pool);
    relay.send(&pool);
    assert_eq!(sender.take(), to(&validator, &[&given]));

    relay.seat(std::slice::from_ref(&validator));
    relay.send(&pool);
    assert_eq!(sender.take(), to(&validator, &[&given]));
}
