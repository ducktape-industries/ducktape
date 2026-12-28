use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use futures::FutureExt as _;

use super::*;
use crate::{Frame, Way};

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
    let (stated, mut fates) = lanes.register(CHANNEL, 1);
    let mut linked = || match fates.try_recv() {
        Ok(Fate::Linked { link, .. }) => link,
        told => panic!("{told:?} where a link came up"),
    };
    assert_eq!(stated.way(&peer), Way::NoLink);
    let credit = || Frame::Credit {
        channel: CHANNEL,
        amount: 1,
    };
    let (_first, mut before, first) = lane(&lanes, &peer);
    assert_eq!(stated.way(&peer), Way::Plain(linked()));
    let (_second, mut after, second) = lane(&lanes, &peer);
    let newer = Way::Plain(linked());
    assert_eq!(stated.way(&peer), newer);
    first.hear(credit()).unwrap();
    before.turned().now_or_never().unwrap().unwrap().unwrap();
    assert_eq!(stated.way(&peer), newer);

    drop(before);
    assert_eq!(stated.way(&peer), newer);
    second.hear(credit()).unwrap();
    after.turned().now_or_never().unwrap().unwrap().unwrap();
    assert_eq!(stated.way(&peer), Way::Stated { asks: 1 });
    drop(after);
    assert_eq!(stated.way(&peer), Way::NoLink);
}
