use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use futures::FutureExt as _;

use super::*;

const CHANNEL: Channel = 9;
const LINK: Link = 4;

struct Bench {
    peer: PublicKey,
    declared: Declared<PublicKey>,
    lane: Lane<PublicKey, &'static str>,
    hearing: Hearing,
    stated: Stated<PublicKey>,
    fates: mpsc::UnboundedReceiver<Fate<PublicKey>>,
    router: mpsc::UnboundedSender<Handed<&'static str>>,
}

fn bench(burst: u64) -> Bench {
    let peer = PrivateKey::from_seed(1).public_key();
    let declared = Declared::default();
    let (stated, mut fates) = Stated::new(CHANNEL, burst);
    let (router, handed) = mpsc::unbounded_channel();
    let (lane, hearing) = Lane::new(
        peer.clone(),
        LINK,
        declared.clone(),
        BTreeMap::from([(CHANNEL, stated.clone())]),
        handed,
    );
    let linked = Fate::Linked {
        peer: peer.clone(),
        link: LINK,
    };
    assert_eq!(fates.try_recv().unwrap(), linked);
    Bench {
        peer,
        declared,
        lane,
        hearing,
        stated,
        fates,
        router,
    }
}

impl Bench {
    fn turned(&mut self) -> Vec<Written<&'static str>> {
        let turned = self.lane.turned().now_or_never();
        turned.expect("nothing happened").unwrap().unwrap()
    }

    fn idle(&mut self) -> bool {
        self.lane.turned().now_or_never().is_none()
    }

    fn send(&self) -> Token {
        self.hand("ask", false)
    }

    fn hand(&self, message: &'static str, priority: bool) -> Token {
        let token = self.stated.token(&self.peer).unwrap();
        let handed = Handed {
            channel: CHANNEL,
            token,
            message,
            priority,
        };
        assert!(self.router.send(handed).is_ok());
        token
    }
}

fn credit(amount: u64) -> Frame {
    Frame::Credit {
        channel: CHANNEL,
        amount,
    }
}

fn message(token: Token) -> Frame {
    Frame::Stated {
        channel: CHANNEL,
        token,
        message: IoBuf::from(b"ask"),
    }
}

#[test]
fn a_link_writes_no_frame_of_ours_until_its_peer_is_declared() {
    let mut bench = bench(2);
    assert!(bench.idle());
    bench.declared.declare([bench.peer.clone()]);
    assert_eq!(bench.turned(), [Written::Frame(credit(2))]);
    assert!(bench.idle());
}

fn still_declared(answer: Option<Frame>) -> bool {
    let mut bench = bench(1);
    bench.declared.declare([bench.peer.clone()]);
    bench.turned();
    if let Some(frame) = answer {
        assert!(bench.hearing.hear(frame).unwrap().is_none());
    }
    bench.lane.ending().ended();
    let next = bench.declared.activation(&bench.peer);
    next.wait().now_or_never() == Some(true)
}

#[test]
fn a_peer_that_ends_its_link_without_an_answer_is_written_none_until_declared_again() {
    let before = Frame::CreditBefore {
        channel: CHANNEL,
        amount: 1,
    };
    assert!(still_declared(Some(credit(1))));
    assert!(!still_declared(Some(before)));
    assert!(!still_declared(None));

    let mut undeclared = bench(1);
    assert!(undeclared.idle());
    undeclared.lane.ending().ended();
    undeclared.declared.declare([undeclared.peer.clone()]);
    assert_eq!(undeclared.turned(), [Written::Frame(credit(1))]);
}

#[test]
fn a_message_is_sent_once_the_peer_credits_the_link_and_its_token_is_told() {
    let mut bench = bench(1);
    assert_eq!(bench.stated.token(&bench.peer), Err(Refusal::NotStated));
    bench.hearing.hear(credit(1)).unwrap();
    assert!(bench.turned().is_empty());
    let token = bench.send();
    assert_eq!(bench.turned(), [Written::Message("ask")]);
    let peer = bench.peer.clone();
    let credited = Fate::Credited {
        peer: peer.clone(),
        link: LINK,
        amount: 1,
    };
    let queued = Fate::Queued {
        peer,
        token,
        link: LINK,
    };
    assert_eq!(bench.fates.try_recv().unwrap(), credited);
    assert_eq!(bench.fates.try_recv().unwrap(), queued);
}

#[test]
fn a_message_with_priority_goes_ahead_of_those_that_wait() {
    let mut bench = bench(4);
    bench.hearing.hear(credit(4)).unwrap();
    bench.turned();
    bench.hand("first operation", false);
    bench.hand("second operation", false);
    assert_eq!(bench.turned(), [Written::Message("first operation")]);
    bench.hand("list", true);
    bench.hand("answer", true);
    for message in ["list", "answer", "second operation"] {
        assert_eq!(bench.turned(), [Written::Message(message)]);
    }
    assert!(bench.idle());
}

#[test]
fn a_peer_is_heard_and_credited_while_messages_wait_for_it() {
    let mut bench = bench(3);
    bench.declared.declare([bench.peer.clone()]);
    bench.turned();
    bench.hearing.hear(credit(3)).unwrap();
    bench.turned();
    while bench.fates.try_recv().is_ok() {}
    for _ in 0..3 {
        bench.send();
    }
    let received = bench.hearing.hear(message(7)).unwrap().unwrap();
    drop(received.ticket.taken());
    bench.hearing.hear(credit(1)).unwrap();
    let written = [Written::Message("ask"), Written::Frame(credit(1))];
    assert_eq!(bench.turned(), written);
    let credited = Fate::Credited {
        peer: bench.peer.clone(),
        link: LINK,
        amount: 1,
    };
    assert!(matches!(bench.fates.try_recv(), Ok(Fate::Queued { .. })));
    assert_eq!(bench.fates.try_recv().unwrap(), credited);
    assert_eq!(bench.turned(), [Written::Message("ask")]);
}

#[test]
fn a_message_gives_its_room_back_once_its_reader_is_done_with_it() {
    let mut bench = bench(1);
    bench.declared.declare([bench.peer.clone()]);
    bench.turned();
    let received = bench.hearing.hear(message(7)).unwrap().unwrap();
    assert_eq!(received.message, IoBuf::from(b"ask"));
    let delivery = received.ticket.taken();
    assert!(delivery.is_stated());
    assert!(bench.idle());
    drop(delivery);
    assert_eq!(bench.turned(), [Written::Frame(credit(1))]);

    let received = bench.hearing.hear(message(8)).unwrap().unwrap();
    received.ticket.taken().refuse();
    let refused = Frame::Refused {
        channel: CHANNEL,
        token: 8,
    };
    let answered = [Written::Frame(refused), Written::Frame(credit(1))];
    assert_eq!(bench.turned(), answered);
}

#[test]
fn a_peer_past_its_credit_breaks_the_link() {
    let mut bench = bench(1);
    let uncredited = bench.hearing.hear(message(1));
    assert_eq!(uncredited.err(), Some(Broken::OverCredit));
    bench.declared.declare([bench.peer.clone()]);
    bench.turned();
    assert!(bench.hearing.hear(message(2)).is_ok());
    assert_eq!(
        bench.hearing.hear(message(3)).err(),
        Some(Broken::OverCredit)
    );
}

#[test]
fn an_ended_link_refuses_what_waited_for_it_and_then_tells_its_end() {
    let mut bench = bench(1);
    bench.hearing.hear(credit(1)).unwrap();
    bench.turned();
    let token = bench.send();
    let Bench {
        peer,
        lane,
        stated,
        mut fates,
        router,
        ..
    } = bench;
    drop(lane);
    assert!(!stated.states(&peer));
    fates.try_recv().unwrap();
    let refused = Fate::Refused {
        peer: peer.clone(),
        token,
        why: Refusal::NoLink,
    };
    let ended = Fate::Ended { peer, link: LINK };
    assert_eq!(fates.try_recv().unwrap(), refused);
    assert_eq!(fates.try_recv().unwrap(), ended);
    assert!(router.is_closed());
}
