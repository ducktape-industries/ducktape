//! Stated delivery between two members, each on an authenticated network of its own. Both dial, and
//! a dial the other side refuses ends that link with nothing heard on it, so what a member is owed is
//! waited for past such a link.
use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_cryptography::{ChaCha20Poly1305, Signer as _};
use commonware_p2p::authenticated::lookup::{Config, Declared, Network, Oracle, Receiver, Sender};
use commonware_p2p::{
    Address, AddressableManager as _, CheckedSender as _, Delivery, Fate, Heard,
    LimitedSender as _, Receiver as _, Recipients, Refusal,
};
use commonware_resolver::Resolver as _;
use commonware_resolver::p2p::mocks::{Consumer, Key, Producer};
use commonware_resolver::p2p::{self as resolver, Engine};
use commonware_runtime::deterministic::{Context, Runner};
use commonware_runtime::{Clock as _, Handle, IoBuf, Quota, Runner as _, Supervisor as _};
use commonware_stream::cups::{self, Cups};
use commonware_stream::sake::{self, Sake};
use commonware_utils::ordered::Map;
use commonware_utils::{NZDuration, NZU32, NZUsize};
use stated_delivery::Link;

const CHANNEL: u64 = 0;
const NEWER: u64 = 1;
const VOTES: u64 = 2;
const SETTLED: Duration = Duration::from_secs(10);
const LONGER_THAN_A_LINK_TAKES: Duration = Duration::from_secs(60);

struct Member {
    key: PublicKey,
    sender: Sender<PublicKey, Context>,
    receiver: Receiver<PublicKey>,
    newer: Option<(Sender<PublicKey, Context>, Receiver<PublicKey>)>,
    votes: (Sender<PublicKey, Context>, Receiver<PublicKey>),
    declared: Declared<PublicKey>,
    running: Handle<()>,
    oracle: Oracle<PublicKey>,
}

fn key(seed: u16) -> PrivateKey {
    PrivateKey::from_seed(u64::from(seed))
}

fn address(seed: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 3_000 + seed))
}

fn member(context: Context, seed: u16, listen: SocketAddr) -> Member {
    member_reading(context, seed, listen, false)
}

fn member_reading(context: Context, seed: u16, listen: SocketAddr, newer: bool) -> Member {
    let sake = Sake {
        signer: key(seed),
        synchrony_bound: Duration::from_secs(5),
        max_handshake_age: Duration::from_secs(10),
        version: sake::Version::V1,
    };
    let config = Config::local(
        Cups::<_, ChaCha20Poly1305>::new(sake, cups::Version::V1),
        b"stated-delivery",
        listen,
        NZUsize!(2),
        1_024,
        NZUsize!(64),
    );
    let (mut network, mut oracle) = Network::new(context, config);
    let members = [1, 2].map(|seed| (key(seed).public_key(), Address::from(address(seed))));
    let _ = oracle.track(0, Map::try_from(members).unwrap());
    let (sender, receiver) = network.register_stated(CHANNEL, Quota::per_second(NZU32!(1)));
    let newer = newer.then(|| network.register_stated(NEWER, Quota::per_second(NZU32!(1))));
    let votes = network.register(VOTES, Quota::per_second(NZU32!(1)));
    let declared = network.declared();
    Member {
        key: key(seed).public_key(),
        sender,
        receiver,
        newer,
        votes,
        declared,
        running: network.start(),
        oracle,
    }
}

impl Member {
    async fn fate(&mut self) -> Fate<PublicKey> {
        loop {
            if let Heard::Fate(fate) = self.receiver.recv_stated().await.unwrap() {
                return fate;
            }
        }
    }

    async fn message(&mut self) -> (IoBuf, Delivery) {
        loop {
            match self.receiver.recv_stated().await.unwrap() {
                Heard::Message((_, message), delivery) => return (message, delivery),
                Heard::Fate(Fate::Linked { .. } | Fate::Ended { .. }) => {}
                Heard::Fate(fate) => panic!("{fate:?} where a message was due"),
            }
        }
    }

    async fn credited(&mut self, context: &Context, by: &Declared<PublicKey>) -> (Link, u64) {
        loop {
            by.declare([self.key.clone()]);
            commonware_macros::select! {
                fate = self.fate() => {
                    if let Fate::Credited { link, amount, .. } = fate {
                        return (link, amount);
                    }
                },
                () = context.sleep(SETTLED) => {},
            }
        }
    }

    async fn reads_with_no_credit(&mut self, context: &Context) -> bool {
        let settled = context.current() + SETTLED;
        let mut read = false;
        loop {
            commonware_macros::select! {
                heard = self.receiver.recv_stated() => match heard.unwrap() {
                    Heard::Message(..) => read = true,
                    Heard::Fate(Fate::Linked { .. } | Fate::Ended { .. }) => {}
                    Heard::Fate(fate) => panic!("{fate:?} from a member that declared none"),
                },
                () = context.sleep_until(settled) => { return read; },
            }
        }
    }

    async fn send_plain(&mut self, context: &Context, to: &PublicKey) {
        loop {
            let limited = match self.sender.check(Recipients::One(to.clone())) {
                Ok(checked) => {
                    let _ = checked.send(IoBuf::from(b"plain"), false);
                    return;
                }
                Err(until) => until,
            };
            context.sleep_until(limited).await;
        }
    }
}

fn resolving(
    context: Context,
    member: Member,
    consumer: Consumer<Key, Bytes>,
    producer: Producer<Key, Bytes>,
) -> resolver::Mailbox<Key, PublicKey> {
    let config = resolver::Config {
        peer_provider: member.oracle.clone(),
        blocker: member.oracle,
        consumer,
        producer,
        mailbox_size: NZUsize!(8),
        me: Some(member.key),
        fetch_timeout: NZDuration!(LONGER_THAN_A_LINK_TAKES),
        fetch_retry_delay: LONGER_THAN_A_LINK_TAKES,
        priority_requests: false,
        priority_responses: false,
    };
    let (engine, mailbox) = Engine::new(context, config);
    engine.start((member.sender, member.receiver));
    mailbox
}

#[test]
fn what_a_member_asks_before_its_first_link_is_answered_as_that_comes_up() {
    Runner::default().start(|context| async move {
        let asks = member(context.child("asks"), 1, address(1));
        let (consumer, mut answers) = Consumer::new();
        let nothing = Producer::default();
        let mut asking = resolving(context.child("asking"), asks, consumer, nothing);
        asking.fetch(Key(7));
        context.sleep(SETTLED).await;

        let holds = member(context.child("holds"), 2, address(2));
        let mut held = Producer::default();
        held.insert(Key(7), Bytes::from_static(b"block"));
        let _holding = resolving(context.child("holding"), holds, Consumer::dummy(), held);
        commonware_macros::select! {
            answer = answers.recv() => {
                assert_eq!(answer.unwrap(), (Key(7), Bytes::from_static(b"block")));
            },
            () = context.sleep(SETTLED) => panic!("asked again on time and not as the link came up"),
        }
    });
}

#[test]
fn a_full_reader_keeps_a_stated_message_and_its_sender_hears_all_that_becomes_of_it() {
    Runner::default().start(|context| async move {
        let mut asks = member(context.child("asks"), 1, address(1));
        let mut reads = member(context.child("reads"), 2, address(2));
        let peer = reads.key.clone();
        let (link, burst) = asks.credited(&context, &reads.declared).await;
        assert_eq!(burst, 1);
        let credit = Fate::Credited {
            peer: peer.clone(),
            link,
            amount: 1,
        };

        let room = reads.receiver.capacity().get();
        for _ in 0..=room {
            asks.send_plain(&context, &peer).await;
        }
        context.sleep(SETTLED).await;
        let stated = IoBuf::from(b"stated");
        let sent = asks.sender.send_stated(peer.clone(), stated.clone(), false);
        let token = sent.unwrap();
        let queued = Fate::Queued {
            peer: peer.clone(),
            token,
            link,
        };
        assert_eq!(asks.fate().await, queued);
        context.sleep(SETTLED).await;
        for _ in 0..room {
            assert_eq!(reads.message().await.0, IoBuf::from(b"plain"));
        }
        let (kept, delivery) = reads.message().await;
        assert_eq!(kept, stated);
        delivery.refuse();
        let refused = Fate::Refused {
            peer: peer.clone(),
            token,
            why: Refusal::NoSubchannel,
        };
        assert_eq!(asks.fate().await, refused);
        assert_eq!(asks.fate().await, credit);

        reads.running.abort();
        let ended = Fate::Ended {
            peer: peer.clone(),
            link,
        };
        assert_eq!(asks.fate().await, ended);
        let sent = asks.sender.send_stated(peer, stated, false);
        assert_eq!(sent, Err(Refusal::NotStated));
    });
}

#[test]
fn a_vote_waits_for_none_of_the_stated_messages_before_it_however_many_they_are() {
    Runner::default().start(|context| async move {
        let mut asks = member(context.child("asks"), 1, address(1));
        let mut reads = member(context.child("reads"), 2, address(2));
        let peer = reads.key.clone();
        asks.credited(&context, &reads.declared).await;

        let start = context.current();
        for _ in 0..8 {
            let stated = IoBuf::from(b"stated");
            let sent = asks.sender.send_stated(peer.clone(), stated, false);
            sent.unwrap();
            reads.message().await;
            while !matches!(asks.fate().await, Fate::Credited { .. }) {}
        }
        let (votes, _) = &mut asks.votes;
        let vote = votes.check(Recipients::One(peer)).unwrap();
        let _ = vote.send(IoBuf::from(b"vote"), true);
        reads.votes.1.recv().await.unwrap();
        let waited = context.current().duration_since(start).unwrap();
        assert!(
            waited < Duration::from_secs(1),
            "{waited:?}, where the channel's quota is one message a second"
        );
    });
}

#[test]
fn a_member_whose_link_ended_with_no_answer_is_written_none_until_declared_again() {
    Runner::default().start(|context| async move {
        let mut writes = member(context.child("writes"), 1, address(1));
        let mut silent = member(context.child("silent"), 2, address(2));
        let peer = silent.key.clone();
        silent.credited(&context, &writes.declared).await;
        silent.running.abort();
        context.sleep(SETTLED).await;

        let moved = address(3);
        let mut again = member(context.child("again"), 2, moved);
        let moves = [(peer.clone(), Address::from(moved))];
        let _ = writes.oracle.overwrite(Map::try_from(moves).unwrap());
        writes.send_plain(&context, &peer).await;
        while !again.reads_with_no_credit(&context).await {
            writes.send_plain(&context, &peer).await;
        }
        again.credited(&context, &writes.declared).await;
    });
}

#[test]
fn a_member_whose_build_knows_no_such_channel_keeps_its_link_and_is_stated_none_on_it() {
    Runner::default().start(|context| async move {
        let mut newer = member_reading(context.child("newer"), 1, address(1), true);
        let mut older = member(context.child("older"), 2, address(2));
        let (peer, asker) = (older.key.clone(), newer.key.clone());
        newer.credited(&context, &older.declared).await;
        let (link, _) = older.credited(&context, &newer.declared).await;

        let (sender, _) = newer.newer.as_mut().unwrap();
        assert!(!sender.states(&peer));
        let sent = sender.send_stated(peer.clone(), IoBuf::from(b"newer"), false);
        assert_eq!(sent, Err(Refusal::NotStated));

        let stated = IoBuf::from(b"stated");
        let sent = newer.sender.send_stated(peer, stated.clone(), false);
        sent.unwrap();
        assert_eq!(older.message().await.0, stated);
        let sent = older.sender.send_stated(asker.clone(), stated, false);
        let queued = Fate::Queued {
            peer: asker,
            token: sent.unwrap(),
            link,
        };
        assert_eq!(older.fate().await, queued);
    });
}
