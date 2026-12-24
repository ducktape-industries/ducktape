//! The mux and the resolver over a channel whose links the test plays: a stated send's fate is all
//! they go by.
use std::collections::HashSet;
use std::io;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use commonware_actor::{Feedback, Unreliable};
use commonware_codec::Encode as _;
use commonware_codec::varint::UInt;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_p2p::utils::StaticProvider;
use commonware_p2p::utils::mux::Muxer;
use commonware_p2p::{
    BlockedSubscription, Blocker, Channel, CheckedSender, Delivery, Fate, Heard, LimitedSender,
    Message, Receiver, Recipients, Refusal, Token,
};
use commonware_resolver::Resolver as _;
use commonware_resolver::p2p::mocks::{Consumer, Key, Producer};
use commonware_resolver::p2p::{Config, Engine};
use commonware_runtime::{Clock as _, IoBuf, IoBufs, Runner as _, Supervisor as _, deterministic};
use commonware_utils::channel::{mpsc, ring};
use commonware_utils::ordered::Set;
use commonware_utils::sync::Mutex;
use commonware_utils::{NZDuration, NZUsize};

const TIMEOUT: Duration = Duration::from_secs(60);
const RETRY: Duration = Duration::from_secs(10);

fn key(seed: u64) -> PublicKey {
    PrivateKey::from_seed(seed).public_key()
}

#[derive(Debug)]
struct Sent {
    peer: PublicKey,
    token: Option<Token>,
    bytes: IoBuf,
}

#[derive(Clone, Debug)]
struct Links {
    sent: mpsc::UnboundedSender<Sent>,
    tokens: Arc<AtomicU64>,
    stating: Arc<Mutex<HashSet<PublicKey>>>,
}

impl Links {
    fn new() -> (Links, mpsc::UnboundedReceiver<Sent>) {
        let (sent, written) = mpsc::unbounded_channel();
        let links = Links {
            sent,
            tokens: Arc::default(),
            stating: Arc::default(),
        };
        (links, written)
    }

    fn state(&self, peer: &PublicKey) {
        self.stating.lock().insert(peer.clone());
    }

    fn end(&self, peer: &PublicKey) {
        self.stating.lock().remove(peer);
    }
}

struct Checked {
    sent: mpsc::UnboundedSender<Sent>,
    peer: PublicKey,
}

impl CheckedSender for Checked {
    type PublicKey = PublicKey;

    fn recipients(&self) -> Vec<PublicKey> {
        vec![self.peer.clone()]
    }

    fn send(self, message: impl Into<IoBufs> + Send, _: bool) -> Unreliable<Feedback> {
        let _ = self.sent.send(Sent {
            peer: self.peer,
            token: None,
            bytes: message.into().coalesce(),
        });
        Unreliable::new(Feedback::Ok)
    }
}

impl LimitedSender for Links {
    type PublicKey = PublicKey;
    type Checked<'a> = Checked;

    fn check(&mut self, recipients: Recipients<PublicKey>) -> Result<Checked, SystemTime> {
        let Recipients::One(peer) = recipients else {
            panic!("a request goes to one peer");
        };
        Ok(Checked {
            sent: self.sent.clone(),
            peer,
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
        let token = self.tokens.fetch_add(1, Ordering::Relaxed);
        let _ = self.sent.send(Sent {
            peer,
            token: Some(token),
            bytes: message.into().coalesce(),
        });
        Ok(token)
    }

    fn states(&self, peer: &PublicKey) -> bool {
        self.stating.lock().contains(peer)
    }
}

#[derive(Debug)]
struct Script(mpsc::UnboundedReceiver<Heard<PublicKey>>);

impl Receiver for Script {
    type Error = io::Error;
    type PublicKey = PublicKey;

    async fn recv(&mut self) -> io::Result<Message<PublicKey>> {
        loop {
            if let Heard::Message(message, _) = self.recv_stated().await? {
                return Ok(message);
            }
        }
    }

    async fn recv_stated(&mut self) -> io::Result<Heard<PublicKey>> {
        let heard = self.0.recv().await;
        heard.ok_or_else(|| io::Error::other("the script is over"))
    }

    fn capacity(&self) -> NonZeroUsize {
        NonZeroUsize::MIN
    }
}

fn muxed(subchannel: Channel, bytes: &'static [u8]) -> IoBuf {
    let mut message = IoBufs::from(IoBuf::from(bytes));
    message.prepend(UInt(subchannel).encode().into());
    message.coalesce()
}

#[test]
fn a_subchannel_states_its_sends_hears_every_fate_and_refuses_what_none_takes() {
    deterministic::Runner::default().start(|context| async move {
        let peer = key(1);
        let (links, mut sent) = Links::new();
        let (heard, script) = mpsc::unbounded_channel();
        let (muxer, mut handle) = Muxer::new(context.child("muxer"), links.clone(), Script(script));
        let _running = muxer.start();
        let (mut asking, mut seven) = handle.register(7).await.unwrap();

        assert!(!asking.states(&peer));
        links.state(&peer);
        assert!(asking.states(&peer));
        let token = asking.send_stated(peer.clone(), IoBuf::from(b"ask"), false);
        let asked = sent.recv().await.unwrap();
        assert_eq!((asked.token, asked.bytes), (token.ok(), muxed(7, b"ask")));

        let (refused, mut refusals) = mpsc::unbounded_channel::<u8>();
        let message = |subchannel, bytes, mark: u8| {
            let refused = refused.clone();
            let refusal = Delivery::new(move || {
                let _ = refused.send(mark);
            });
            Heard::Message((peer.clone(), muxed(subchannel, bytes)), refusal)
        };
        heard.send(message(9, b"unread", 1)).unwrap();
        assert_eq!(refusals.recv().await, Some(1));
        heard.send(message(7, b"kept", 2)).unwrap();
        heard.send(message(7, b"past its room", 3)).unwrap();
        assert_eq!(refusals.recv().await, Some(3));
        let Heard::Message((_, kept), _) = seven.recv_stated().await.unwrap() else {
            panic!("a fate where the kept message was due");
        };
        assert_eq!(kept, IoBuf::from(b"kept"));

        let ended = Fate::Ended { peer, link: 3 };
        heard.send(Heard::Fate(ended.clone())).unwrap();
        let Heard::Fate(fate) = seven.recv_stated().await.unwrap() else {
            panic!("a message where the fate was due");
        };
        assert_eq!(fate, ended);
        assert!(refusals.try_recv().is_err());
    });
}

#[derive(Clone)]
struct Nobody;

impl Blocker for Nobody {
    type PublicKey = PublicKey;

    fn block(&mut self, _: PublicKey) -> Feedback {
        Feedback::Ok
    }

    fn blocked(&mut self) -> BlockedSubscription<PublicKey> {
        ring::channel(NZUsize!(1)).1
    }
}

#[test]
fn a_stated_fetch_is_asked_again_on_its_fate_and_never_on_time() {
    deterministic::Runner::default().start(|context| async move {
        let (me, one, two) = (key(0), key(1), key(2));
        let members = Set::from_iter_dedup([me.clone(), one.clone(), two.clone()]);
        let (links, mut sent) = Links::new();
        let (heard, script) = mpsc::unbounded_channel();
        let (engine, mut resolver) = Engine::new(
            context.child("resolver"),
            Config {
                peer_provider: StaticProvider::new(0, members),
                blocker: Nobody,
                consumer: Consumer::dummy(),
                producer: Producer::<Key, Vec<u8>>::default(),
                mailbox_size: NZUsize!(8),
                me: Some(me),
                fetch_timeout: NZDuration!(TIMEOUT),
                fetch_retry_delay: RETRY,
                priority_requests: false,
                priority_responses: false,
            },
        );
        links.state(&two);
        let _running = engine.start((links.clone(), Script(script)));
        let tell = |fate| heard.send(Heard::Fate(fate)).unwrap();

        resolver.fetch(Key(7));
        let asked = sent.recv().await.unwrap();
        assert_eq!(asked.peer, two, "a link that states goes first");
        tell(Fate::Queued {
            peer: two.clone(),
            token: asked.token.unwrap(),
            link: 5,
        });
        context.sleep(TIMEOUT * 10).await;
        assert!(sent.try_recv().is_err());

        links.end(&two);
        links.state(&one);
        let ended = context.current();
        tell(Fate::Ended {
            peer: two.clone(),
            link: 5,
        });
        let asked = sent.recv().await.unwrap();
        assert_eq!(asked.peer, one);
        assert!(context.current().duration_since(ended).unwrap() < RETRY);

        let refused = context.current();
        tell(Fate::Refused {
            peer: one.clone(),
            token: asked.token.unwrap(),
            why: Refusal::NoSubchannel,
        });
        let asked = sent.recv().await.unwrap();
        assert!(context.current().duration_since(refused).unwrap() >= RETRY);

        links.end(&one);
        let refused = context.current();
        tell(Fate::Refused {
            peer: one,
            token: asked.token.unwrap(),
            why: Refusal::NoLink,
        });
        let asked = sent.recv().await.unwrap();
        assert_eq!(
            asked.token, None,
            "no link states, so it is asked with a deadline"
        );
        assert!(context.current().duration_since(refused).unwrap() < RETRY);
        let timed = sent.recv().await.unwrap();
        assert_eq!(timed.token, None);
        assert!(context.current().duration_since(refused).unwrap() >= TIMEOUT);
    });
}
