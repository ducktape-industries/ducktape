use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use futures::FutureExt as _;

use super::*;
use crate::Frame;

const CHANNEL: Channel = 9;

fn handed(token: u64) -> Handed<()> {
    Handed {
        channel: CHANNEL,
        token,
        message: (),
        priority: false,
    }
}

fn lane(
    lanes: &Lanes<PublicKey>,
    peer: &PublicKey,
) -> (
    mpsc::UnboundedSender<Handed<()>>,
    Lane<PublicKey, ()>,
    Hearing,
) {
    let (router, waiting) = mpsc::unbounded_channel();
    let (lane, hearing) = lanes.lane(peer.clone(), waiting);
    (router, lane, hearing)
}

#[test]
fn a_message_no_link_took_is_told_to_its_channel() {
    let peer = PrivateKey::from_seed(1).public_key();
    let mut lanes = Lanes::<PublicKey>::default();
    let (_, mut fates) = lanes.register(CHANNEL, 1);
    lanes.unlinked(peer.clone(), handed(3));
    let refused = Fate::Refused {
        peer,
        token: 3,
        why: Refusal::NoLink,
    };
    assert_eq!(fates.try_recv().unwrap(), refused);
}

#[test]
fn a_link_that_ends_late_leaves_the_one_that_took_its_place() {
    let peer = PrivateKey::from_seed(1).public_key();
    let mut lanes = Lanes::<PublicKey>::default();
    let (stated, _fates) = lanes.register(CHANNEL, 1);
    let credit = || Frame::Credit {
        channel: CHANNEL,
        amount: 1,
    };
    let (_first, mut before, hearing) = lane(&lanes, &peer);
    hearing.hear(credit()).unwrap();
    before.turned().now_or_never().unwrap().unwrap().unwrap();
    let (_second, mut after, hearing) = lane(&lanes, &peer);
    hearing.hear(credit()).unwrap();
    after.turned().now_or_never().unwrap().unwrap().unwrap();

    drop(before);
    assert!(stated.states(&peer));
    assert_eq!(stated.asks(&peer) as u64, stated.burst().1.div_ceil(2));
    drop(after);
    assert!(!stated.states(&peer));
    assert_eq!(stated.asks(&peer), 0);
}
