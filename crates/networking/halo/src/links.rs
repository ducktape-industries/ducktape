//! The real medium: QUIC on UDP where a member's halo address, its own word or a coordinator says
//! it is reached, else QUIC in a WebSocket on its HTTPS address, which the chain or its own
//! introduction tells; a dial stays in flight to each kept key with no direct link, and again once
//! either end is elsewhere. A coordinator passes introductions on at the address it saw the asker at
//! and those it names of its own; one that finds networks also carries a link, as a WebSocket would,
//! to a computer that will not yet say where it is.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::task::{Context as TaskContext, Poll, ready};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_runtime::Metrics;
use commonware_runtime::telemetry::metrics::Registered;
use commonware_runtime::telemetry::metrics::raw::Counter;
use connections::{Connections, Held, Kept, Owner};
use finding::Answer;
use futures::future::{BoxFuture, Either, Shared, WeakShared};
use futures::stream::{self, FuturesUnordered};
use futures::{FutureExt as _, Stream, StreamExt as _};
use routes::public;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, ReadBuf};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::Instant;
use tracing::field::DisplayValue;

use crate::asking::{self, Asking, Unasked};
#[cfg(feature = "browsers")]
use crate::browsers::{self, Browser, Browsers, End, Front, Offering, Through};
use crate::control::{self, Place, Said};
use crate::door::Door;
use crate::members::{Addresses, Members};
use crate::quic::{self, Home, Quic, Udp, canonical, far, global};
use crate::reach::Reach;
use crate::relay::{self, Pipe, Session};
use crate::transport::{self, Ends, Error, Transport};
use crate::{Admission, Here, LaneId, UNNUMBERED, Verdict};

const REPLACED: &[u8] = b"direct";
const HALO_STOPPED: &[u8] = b"halo stopped";
const INBOUND: NonZeroUsize = NonZeroUsize::new(256).expect("nonzero");
const DATAGRAMS: NonZeroUsize = NonZeroUsize::new(1024).expect("nonzero");

#[derive(Debug, thiserror::Error)]
pub enum Unintroduced {
    #[error("unresolved")]
    Unresolved,
    #[error("undialed: {0}")]
    Undialed(#[from] quic::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Queues {
    pub inbound: NonZeroUsize,
    pub datagrams: NonZeroUsize,
}

impl Default for Queues {
    fn default() -> Queues {
        Queues {
            inbound: INBOUND,
            datagrams: DATAGRAMS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Path {
    Direct,
    Relayed,
    /// An introducer carries it, for a key the computer at one end does not know yet.
    Introduced,
}

impl Path {
    fn rank(self) -> u8 {
        match self {
            Path::Direct => 2,
            Path::Relayed => 1,
            Path::Introduced => 0,
        }
    }
}

/// A key this node holds an open link to: whether it is a seated member, the path its best link
/// takes, since when (unix ms) its oldest open link has been up, and how many links to it have ended,
/// each of which cut what it carried even where another link still stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Linked {
    pub key: PublicKey,
    pub member: bool,
    pub path: Path,
    pub since_ms: u64,
    pub ended: u64,
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

pub struct Carried {
    pub(crate) send: quinn::SendStream,
    pub(crate) recv: quinn::RecvStream,
    link: quinn::Connection,
    pub(crate) held: Held,
    _open: Option<Open>,
}

/// One stream a peer opened, counted among those its link holds until it is dropped.
struct Open {
    streams: Arc<AtomicU32>,
    _idle: Kept,
}

impl Open {
    fn counted(streams: &Arc<AtomicU32>, held: &Held) -> (Open, u32) {
        let open_now = streams.fetch_add(1, Ordering::AcqRel).saturating_add(1);
        let open = Open {
            streams: streams.clone(),
            _idle: held.opens(),
        };
        (open, open_now)
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.streams.fetch_sub(1, Ordering::AcqRel);
    }
}

fn widened(open_now: u32, allowed: u32) -> Option<u32> {
    let half_is_held = open_now.saturating_mul(2) >= allowed;
    half_is_held.then_some(allowed.saturating_mul(2))
}

impl AsyncRead for Carried {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let read = ready!(Pin::new(&mut this.recv).poll_read(cx, buf));
        this.held.moved();
        Poll::Ready(read)
    }
}

impl AsyncWrite for Carried {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let wrote = ready!(Pin::new(&mut this.send).poll_write(cx, buf));
        this.held.moved();
        Poll::Ready(wrote.map_err(io::Error::from))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().send).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().send).poll_shutdown(cx)
    }
}

impl Ends for Carried {
    fn ended(&self) -> impl Future<Output = ()> + Send + 'static {
        let stopped = self.send.stopped();
        let link = self.link.clone();
        async move {
            let far_end_let_go = async {
                if let Ok(None) = stopped.await {
                    std::future::pending::<()>().await;
                }
            };
            let link_lost = link.closed();
            futures::pin_mut!(far_end_let_go, link_lost);
            futures::future::select(far_end_let_go, link_lost).await;
        }
    }

    fn introduced(&self) -> bool {
        self.held.introduced()
    }

    fn held(&self) -> &Held {
        &self.held
    }

    fn reset(mut self) {
        let _ = self.send.reset(0u32.into());
    }
}

impl Carried {
    /// Ends the whole link it runs over, which the far end dials anew where it keeps one.
    pub(crate) fn hang_up(&self) {
        self.link.close(0u32.into(), b"gave way");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Dialed,
    Accepted,
}

fn preferred(me: &PublicKey, peer: &PublicKey, side: Side) -> bool {
    match side {
        Side::Dialed => me < peer,
        Side::Accepted => peer < me,
    }
}

/// The pipe one link is relayed over, with the endpoint of its own whose socket it is.
struct Piped {
    endpoint: quinn::Endpoint,
    session: Arc<Session>,
    path: Path,
    from: Option<IpAddr>,
}

impl Piped {
    async fn released_once_its_link_is_drained(self) {
        self.endpoint.wait_idle().await;
        self.session.release();
    }
}

/// What a link goes by: a socket of this node's, with the address this computer had as the link came
/// up, or the pipe that relays it.
enum Way {
    Main(Option<IpAddr>),
    Door(Option<IpAddr>),
    Piped(Piped),
}

type By = fn(Option<IpAddr>) -> Way;

/// The end a direct link went between from an address it is no longer at.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Left {
    /// It asked for this node from here instead, so the link carries on until it ends by itself.
    Far(Vec<SocketAddr>),
    /// This computer has it no more, so the link is over once another is up.
    Near,
    /// This computer still has it but sends from another, so the link carries on until it ends by itself.
    Beside,
}

struct Link {
    connection: quinn::Connection,
    preferred: bool,
    path: Path,
    since_ms: u64,
    relayed_from: Option<IpAddr>,
    by_door: bool,
    near: Option<IpAddr>,
    left: Option<Left>,
    silent: quic::Silence,
    answers: mpsc::Sender<Said>,
    /// The keys a coordinator at its far end said over it where they are, or that they are nowhere.
    told_of: HashSet<PublicKey>,
    held: Held,
}

impl Link {
    fn open(&self) -> bool {
        self.connection.close_reason().is_none()
    }

    fn silent(&self) -> bool {
        *self.silent.borrow()
    }

    /// Whether this node counts on it. One it does not carries on meanwhile, and another is dialed beside it.
    fn stands(&self) -> bool {
        self.left.is_none() && !self.silent()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Introduction {
    place: Place,
    reply: bool,
    proof: Option<Vec<u8>>,
}

/// An introduction an outbox holds, numbered as it was written: one written anew goes out on a link
/// that took out the one before it, though the two read the same.
struct Word {
    number: u64,
    introduction: Introduction,
}

/// What a peer is told of other keys. An ask or an answer made after an ask that is over goes out
/// behind the word that ended it: a carrier takes a word it heard last for the same one, said again.
#[derive(Default)]
struct Outbox {
    ending: HashMap<PublicKey, Word>,
    introduce: HashMap<PublicKey, Word>,
    introduced: HashMap<PublicKey, Word>,
    settled: HashSet<PublicKey>,
    words: u64,
}

impl Outbox {
    fn word(&mut self, introduction: Introduction) -> Word {
        self.words += 1;
        Word {
            number: self.words,
            introduction,
        }
    }

    /// Asks for `to`, unless the word held says as much. An answer does for a key that asks for this node
    /// itself, while one this node keeps may have let it go since, so it is asked for.
    fn ask(&mut self, to: &PublicKey, introduction: &Introduction, kept: bool) -> bool {
        let settled = self.settled.contains(to);
        let held = self.introduce.get(to).map(|word| &word.introduction);
        let moved = match held {
            Some(held) => {
                let only_answered = kept && introduction.reply && !held.reply;
                let same = held.place == introduction.place && held.proof == introduction.proof;
                settled || only_answered || !same
            }
            None => !introduction.place.is_empty(),
        };
        if moved {
            let word = self.word(introduction.clone());
            let last = self.introduce.insert(to.clone(), word);
            let ended = last.filter(|_| self.settled.remove(to));
            self.ending.extend(ended.map(|word| (to.clone(), word)));
        }
        moved
    }

    fn settle(&mut self, to: &PublicKey) -> bool {
        let Some(asked) = self.introduce.get_mut(to) else {
            return false;
        };
        self.settled.insert(to.clone());
        self.ending.remove(to);
        std::mem::replace(&mut asked.introduction.reply, false)
    }

    fn said(&self) -> Vec<(u64, Said)> {
        let introduce = self.ending.iter().chain(&self.introduce);
        let introduce = introduce.map(|(to, word)| {
            let asked = &word.introduction;
            let to = to.as_ref().to_vec();
            let (addrs, reply) = (asked.place.written(), asked.reply);
            let said = match asked.proof.clone() {
                None => Said::Introduce { to, addrs, reply },
                Some(proof) => Said::IntroduceProven {
                    to,
                    addrs,
                    reply,
                    proof,
                },
            };
            (word.number, said)
        });
        let introduced = self.introduced.iter().map(|(from, word)| {
            let passed = &word.introduction;
            let from = from.as_ref().to_vec();
            let (addrs, reply) = (passed.place.written(), passed.reply);
            let said = match passed.proof.clone() {
                None => Said::Introduced { from, addrs, reply },
                Some(proof) => Said::IntroducedProven {
                    from,
                    addrs,
                    reply,
                    proof,
                },
            };
            (word.number, said)
        });
        introduce.chain(introduced).collect()
    }

    fn answer(&mut self, to: PublicKey, mine: Place) {
        let held = self.introduce.remove(&to);
        let asked = held.as_ref().map(|word| &word.introduction);
        let asked = asked.filter(|asked| asked.reply);
        let answer = Introduction {
            place: mine,
            reply: asked.is_some(),
            proof: asked.and_then(|asked| asked.proof.clone()),
        };
        let ended = held.filter(|_| self.settled.remove(&to));
        self.ending.extend(ended.map(|word| (to.clone(), word)));
        let answer = self.word(answer);
        self.introduce.insert(to, answer);
    }

    fn pass(&mut self, from: &PublicKey, introduction: Introduction, anew: bool) {
        let last = self.introduced.get(from).filter(|_| !anew);
        if last.is_some_and(|last| last.introduction == introduction) {
            return;
        }
        let word = self.word(introduction);
        self.introduced.insert(from.clone(), word);
    }

    fn forget(&mut self, key: &PublicKey) -> bool {
        let introduce = self.introduce.remove(key).is_some();
        let introduced = self.introduced.remove(key).is_some();
        self.ending.remove(key);
        self.settled.remove(key);
        introduce || introduced
    }

    fn about(&self) -> HashSet<PublicKey> {
        self.introduce
            .keys()
            .chain(self.introduced.keys())
            .cloned()
            .collect()
    }
}

/// The words of an outbox a link has carried: each goes out once while the outbox holds it.
#[derive(Default)]
struct Spoken(HashSet<(u64, Said)>);

impl Spoken {
    fn fresh(&mut self, held: Vec<(u64, Said)>) -> Vec<Said> {
        let fresh = held.iter().filter(|word| !self.0.contains(*word));
        let mut fresh: Vec<(u64, Said)> = fresh.cloned().collect();
        fresh.sort_by_key(|(number, _)| *number);
        self.0 = held.into_iter().collect();
        fresh.into_iter().map(|(_, said)| said).collect()
    }
}

/// Where a peer asks from by each carrier's word, while that word is an ask.
type Asked = HashMap<PublicKey, Vec<SocketAddr>>;

/// What a key last said through a coordinator to another, and where it is answered on each link it
/// said so over. One said over a link for the first time is an ask of its own: what an earlier link
/// brought may be forgotten where it went.
struct Ask {
    introduction: Introduction,
    answers: HashMap<usize, mpsc::Sender<Said>>,
}

/// Who asked a coordinator for each key, by that key, and the keys each asked for. An ask stands as
/// long as a link it came over, whether the key it is for is linked or not.
#[derive(Default)]
struct Askers {
    of: HashMap<PublicKey, HashMap<PublicKey, Ask>>,
    asked: HashMap<PublicKey, HashSet<PublicKey>>,
}

impl Askers {
    fn first_heard_over(
        &mut self,
        link: usize,
        asker: &PublicKey,
        to: &PublicKey,
        introduction: Introduction,
        answers: mpsc::Sender<Said>,
    ) -> bool {
        let asked = self.asked.entry(asker.clone()).or_default();
        asked.insert(to.clone());
        let of = self.of.entry(to.clone()).or_default();
        let ask = of.entry(asker.clone()).or_insert_with(|| Ask {
            introduction: introduction.clone(),
            answers: HashMap::new(),
        });
        ask.introduction = introduction;
        ask.answers.insert(link, answers).is_none()
    }

    fn standing_asks(&self, to: &PublicKey) -> impl Iterator<Item = (&PublicKey, &Introduction)> {
        let of = self.of.get(to).into_iter().flatten();
        of.map(|(asker, ask)| (asker, &ask.introduction))
            .filter(|(_, introduction)| introduction.reply)
    }

    fn answer(&self, home: &Home, to: &PublicKey, said: &Said) {
        for asker in self.of.get(to).into_iter().flat_map(HashMap::keys) {
            self.answer_one(home, to, asker, said);
        }
    }

    fn answer_one(&self, home: &Home, to: &PublicKey, asker: &PublicKey, said: &Said) {
        let ask = self.of.get(to).and_then(|of| of.get(asker));
        for answers in ask.into_iter().flat_map(|ask| ask.answers.values()) {
            answer(home, answers.clone(), said.clone());
        }
    }

    fn end(&mut self, asker: &PublicKey, to: &PublicKey) {
        if let Some(of) = self.of.get_mut(to) {
            of.remove(asker);
            if of.is_empty() {
                self.of.remove(to);
            }
        }
        if let Some(asked) = self.asked.get_mut(asker) {
            asked.remove(to);
            if asked.is_empty() {
                self.asked.remove(asker);
            }
        }
    }

    fn end_over_link_or_every_link(&mut self, asker: &PublicKey, link: Option<usize>) {
        let asked = self.asked.get(asker).cloned();
        for to in asked.into_iter().flatten() {
            let of = self.of.get_mut(&to);
            let Some(ask) = of.and_then(|of| of.get_mut(asker)) else {
                continue;
            };
            ask.answers
                .retain(|over, _| link.is_some_and(|link| link != *over));
            if ask.answers.is_empty() {
                self.end(asker, &to);
            }
        }
    }

    fn end_all_but_asks(&mut self, to: &PublicKey) {
        let of = self.of.get(to).into_iter().flatten();
        let answered = of.filter(|(_, ask)| !ask.introduction.reply);
        let answered: Vec<PublicKey> = answered.map(|(asker, _)| asker.clone()).collect();
        for asker in answered {
            self.end(&asker, to);
        }
    }
}

/// The peers whose outbox holds a word about a key, by that key.
#[derive(Default)]
struct Carriers(HashMap<PublicKey, HashSet<PublicKey>>);

impl Carriers {
    fn hold(&mut self, about: &PublicKey, carrier: &PublicKey) {
        self.0
            .entry(about.clone())
            .or_default()
            .insert(carrier.clone());
    }

    fn drop_carrier(&mut self, carrier: &PublicKey, about: HashSet<PublicKey>) {
        for key in about {
            let Some(carriers) = self.0.get_mut(&key) else {
                continue;
            };
            carriers.remove(carrier);
            if carriers.is_empty() {
                self.0.remove(&key);
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Told {
    said: Vec<SocketAddr>,
    introduced: HashMap<PublicKey, Place>,
    introductions: u64,
    moves: u64,
    unmet: HashMap<PublicKey, Unmet>,
}

impl Told {
    fn asked_from(&self, asked: &[SocketAddr]) -> bool {
        self.introduced.values().any(|at| at.udp == asked)
    }
}

/// All that says where a key is, which a dial to it goes by: the addresses it is kept at, none where
/// this node does not keep it, and what was told of it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Whereabouts {
    kept_at: Option<Addresses>,
    told: Told,
}

impl Whereabouts {
    fn seated_at(&self) -> Option<&String> {
        self.kept_at.as_ref()?.halo.as_ref()
    }

    fn given(&self) -> &[String] {
        self.kept_at.as_ref().map_or(&[], |kept_at| &kept_at.given)
    }

    fn is_seated_somewhere(&self) -> bool {
        let at_the_web = self.kept_at.as_ref().is_some_and(|at| at.https.is_some());
        at_the_web || self.seated_at().is_some()
    }

    /// Whether whoever keeps the key says where it is, so that this node asks there itself.
    fn is_kept_somewhere(&self) -> bool {
        self.is_seated_somewhere() || !self.given().is_empty()
    }

    fn web_if_kept(&self) -> Option<&str> {
        let kept_at = self.kept_at.as_ref()?;
        let mut introduced = self.told.introduced.values();
        let told = || introduced.find_map(|at| at.web.as_deref());
        kept_at.https.as_deref().or_else(told)
    }
}

fn replaced(held: &mut Vec<SocketAddr>, addrs: Vec<SocketAddr>) -> bool {
    let fresh = *held != addrs;
    if fresh {
        *held = addrs;
    }
    fresh
}

/// As whom this node let in a key it keeps no link to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LetIn {
    /// A key the admission knows, dialed wherever it says it is.
    Known,
    /// A key nobody here knows, dialed only where a coordinator saw it.
    Stranger,
}

/// The addresses a key is dialed at: its seat's, those it was told to be at, and those it was given.
struct Targets {
    seated: Option<SocketAddr>,
    told: Vec<SocketAddr>,
    given: Vec<SocketAddr>,
}

impl Targets {
    fn is_empty(&self) -> bool {
        self.seated.is_none() && self.told.is_empty() && self.given.is_empty()
    }
}

/// Where one dial goes: to an address, or over the relay at a web address.
#[derive(Clone, Debug, PartialEq, Eq)]
enum At {
    Address(SocketAddr),
    Web(String),
}

/// One dial to a peer. All who want it wait on it together: any of them drives it, each hears whether it
/// linked, or else when it began, and it is let go with the last of them.
type Dial = BoxFuture<'static, Result<(), Instant>>;

/// A dial that began, and by what whereabouts.
struct Dialing {
    at: At,
    whereabouts: Whereabouts,
    dial: WeakShared<Dial>,
}

impl Dialing {
    fn under_way(&self) -> Option<Shared<Dial>> {
        self.dial.upgrade().filter(|dial| dial.peek().is_none())
    }
}

/// That a round of dials to a peer brought no direct link: by what whereabouts it went, and whether a link
/// stands beside it all the same. Such a round leaves the web address alone, so that link's end begins another.
/// It says so of the dials that are over already while others are `under_way`.
struct Ended {
    whereabouts: Whereabouts,
    beside_a_link: bool,
    under_way: UnderWay,
}

/// What a round of dials to a peer has left once the one to its seat is over, less in each than in the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum UnderWay {
    Nothing,
    /// Dials to addresses the peer was given.
    TheGiven,
    /// Dials to addresses it was told to be at, and maybe to given ones.
    TheTold,
}

/// What a peer is sought for: any link that stands, or one with nobody between the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seeking {
    AnyLink,
    ADirectOne,
}

impl Seeking {
    fn met(self, peer: &Peer) -> bool {
        match self {
            Seeking::AnyLink => peer.stands(),
            Seeking::ADirectOne => peer.direct(),
        }
    }
}

struct Peer {
    dialing: Mutex<Vec<Dialing>>,
    links: Mutex<Vec<Link>>,
    links_ended: AtomicU64,
    changed: watch::Sender<()>,
    kept: AtomicBool,
    /// Whether an introducer carried this node to it.
    carried_to: AtomicBool,
    let_in: Mutex<Option<LetIn>>,
    proven: watch::Sender<Option<Vec<u8>>>,
    told: watch::Sender<Told>,
    ended: watch::Sender<Option<Ended>>,
    outbox: Mutex<Outbox>,
    asks: Mutex<Asked>,
    posted: watch::Sender<()>,
    theirs: watch::Sender<Option<HashMap<String, LaneId>>>,
}

impl Default for Peer {
    fn default() -> Peer {
        Peer {
            dialing: Mutex::default(),
            links: Mutex::default(),
            links_ended: AtomicU64::new(0),
            changed: watch::channel(()).0,
            kept: AtomicBool::new(false),
            carried_to: AtomicBool::new(false),
            let_in: Mutex::default(),
            proven: watch::channel(None).0,
            told: watch::channel(Told::default()).0,
            ended: watch::channel(None).0,
            outbox: Mutex::default(),
            asks: Mutex::default(),
            posted: watch::channel(()).0,
            theirs: watch::channel(None).0,
        }
    }
}

impl Peer {
    fn held(&self) -> std::sync::MutexGuard<'_, Vec<Link>> {
        self.links.lock().expect("the links lock is never poisoned")
    }

    fn let_in(&self) -> Option<LetIn> {
        *self
            .let_in
            .lock()
            .expect("the let-in lock is never poisoned")
    }

    fn lets_in(&self, as_whom: LetIn) {
        let mut let_in = self
            .let_in
            .lock()
            .expect("the let-in lock is never poisoned");
        if *let_in != Some(LetIn::Known) {
            *let_in = Some(as_whom);
        }
    }

    fn best(held: &[Link]) -> Option<&Link> {
        held.iter().filter(|link| link.open()).max_by_key(|link| {
            let stands = link.stands();
            (stands, link.path.rank(), stands && link.preferred)
        })
    }

    fn stands(&self) -> bool {
        Peer::best(&self.held()).is_some_and(Link::stands)
    }

    fn left(&self, went: impl Fn(&Link) -> Option<Left>) -> Vec<quinn::Connection> {
        let mut left = Vec::new();
        for link in self.held().iter_mut() {
            let marks = link.path == Path::Direct && link.left != Some(Left::Near);
            let now = match marks {
                true => went(link),
                false => None,
            };
            let moved = now.is_some() && now != link.left;
            if moved {
                link.left = now;
                left.push(link.connection.clone());
            }
        }
        if !left.is_empty() {
            self.changed.send_replace(());
        }
        left
    }

    fn carries_on(&self, connection: &quinn::Connection, near: Option<IpAddr>) {
        for link in self.held().iter_mut() {
            if link.connection.stable_id() == connection.stable_id() {
                link.near = near;
                link.left.take_if(|left| !matches!(left, Left::Far(_)));
            }
        }
        self.changed.send_replace(());
    }

    fn comes_from(&self, addrs: &[SocketAddr]) -> bool {
        self.held().iter().any(|link| {
            let stands = link.open() && link.stands();
            let direct = stands && link.path == Path::Direct;
            direct && addrs.contains(&far(&link.connection))
        })
    }

    fn stays(&self, heard: &Told) {
        for link in self.held().iter_mut() {
            link.left.take_if(|left| match left {
                Left::Far(asked) => heard.asked_from(asked),
                Left::Near | Left::Beside => false,
            });
        }
    }

    fn unasked(&self, over: impl Fn(&[SocketAddr]) -> bool) {
        self.tell(|told| {
            let held = told.introduced.len();
            told.introduced.retain(|_, asked| !over(&asked.udp));
            told.introduced.len() < held
        });
    }

    fn stranded(&self) -> bool {
        self.live().is_none() && self.told.borrow().introduced.is_empty()
    }

    fn live(&self) -> Option<quinn::Connection> {
        Peer::best(&self.held()).map(|link| link.connection.clone())
    }

    /// Whether it has told over the link it goes by now where `key` is; none where it is not linked.
    fn has_told_of(&self, key: &PublicKey) -> Option<bool> {
        Peer::best(&self.held()).map(|link| link.told_of.contains(key))
    }

    fn tells_of(&self, link: usize, key: PublicKey) {
        let is_news = (self.held().iter_mut())
            .find(|held| held.connection.stable_id() == link)
            .is_some_and(|held| held.told_of.insert(key));
        if is_news {
            self.changed.send_replace(());
        }
    }

    fn over(&self, link: usize) -> Option<(quinn::Connection, Path, mpsc::Sender<Said>)> {
        self.held()
            .iter()
            .filter(|held| held.open())
            .find(|held| held.connection.stable_id() == link)
            .map(|held| (held.connection.clone(), held.path, held.answers.clone()))
    }

    fn counted(&self, link: &quinn::Connection) -> Option<Held> {
        self.held()
            .iter()
            .find(|held| held.connection.stable_id() == link.stable_id())
            .map(|held| held.held.clone())
    }

    fn path(&self) -> Option<Path> {
        Peer::best(&self.held()).map(|link| link.path)
    }

    fn paths(&self) -> Vec<Path> {
        self.held()
            .iter()
            .filter(|link| link.open())
            .map(|link| link.path)
            .collect()
    }

    fn arrived_from(&self) -> Option<IpAddr> {
        self.held()
            .iter()
            .filter(|link| link.open())
            .find_map(|link| link.relayed_from)
    }

    fn ask(&self, to: &PublicKey, introduction: &Introduction, kept: bool) {
        let mut outbox = self
            .outbox
            .lock()
            .expect("the outbox lock is never poisoned");
        let moved = outbox.ask(to, introduction, kept);
        drop(outbox);
        if moved {
            self.posted.send_replace(());
        }
    }

    fn settle(&self, to: &PublicKey) {
        let mut outbox = self
            .outbox
            .lock()
            .expect("the outbox lock is never poisoned");
        let asked = outbox.settle(to);
        drop(outbox);
        if asked {
            self.posted.send_replace(());
        }
    }

    fn unask(&self, asker: &PublicKey) {
        let held = self
            .outbox
            .lock()
            .expect("the outbox lock is never poisoned")
            .introduced
            .remove(asker);
        if held.is_some() {
            self.posted.send_replace(());
        }
    }

    fn direct(&self) -> bool {
        Peer::best(&self.held()).is_some_and(|link| link.path == Path::Direct && link.stands())
    }

    fn holds_a_direct_link_at_this_end(&self) -> bool {
        self.held().iter().any(|link| {
            let left_from_here = matches!(link.left, Some(Left::Near | Left::Beside));
            let direct = link.open() && link.path == Path::Direct;
            direct && !left_from_here && !link.silent()
        })
    }

    fn adopt(&self, link: Link) {
        let mut held = self.held();
        held.retain(Link::open);
        held.push(link);
        drop(held);
        self.changed.send_replace(());
    }

    fn held_there(&self, link: usize) {
        let held = self.held();
        let stands = |held: &Link| {
            let direct = held.path == Path::Direct && held.stands();
            direct && held.open() && held.connection.stable_id() == link
        };
        if !held.iter().any(stands) {
            return;
        }
        let over = |held: &&Link| held.path != Path::Direct || held.left == Some(Left::Near);
        for outdone in held.iter().filter(over) {
            outdone.connection.close(0u32.into(), REPLACED);
        }
    }

    fn silent_links(&self) -> Vec<quic::Wire> {
        self.held()
            .iter()
            .filter(|link| link.open() && link.silent())
            .map(|link| quic::Wire {
                connection: link.connection.clone(),
                silent: link.silent.clone(),
            })
            .collect()
    }

    /// The silent links that need no other by `path` beside them if they answer after all.
    fn enough_if_they_answer(&self, path: Path) -> Vec<quinn::Connection> {
        let enough = |link: &&Link| {
            let counts_again = link.open() && link.silent() && link.left.is_none();
            counts_again && link.path.rank() >= path.rank()
        };
        let held = self.held();
        let silent = held.iter().filter(enough);
        silent.map(|link| link.connection.clone()).collect()
    }

    /// Each link neither end is known to have left.
    fn unleft(&self) -> Vec<quinn::Connection> {
        self.held()
            .iter()
            .filter(|link| link.open() && link.left.is_none())
            .map(|link| link.connection.clone())
            .collect()
    }

    fn forget(&self, connection: &quinn::Connection) {
        let mut held = self.held();
        held.retain(|kept| kept.connection.stable_id() != connection.stable_id());
        self.links_ended.fetch_add(1, Ordering::AcqRel);
        drop(held);
        self.changed.send_replace(());
    }

    fn unseat(&self) {
        let gone = std::mem::take(&mut *self.held());
        for link in gone {
            link.connection.close(0u32.into(), b"unseated");
        }
        self.told.send_replace(Told::default());
        self.asks
            .lock()
            .expect("the asks lock is never poisoned")
            .clear();
        self.changed.send_replace(());
    }

    fn emptied(&self) -> HashSet<PublicKey> {
        let held = std::mem::take(
            &mut *self
                .outbox
                .lock()
                .expect("the outbox lock is never poisoned"),
        );
        self.posted.send_replace(());
        held.about()
    }

    fn forget_word(&self, key: &PublicKey) {
        let held = self
            .outbox
            .lock()
            .expect("the outbox lock is never poisoned")
            .forget(key);
        if held {
            self.posted.send_replace(());
        }
    }

    fn told(&self, addrs: Vec<SocketAddr>) -> bool {
        self.tell(|told| replaced(&mut told.said, addrs))
    }

    fn introduced(&self, by: &PublicKey, at: Place) -> bool {
        self.tell(|told| {
            if at.is_empty() {
                return told.introduced.remove(by).is_some();
            }
            told.unmet.remove(by);
            told.introduced.insert(by.clone(), at);
            told.introductions += 1;
            true
        })
    }

    /// A carrier says an ask it holds on every new link, and an older one holds it for good.
    fn asks_anew(&self, by: &PublicKey, asked: Option<Vec<SocketAddr>>) -> bool {
        let mut asks = self.asks.lock().expect("the asks lock is never poisoned");
        let Some(asked) = asked else {
            asks.remove(by);
            return false;
        };
        asks.insert(by.clone(), asked.clone()) != Some(asked)
    }

    /// Whether the dials by `whereabouts` are over, `but` for those, and left nothing that could still bring
    /// what is sought.
    fn undialed(&self, seeking: Seeking, but: UnderWay, whereabouts: &Whereabouts) -> bool {
        self.ended.borrow().as_ref().is_some_and(|ended| {
            let was_the_last = seeking == Seeking::ADirectOne || !ended.beside_a_link;
            was_the_last && ended.under_way <= but && ended.whereabouts == *whereabouts
        })
    }

    /// Of the dials by `whereabouts` only those are left that are `under_way`. An earlier round by the same
    /// whereabouts that came further said as much already, unless a link stood beside it that is gone.
    fn has_left(&self, under_way: UnderWay, whereabouts: &Whereabouts, web_left: bool) {
        if self.direct() {
            return;
        }
        let beside_a_link = web_left || self.stands();
        self.ended.send_if_modified(|ended| {
            let is_known = ended.as_ref().is_some_and(|ended| {
                let as_much = ended.under_way <= under_way;
                let is_the_last_too = beside_a_link || !ended.beside_a_link;
                as_much && is_the_last_too && ended.whereabouts == *whereabouts
            });
            if !is_known {
                *ended = Some(Ended {
                    whereabouts: whereabouts.clone(),
                    beside_a_link,
                    under_way,
                });
            }
            !is_known
        });
    }

    fn unmet(&self, by: &PublicKey, step: Unmet) -> bool {
        self.tell(|told| told.unmet.insert(by.clone(), step) != Some(step))
    }

    fn turned_down_through(&self) -> Vec<PublicKey> {
        let told = self.told.borrow();
        let declined = told
            .unmet
            .iter()
            .filter(|(_, step)| **step == Unmet::Declined);
        declined
            .map(|(coordinator, _)| coordinator.clone())
            .collect()
    }

    fn is_asked_anew(&self) {
        self.tell(|told| {
            let held = told.unmet.len();
            told.unmet.retain(|_, step| *step != Unmet::Declined);
            told.unmet.len() < held
        });
    }

    fn tell(&self, change: impl FnOnce(&mut Told) -> bool) -> bool {
        let fresh = self.told.send_if_modified(change);
        if fresh {
            self.changed.send_replace(());
        }
        fresh
    }

    fn post(&self, write: impl FnOnce(&mut Outbox)) {
        write(
            &mut self
                .outbox
                .lock()
                .expect("the outbox lock is never poisoned"),
        );
        self.posted.send_replace(());
    }

    fn said(&self) -> Vec<(u64, Said)> {
        self.outbox
            .lock()
            .expect("the outbox lock is never poisoned")
            .said()
    }

    async fn arrival(&self, changed: &mut watch::Receiver<()>) -> Option<quinn::Connection> {
        loop {
            changed.changed().await.ok()?;
            if let Some(connection) = self.live() {
                return Some(connection);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unmet {
    Unreached,
    Unlinked,
    Declined,
    Undialed { inside: bool },
}

fn answer(home: &Home, answers: mpsc::Sender<Said>, said: Said) {
    home.runs(async move {
        let _ = answers.send(said).await;
    });
}

fn changes<T: Send + Sync + 'static>(
    mut changed: watch::Receiver<T>,
) -> futures::future::BoxFuture<'static, ()> {
    async move {
        let _ = changed.changed().await;
    }
    .boxed()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attempt {
    Linked,
    Outdated,
    /// `web_left`: a link stood, so the web address was not dialed.
    Unlinked {
        began: Instant,
        web_left: bool,
    },
}

impl Attempt {
    fn next(self) -> Next {
        match self {
            Attempt::Linked => Next::Wait,
            Attempt::Outdated => Next::Again,
            Attempt::Unlinked { began, .. } => Next::Until(began + quic::IDLE),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Again,
    Until(Instant),
    Wait,
}

pub struct Links {
    me: PublicKey,
    members: Arc<Members>,
    quic: Quic,
    from: Mutex<[Option<IpAddr>; 2]>,
    reach: Arc<dyn Reach>,
    peers: Mutex<HashMap<PublicKey, Arc<Peer>>>,
    carriers: Mutex<Carriers>,
    askers: Mutex<Askers>,
    mine: watch::Sender<Vec<SocketAddr>>,
    outside: watch::Sender<Vec<IpAddr>>,
    /// Moves as a peer says where it sees this node, and as the network lists its coordinators anew.
    sighted: watch::Sender<()>,
    seen: Mutex<Seeing>,
    lanes: watch::Sender<Vec<(String, LaneId)>>,
    relearn: Arc<Notify>,
    inbound: mpsc::Sender<(PublicKey, Carried)>,
    accepted: tokio::sync::Mutex<mpsc::Receiver<(PublicKey, Carried)>>,
    received: mpsc::Sender<(PublicKey, Bytes)>,
    datagrams: tokio::sync::Mutex<mpsc::Receiver<(PublicKey, Bytes)>>,
    opened: Registered<Counter>,
    lost: watch::Sender<bool>,
    links_ended: AtomicU64,
    links_broken: AtomicU64,
    older: Option<Older>,
    admission: Option<Arc<dyn Admission>>,
    proofs: Mutex<HashMap<PublicKey, Vec<u8>>>,
    named: watch::Sender<u64>,
    forget: OnceLock<Forget>,
    connections: Arc<Connections>,
    #[cfg(feature = "browsers")]
    offers: Mutex<Option<mpsc::UnboundedSender<Offering>>>,
}

type Forget = Box<dyn Fn(&PublicKey) + Send + Sync>;

/// What a key does at a coordinator only by a build from before introducers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Old {
    /// It links offering the coordinator's protocol alone.
    Links,
    /// It asks to be introduced with a proof of who it is.
    Proves,
}

/// Hears of each and of no key, for whoever runs a coordinator to learn when neither is gone any more.
pub type Older = Box<dyn Fn(Old) + Send + Sync>;

/// The keys this node knows, held. A key is taken in under one hold and forgotten under one, with all
/// that is said of it, so one that asks while it is being forgotten is known anew and never by half.
type Peers<'a> = std::sync::MutexGuard<'a, HashMap<PublicKey, Arc<Peer>>>;

impl Links {
    #[allow(clippy::too_many_arguments)]
    pub fn start<E: Metrics>(
        context: &E,
        identity: PrivateKey,
        members: Arc<Members>,
        udp: Udp,
        door: Option<Door>,
        queues: Queues,
        reach: Arc<dyn Reach>,
        admission: Option<Arc<dyn Admission>>,
        connections: Arc<Connections>,
    ) -> Result<Arc<Links>, quic::Error> {
        let mut quic = Quic::bind(udp, &identity, members.clone())?;
        let mut opened = None;
        if let Some(door) = door {
            quic = quic.with_door(door.udp)?;
            opened = door.opened.map(|mut at| {
                at.mark_changed();
                at
            });
        }
        let stays = opened.is_some();
        let links = Links::over(
            context,
            identity,
            members,
            quic,
            queues,
            reach,
            None,
            admission,
            connections,
        );
        if stays {
            let door = links.quic.door().and_then(|door| door.local_addr().ok());
            links.publish(|seeing| seeing.door = door.map(|door| door.port()));
        }
        let moved = moved(links.quic.moves(), opened);
        let moving = moving(Arc::downgrade(&links), moved);
        links.quic.home().runs(moving);
        Ok(links)
    }

    pub fn coordinate<E: Metrics>(
        context: &E,
        identity: PrivateKey,
        udp: Udp,
        carries: usize,
        reach: Arc<dyn Reach>,
        older: Older,
    ) -> Result<Arc<Links>, quic::Error> {
        let members = Arc::new(Members::default());
        let quic = Quic::coordinating(udp, &identity, members.clone(), carries)?;
        let queues = Queues::default();
        let links = Links::over(
            context,
            identity,
            members,
            quic,
            queues,
            reach,
            Some(older),
            None,
            Arc::default(),
        );
        Ok(links)
    }

    #[allow(clippy::too_many_arguments)]
    fn over<E: Metrics>(
        context: &E,
        identity: PrivateKey,
        members: Arc<Members>,
        quic: Quic,
        queues: Queues,
        reach: Arc<dyn Reach>,
        older: Option<Older>,
        admission: Option<Arc<dyn Admission>>,
        connections: Arc<Connections>,
    ) -> Arc<Links> {
        let (inbound, accepted) = mpsc::channel(queues.inbound.get());
        let (received, datagrams) = mpsc::channel(queues.datagrams.get());
        let opened = context.register(
            "halo_streams_opened",
            "streams this node opened to a member over QUIC",
            Counter::default(),
        );
        let seeing = Seeing {
            own: quic.own().filter(|_| older.is_none()),
            ..Seeing::default()
        };
        let links = Arc::new(Links {
            me: identity.public_key(),
            members,
            from: Mutex::new(quic.from()),
            quic,
            reach,
            peers: Mutex::default(),
            carriers: Mutex::default(),
            askers: Mutex::default(),
            mine: watch::channel(seeing.mine()).0,
            outside: watch::channel(Vec::new()).0,
            sighted: watch::channel(()).0,
            seen: Mutex::new(seeing),
            lanes: watch::channel(Vec::new()).0,
            relearn: Arc::new(Notify::new()),
            inbound,
            accepted: tokio::sync::Mutex::new(accepted),
            received,
            datagrams: tokio::sync::Mutex::new(datagrams),
            opened,
            lost: watch::channel(false).0,
            links_ended: AtomicU64::new(0),
            links_broken: AtomicU64::new(0),
            older,
            admission,
            proofs: Mutex::default(),
            named: watch::channel(0).0,
            forget: OnceLock::new(),
            connections,
            #[cfg(feature = "browsers")]
            offers: Mutex::default(),
        });
        for (socket, way) in links.listening() {
            let accepting = accepting(Arc::downgrade(&links), socket, way);
            links.quic.home().runs(accepting);
        }
        links.quic.home().runs(learning(Arc::downgrade(&links)));
        links
    }

    fn coordinates(&self) -> bool {
        self.older.is_some()
    }

    /// `key` as a line of the log names it: not at all where strangers link, as at a coordinator.
    fn named<'a>(&self, key: &'a PublicKey) -> Option<DisplayValue<&'a PublicKey>> {
        (!self.coordinates()).then(|| tracing::field::display(key))
    }

    fn older(&self, old: Old) {
        if let Some(older) = &self.older {
            older(old);
        }
    }

    pub fn prove(&self, key: &PublicKey, proof: Option<Vec<u8>>) {
        let mut proofs = self
            .proofs
            .lock()
            .expect("the proofs lock is never poisoned");
        match proof {
            Some(proof) => proofs.insert(key.clone(), proof),
            None => proofs.remove(key),
        };
        drop(proofs);
        if let Some(peer) = self.known(key) {
            peer.changed.send_replace(());
            peer.posted.send_replace(());
        }
    }

    pub fn names_itself(&self) {
        self.named.send_modify(|times| *times += 1);
        for (key, peer) in self.all() {
            for coordinator in peer.turned_down_through() {
                if let Some(carrying) = self.known(&coordinator) {
                    carrying.settle(&key);
                }
            }
            peer.is_asked_anew();
        }
    }

    fn proof(&self, key: &PublicKey) -> Option<Vec<u8>> {
        let proofs = self
            .proofs
            .lock()
            .expect("the proofs lock is never poisoned");
        proofs.get(key).cloned()
    }

    fn unwelcome(&self, key: &PublicKey) -> Option<&'static [u8]> {
        if *key == self.me {
            return Some(b"reached itself");
        }
        if !self.welcomes(key) {
            return Some(b"unadmitted");
        }
        None
    }

    fn welcomes(&self, key: &PublicKey) -> bool {
        let open = self
            .admission
            .as_ref()
            .is_none_or(|admission| admission.strangers());
        open || self.members.dialable(key)
    }

    pub fn udp(&self) -> io::Result<SocketAddr> {
        self.quic.local()
    }

    pub fn endpoint_lost(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut lost = self.lost.subscribe();
        async move {
            let _ = lost.wait_for(|lost| *lost).await;
        }
    }

    pub fn unlink(&self, key: &PublicKey) {
        let Some(peer) = self.known(key) else {
            return;
        };
        for link in peer.held().iter() {
            link.connection.close(0u32.into(), b"let go");
        }
    }

    #[cfg(feature = "sim")]
    pub fn reached_at(&self) -> watch::Receiver<Vec<SocketAddr>> {
        self.mine.subscribe()
    }

    pub async fn dial_self(&self, halo: &str) -> Result<(), &'static str> {
        let Some(at) = resolved(&self.quic, halo).await else {
            return Err("unresolved");
        };
        let connection = self.quic.dial(&self.me, at).await;
        let connection = connection.map_err(|_| "undialed")?;
        connection.close(0u32.into(), b"reached itself");
        Ok(())
    }

    pub async fn key_at(&self, peer: &str) -> Result<PublicKey, Unintroduced> {
        let web = peer.starts_with("wss://") || peer.starts_with("ws://");
        if web {
            let pipe = self.reach.relay(peer).await.map_err(quic::Error::Io)?;
            let session = Session::over(pipe, self.quic.home());
            let quic = self.quic.beside(session.clone())?;
            let introduced = session.while_it_lasts(quic.introduce(relay::THERE));
            return Ok(introduced.await?);
        }
        let Some(at) = resolved(&self.quic, peer).await else {
            return Err(Unintroduced::Unresolved);
        };
        Ok(self.quic.introduce(at).await?)
    }

    pub fn seated(self: &Arc<Self>, changed: Vec<PublicKey>) {
        let moved = !changed.is_empty();
        self.keeps(changed);
        if moved {
            self.relearn.notify_one();
        }
    }

    pub fn coordinated(self: &Arc<Self>, changed: Vec<PublicKey>) {
        let moved = !changed.is_empty();
        self.seated(changed);
        if moved {
            self.sighted.send_replace(());
        }
    }

    pub fn peered(self: &Arc<Self>, changed: Vec<PublicKey>) {
        self.keeps(changed);
    }

    pub fn unpeered(&self, gone: Vec<PublicKey>) {
        for key in gone {
            if !self.members.kept(&key) {
                self.lets_go(self.peers(), &key);
                continue;
            }
            if let Some(peer) = self.known(&key) {
                peer.changed.send_replace(());
            }
        }
    }

    fn keeps(self: &Arc<Self>, changed: Vec<PublicKey>) {
        for key in changed {
            if key == self.me {
                continue;
            }
            if !self.members.kept(&key) {
                self.lets_go(self.peers(), &key);
                continue;
            }
            self.known_by(&key);
            self.tend(&key);
        }
    }

    /// Whoever this node keeps links to is known by its key alone.
    fn known_by(&self, key: &PublicKey) {
        let Some(peer) = self.known(key) else {
            return;
        };
        for link in peer.held().iter() {
            link.held.belongs(Owner::Node(key.as_ref().to_vec()));
        }
    }

    fn tend(self: &Arc<Self>, key: &PublicKey) {
        let peer = self.peer(key);
        let unkept = !peer.kept.swap(true, Ordering::AcqRel);
        if unkept {
            self.quic.home().runs(keeping(
                Arc::downgrade(self),
                key.clone(),
                peer.changed.subscribe(),
            ));
        }
        peer.changed.send_replace(());
        peer.posted.send_replace(());
    }

    pub async fn linked(&self, key: &PublicKey) {
        self.reached(key, |peer| peer.live().is_some()).await;
    }

    /// Every key but this node's own that it holds an open link to now, in key order.
    pub fn connected(&self) -> Vec<Linked> {
        let mut connected: Vec<Linked> = self
            .all()
            .into_iter()
            .filter(|(key, _)| *key != self.me)
            .filter_map(|(key, peer)| {
                let held = peer.held();
                let path = Peer::best(&held)?.path;
                let since_ms = held
                    .iter()
                    .filter(|link| link.open())
                    .map(|link| link.since_ms)
                    .min()?;
                let ended = peer.links_ended.load(Ordering::Acquire);
                drop(held);
                Some(Linked {
                    member: self.members.seated(&key),
                    path,
                    since_ms,
                    ended,
                    key,
                })
            })
            .collect();
        connected.sort_by(|a, b| a.key.as_ref().cmp(b.key.as_ref()));
        connected
    }

    pub fn links_ended(&self) -> u64 {
        self.links_ended.load(Ordering::Acquire)
    }

    /// Of the links that ended, those neither side let go: the other end was gone by then, or the relay
    /// between them broke off.
    pub fn links_broken(&self) -> u64 {
        self.links_broken.load(Ordering::Acquire)
    }

    pub async fn direct(&self, key: &PublicKey) {
        self.reached(key, Peer::direct).await;
    }

    /// Returns once `key` is linked, or once nothing is left to come of it: this node dials no such
    /// key, or its own dials to the addresses it keeps `key` at have ended, named here by `key` itself, and
    /// so has the step of each coordinator that could introduce it, named by its own. What a coordinator
    /// says of `key` last is its step: an address it introduced it at earlier is dialed still, but says
    /// nothing of where `key` is now. Nor does an address `key` was given beside its seat's
    /// ([`crate::Halo::peer_at`]) once a coordinator has told of it: until one has, the dial there is
    /// waited on as the one to its seat is. Nor does what a coordinator said over a link that is gone: it
    /// is asked again over the next. It names none once this node's own socket is gone, which is
    /// `endpoint_lost`'s to tell.
    pub async fn sought(self: &Arc<Self>, key: &PublicKey) -> Result<(), Vec<(PublicKey, Unmet)>> {
        self.sought_until(key, Seeking::AnyLink).await
    }

    /// As [`Links::sought`], once `key` is linked with nobody between the two.
    pub async fn sought_directly(
        self: &Arc<Self>,
        key: &PublicKey,
    ) -> Result<(), Vec<(PublicKey, Unmet)>> {
        self.sought_until(key, Seeking::ADirectOne).await
    }

    /// Whether `key` is away, as far as is known now: of the coordinators that told of it over the link
    /// this node holds to them, one said last that it holds no link to `key`, and none said another
    /// thing. One that told nothing counts for nothing, and where none told, `key` is not known to be away.
    pub fn away(&self, key: &PublicKey) -> bool {
        let Some(peer) = self.known(key).filter(|peer| !peer.stands()) else {
            return false;
        };
        let mut told_by = self.introducing(key);
        told_by.retain(|coordinator| {
            let carrier = self.known(coordinator);
            carrier.is_some_and(|carrier| carrier.has_told_of(key) == Some(true))
        });
        // Read after `has_told_of`, as in `sought_until`.
        let told = peer.told.borrow();
        let holds_none = |by: &PublicKey| told.unmet.get(by) == Some(&Unmet::Unlinked);
        !told_by.is_empty() && told_by.iter().all(holds_none)
    }

    async fn sought_until(
        self: &Arc<Self>,
        key: &PublicKey,
        seeking: Seeking,
    ) -> Result<(), Vec<(PublicKey, Unmet)>> {
        loop {
            let Some(peer) = self.known(key) else {
                return Err(Vec::new());
            };
            let mut woken = vec![
                changes(peer.changed.subscribe()),
                changes(peer.ended.subscribe()),
            ];
            if seeking.met(&peer) {
                return Ok(());
            }
            if !self.members.dialable(key) {
                return Err(Vec::new());
            }
            let mut coordinators = Vec::new();
            for coordinator in self.introducing(key) {
                let carrier = self.peer(&coordinator);
                woken.push(changes(carrier.changed.subscribe()));
                woken.push(changes(carrier.ended.subscribe()));
                let has_told = carrier.has_told_of(key);
                coordinators.push((coordinator, carrier, has_told));
            }
            // Read after `has_told`, which is set once the word is kept: the word it speaks of is in it.
            let whereabouts = self.whereabouts(key, &peer);
            let told = &whereabouts.told;
            let mut unmet = Vec::new();
            let mut asking = false;
            let one_has_told =
                (coordinators.iter()).any(|(_, _, has_told)| *has_told == Some(true));
            let (dials_there, but) = match one_has_told {
                true => (whereabouts.is_seated_somewhere(), UnderWay::TheTold),
                false => (whereabouts.is_kept_somewhere(), UnderWay::Nothing),
            };
            if dials_there {
                match peer.undialed(seeking, but, &whereabouts) {
                    true => unmet.push((key.clone(), Unmet::Unreached)),
                    false => asking = true,
                }
            }
            for (coordinator, carrier, has_told) in coordinators {
                let said_since = told.unmet.get(&coordinator).copied();
                let step = match (has_told, told.introduced.get(&coordinator)) {
                    (None, _) => {
                        let by = self.whereabouts(&coordinator, &carrier);
                        let undialed = carrier.undialed(Seeking::AnyLink, UnderWay::Nothing, &by);
                        undialed.then_some(Unmet::Unreached)
                    }
                    (Some(false), _) => None,
                    (Some(true), Some(at)) if said_since.is_none() => peer
                        .undialed(seeking, UnderWay::TheGiven, &whereabouts)
                        .then(|| Unmet::Undialed {
                            inside: self.dials_inside(&at.udp),
                        }),
                    (Some(true), _) => said_since,
                };
                match step {
                    Some(step) => unmet.push((coordinator, step)),
                    None => asking = true,
                }
            }
            if !asking && !self.stopped() {
                return Err(unmet);
            }
            futures::future::select_all(woken).await;
        }
    }

    /// Asked of the endpoints themselves: a dial one ended as it stopped may be heard of before
    /// `accepting` is told.
    fn stopped(self: &Arc<Self>) -> bool {
        let mut listening = self.listening().into_iter();
        listening.any(|(socket, way)| match socket.accept().now_or_never() {
            Some(Some(incoming)) => {
                self.arrives(incoming, way);
                false
            }
            Some(None) => true,
            None => false,
        })
    }

    fn arrives(self: &Arc<Self>, incoming: quic::Coming, way: By) {
        let arriving = arriving(Arc::downgrade(self), incoming, way);
        self.quic.home().runs(arriving);
    }

    fn listening(&self) -> Vec<(quic::Socket, By)> {
        let door = self.quic.doors_socket();
        let other = door.map(|socket| (socket, Way::Door as By));
        let both = std::iter::once((self.quic.main_socket(), Way::Main as By)).chain(other);
        both.map(|(socket, way)| (socket.clone(), way)).collect()
    }

    fn introducing(&self, key: &PublicKey) -> Vec<PublicKey> {
        if self.members.coordinating(key) {
            return vec![key.clone()];
        }
        let mut coordinators = self.members.coordinator_keys();
        coordinators.retain(|coordinator| *coordinator != self.me);
        coordinators
    }

    fn dials_inside(&self, introduced: &[SocketAddr]) -> bool {
        beside(&self.outside(), introduced.to_vec())
            .iter()
            .any(|at| !public(at.ip()) && self.quic.reaches(at))
    }

    async fn reached(&self, key: &PublicKey, done: impl Fn(&Peer) -> bool) {
        loop {
            let peer = self.peer(key);
            let mut changed = peer.changed.subscribe();
            let held = self
                .known(key)
                .is_some_and(|held| Arc::ptr_eq(&held, &peer));
            if !held {
                continue;
            }
            if done(&peer) {
                return;
            }
            if changed.changed().await.is_err() {
                return;
            }
        }
    }

    pub async fn unlinked(&self, key: &PublicKey) {
        let Some(peer) = self.known(key) else {
            return;
        };
        let mut changed = peer.changed.subscribe();
        while peer.live().is_some() {
            if changed.changed().await.is_err() {
                return;
            }
        }
    }

    pub async fn strayed(&self, key: &PublicKey) {
        let Some(peer) = self.known(key) else {
            return;
        };
        let mut changed = peer.changed.subscribe();
        while peer.stands() {
            if changed.changed().await.is_err() {
                return;
            }
        }
    }

    pub fn path(&self, key: &PublicKey) -> Option<Path> {
        self.known(key)?.path()
    }

    /// How long a word to it and back takes, on the link `path` tells of.
    pub fn round_trip(&self, key: &PublicKey) -> Option<Duration> {
        let peer = self.known(key)?;
        let held = peer.held();
        Peer::best(&held).map(|link| link.connection.rtt())
    }

    pub fn paths(&self, key: &PublicKey) -> Vec<Path> {
        self.known(key).map(|peer| peer.paths()).unwrap_or_default()
    }

    #[cfg(feature = "sim")]
    pub(crate) fn standing(&self, key: &PublicKey) -> Option<SocketAddr> {
        let peer = self.known(key)?;
        let held = peer.held();
        let stands = |link: &&Link| link.stands() && link.path == Path::Direct;
        Peer::best(&held)
            .filter(stands)
            .map(|link| far(&link.connection))
    }

    pub(crate) fn connections(&self) -> &Arc<Connections> {
        &self.connections
    }

    /// Closes every link of this node's own sockets and ends once each close is sent. It waits for no
    /// peer: a link quinn still drains is quinn's, and one over a pipe ends with its pipe.
    pub(crate) async fn hang_up(&self) {
        self.quic.close(HALO_STOPPED);
        let sent = self.own_connections().into_iter().map(|link| async move {
            link.closed().await;
        });
        futures::future::join_all(sent).await;
    }

    fn own_connections(&self) -> Vec<quinn::Connection> {
        let mut own = Vec::new();
        for (_, peer) in self.all() {
            let held = peer.held();
            let unrelayed = held.iter().filter(|link| link.path == Path::Direct);
            own.extend(unrelayed.map(|link| link.connection.clone()));
        }
        own
    }

    pub fn link_changes(&self, key: &PublicKey) -> watch::Receiver<()> {
        self.peer(key).changed.subscribe()
    }

    pub fn told_lanes(&self, key: &PublicKey) -> watch::Receiver<Option<HashMap<String, LaneId>>> {
        self.peer(key).theirs.subscribe()
    }

    pub async fn relayed(
        self: &Arc<Self>,
        pipe: Pipe,
        held: Held,
        from: Option<IpAddr>,
    ) -> Result<PublicKey, quic::Error> {
        self.arrived_over(pipe, held, Path::Relayed, from).await
    }

    async fn arrived_over(
        self: &Arc<Self>,
        pipe: Pipe,
        held: Held,
        path: Path,
        from: Option<IpAddr>,
    ) -> Result<PublicKey, quic::Error> {
        let session = Session::over(pipe, self.quic.home());
        let quic = self.quic.beside(session.clone())?;
        let piped = Piped {
            endpoint: quic.endpoint().clone(),
            session: session.clone(),
            path,
            from,
        };
        let coming = async {
            let accepted = quic.main_socket().accept().await;
            let incoming = accepted.ok_or(quinn::ConnectionError::LocallyClosed)?;
            let connection = quic::coming_up(&held, incoming.taken()).await?;
            let Some(peer) = quic::peer_of(&connection) else {
                connection.close(0u32.into(), b"no node key");
                return Err(quic::Error::Io(io::ErrorKind::InvalidData.into()));
            };
            let unwelcome = self.unwelcome(&peer).filter(|_| path == Path::Introduced);
            if let Some(why) = unwelcome {
                connection.close(0u32.into(), why);
                return Err(quic::Error::Io(io::ErrorKind::PermissionDenied.into()));
            }
            let words = exchanged(&held, &connection).await?;
            Ok((peer, connection, words))
        };
        let (peer, connection, words) = session.while_it_lasts(coming).await?;
        self.carry_accepted(&peer, connection, words, Way::Piped(piped), held);
        Ok(peer)
    }

    fn peers(&self) -> Peers<'_> {
        self.peers.lock().expect("the peers lock is never poisoned")
    }

    fn peer(&self, key: &PublicKey) -> Arc<Peer> {
        self.peers().entry(key.clone()).or_default().clone()
    }

    fn known(&self, key: &PublicKey) -> Option<Arc<Peer>> {
        self.peers().get(key).cloned()
    }

    fn all(&self) -> Vec<(PublicKey, Arc<Peer>)> {
        self.peers()
            .iter()
            .map(|(key, peer)| (key.clone(), peer.clone()))
            .collect()
    }

    fn carriers(&self) -> std::sync::MutexGuard<'_, Carriers> {
        self.carriers
            .lock()
            .expect("the carriers lock is never poisoned")
    }

    fn askers(&self) -> std::sync::MutexGuard<'_, Askers> {
        self.askers
            .lock()
            .expect("the askers lock is never poisoned")
    }

    fn stir(&self) {
        for (key, peer) in self.all() {
            if peer.direct() {
                continue;
            }
            if key != self.me {
                self.introduce(&key, &peer);
            }
            peer.changed.send_replace(());
        }
    }

    fn went(&self, link: &Link) -> Option<Left> {
        let now = self.quic.leaves(far(&link.connection))?;
        let near = link.near.filter(|near| *near != now)?;
        if !self.quic.holds(near) {
            return Some(Left::Near);
        }
        let dialed_here = link.connection.local_ip().is_none();
        dialed_here.then_some(Left::Beside)
    }

    fn leaves_behind(self: &Arc<Self>, key: &PublicKey, peer: &Peer) {
        for link in peer.left(|link| self.went(link)) {
            let followed = followed(Arc::downgrade(self), key.clone(), link);
            self.quic.home().runs(followed);
        }
    }

    /// The routes changed. A way that was gone and is back the same leaves no trace in what they say now, as
    /// after a computer slept, so each link this left is asked: one that goes nowhere falls silent at once.
    fn rerouted(self: &Arc<Self>) {
        for (key, peer) in self.all() {
            self.leaves_behind(&key, &peer);
            for link in peer.unleft() {
                self.asks_after(link);
            }
        }
        let from = self.quic.from();
        let was = std::mem::replace(
            &mut *self.from.lock().expect("the from lock is never poisoned"),
            from,
        );
        if from == was {
            return;
        }
        let own = self.quic.own();
        self.reckon(|seeing| seeing.own = own);
        self.relearn.notify_one();
        for (_, peer) in self.all() {
            peer.tell(|told| {
                told.moves += 1;
                true
            });
        }
        self.stir();
    }

    /// The far end of a link to `key` fell silent, so another is looked for beside it. Where the router here is
    /// what changed, the links to the coordinators are as dead, and only over a new one can this be introduced.
    fn silenced(&self, key: &PublicKey) {
        let coordinators = self.members.coordinator_keys().into_iter();
        for coordinator in coordinators.filter(|coordinator| coordinator != key) {
            if let Some(link) = self.known(&coordinator).and_then(|peer| peer.live()) {
                self.asks_after(link);
            }
        }
        if let Some(peer) = self.known(key) {
            peer.changed.send_replace(());
            self.outlast(&peer);
        }
    }

    fn answers_again(&self, key: &PublicKey) {
        let Some(peer) = self.known(key) else {
            return;
        };
        peer.changed.send_replace(());
        if peer.direct() {
            self.settled(key);
        }
        self.outlast(&peer);
    }

    fn asks_after(&self, link: quinn::Connection) {
        self.quic.home().runs(async move {
            answers(&link).await;
        });
    }

    fn outlast(&self, peer: &Peer) {
        let Some(standing) = peer.live().filter(|_| peer.stands()) else {
            return;
        };
        for silent in peer.silent_links() {
            self.quic.home().runs(outlasted(silent, standing.clone()));
        }
    }

    fn unsay(&self, peers: &Peers<'_>, key: &PublicKey, forgotten: &Peer) {
        let mut carriers = self.carriers();
        carriers.drop_carrier(key, forgotten.emptied());
        for carrier in carriers.0.remove(key).into_iter().flatten() {
            if let Some(carrying) = peers.get(&carrier) {
                carrying.forget_word(key);
            }
        }
    }

    async fn connection(self: &Arc<Self>, to: &PublicKey) -> Result<quinn::Connection, Error> {
        let peer = self.peer(to);
        let mut changed = peer.changed.subscribe();
        if let Some(connection) = peer.live() {
            return Ok(connection);
        }
        let dialed = async {
            loop {
                let whereabouts = self.whereabouts(to, &peer);
                let targets = self.targets(&peer, &whereabouts).await;
                let attempt = self.dial(to, &peer, targets, &whereabouts).await;
                if attempt != Attempt::Outdated {
                    return peer.live().ok_or_else(|| Error::Unreachable(to.clone()));
                }
            }
        };
        let arrived = peer.arrival(&mut changed);
        futures::pin_mut!(dialed, arrived);
        match futures::future::select(dialed, arrived).await {
            Either::Left((dialed, _)) => dialed,
            Either::Right((Some(connection), _)) => Ok(connection),
            Either::Right((None, dialed)) => dialed.await,
        }
    }

    async fn instead(
        self: &Arc<Self>,
        to: &PublicKey,
        ended: &quinn::Connection,
    ) -> Result<quinn::Connection, Error> {
        if let Some(standing) = self.known(to).and_then(|peer| peer.live()) {
            return Ok(standing);
        }
        if !let_go(ended) {
            return Err(Error::Unreachable(to.clone()));
        }
        self.connection(to).await
    }

    fn whereabouts(&self, key: &PublicKey, peer: &Peer) -> Whereabouts {
        Whereabouts {
            kept_at: self.members.addresses_if_kept(key),
            told: peer.told.borrow().clone(),
        }
    }

    async fn targets(&self, peer: &Peer, whereabouts: &Whereabouts) -> Targets {
        let seated = match whereabouts.seated_at() {
            Some(halo) => resolved(&self.quic, halo).await,
            None => None,
        };
        let mut given = Vec::new();
        for at in whereabouts.given() {
            given.extend(resolved(&self.quic, at).await);
        }
        let told = self.told_to_be_at(peer, whereabouts);
        Targets {
            seated,
            told,
            given,
        }
    }

    fn told_to_be_at(&self, peer: &Peer, whereabouts: &Whereabouts) -> Vec<SocketAddr> {
        let mut targets = Vec::new();
        let told = whereabouts.told.clone();
        let kept = whereabouts.kept_at.is_some();
        if !self.shows_itself(kept, peer) {
            return targets;
        }
        let known = kept || peer.let_in() == Some(LetIn::Known);
        let anchor = peer.arrived_from();
        let outside = self.outside();
        let said = told.said.into_iter().filter(|at| vouched(kept, anchor, at));
        let introduced = told.introduced.into_values().flat_map(|at| {
            let addrs = match known {
                true => at.udp,
                false => where_seen(at.udp),
            };
            beside(&outside, addrs)
        });
        for at in said.chain(introduced) {
            let fresh = !targets.contains(&at);
            if fresh && self.quic.reaches(&at) {
                targets.push(at);
            }
        }
        targets
    }

    /// This node's own dial to a halo it keeps a link to is that halo's from the start, never a stranger's.
    fn dialing(&self, to: &PublicKey, files: u64) -> Held {
        let held = self.connections.open(files);
        if self.members.kept(to) {
            held.belongs(Owner::Node(to.as_ref().to_vec()));
        }
        held
    }

    /// Dials `to` wherever `targets` and `whereabouts` say it is, all at once.
    async fn dial(
        self: &Arc<Self>,
        to: &PublicKey,
        peer: &Peer,
        targets: Targets,
        whereabouts: &Whereabouts,
    ) -> Attempt {
        if peer.direct() {
            return Attempt::Linked;
        }
        let mut began = Instant::now();
        let dial_at = |at| self.dial_at(to, peer, At::Address(at), whereabouts);
        let mut seated: FuturesUnordered<_> = targets.seated.into_iter().map(dial_at).collect();
        let mut told: FuturesUnordered<_> = targets.told.into_iter().map(dial_at).collect();
        let mut given: FuturesUnordered<_> = targets.given.into_iter().map(dial_at).collect();
        let mut https = whereabouts.web_if_kept();
        let mut changed = peer.changed.subscribe();
        loop {
            if self.whereabouts(to, peer) != *whereabouts {
                return Attempt::Outdated;
            }
            if let Some(https) = https.take_if(|_| !peer.stands()) {
                seated.push(self.dial_at(to, peer, At::Web(https.to_owned()), whereabouts));
            }
            let left = match (seated.is_empty(), told.is_empty(), given.is_empty()) {
                (true, false, _) => Some(UnderWay::TheTold),
                (true, true, false) => Some(UnderWay::TheGiven),
                (false, _, _) | (true, true, true) => None,
            };
            if let Some(left) = left {
                peer.has_left(left, whereabouts, https.is_some());
            }
            let others = stream::select(&mut told, &mut given);
            let mut dials = stream::select(&mut seated, others);
            let moved = changed.changed();
            futures::pin_mut!(moved);
            match futures::future::select(dials.next(), moved).await {
                Either::Left((None, _)) => {
                    let web_left = https.is_some();
                    return Attempt::Unlinked { began, web_left };
                }
                Either::Left((Some(Ok(())), _)) => return Attempt::Linked,
                Either::Left((Some(Err(this_began)), _)) => began = began.min(this_began),
                Either::Right(_) => {}
            }
        }
    }

    /// The dial there that is under way by the same whereabouts, since a second one would only wait out the
    /// same silence, else one that begins as it is waited on.
    fn dial_at(
        self: &Arc<Self>,
        to: &PublicKey,
        peer: &Peer,
        at: At,
        whereabouts: &Whereabouts,
    ) -> Shared<Dial> {
        let mut dialing = peer
            .dialing
            .lock()
            .expect("the dialing lock is never poisoned");
        dialing.retain(|dialing| dialing.under_way().is_some());
        let mut same = dialing
            .iter()
            .filter(|dialing| dialing.at == at && dialing.whereabouts == *whereabouts);
        if let Some(dial) = same.find_map(Dialing::under_way) {
            return dial;
        }
        let (links, to, there) = (self.clone(), to.clone(), at.clone());
        let dial = async move {
            let began = Instant::now();
            let dialed = match &there {
                At::Address(at) => links.dial_directly(&to, *at).await,
                At::Web(https) => links.dial_at_web(&to, https).await,
            };
            dialed.map_err(|_| began)
        };
        let dial = self.quic.home().holds(dial).boxed().shared();
        dialing.extend(dial.downgrade().map(|dial| Dialing {
            at,
            whereabouts: whereabouts.clone(),
            dial,
        }));
        dial
    }

    async fn dial_directly(
        self: &Arc<Self>,
        to: &PublicKey,
        at: SocketAddr,
    ) -> Result<(), quic::Error> {
        let held = self.dialing(to, 0);
        let near = self.quic.leaves(at);
        let spoken_to = self.spoken_to(&self.quic, to, at, Path::Direct);
        let dialed = quic::coming_up(&held, spoken_to).await;
        let spoken_to = dialed.inspect_err(|error| {
            tracing::debug!(target: "ducktape::halo", peer = %to, %at, %error, reason = "undialed", "halo's dial to one of a member's addresses failed");
        })?;
        let Some((connection, word)) = spoken_to else {
            return Ok(());
        };
        tracing::debug!(target: "ducktape::halo", peer = %to, %at, "halo dialed a member directly");
        let way = match self.quic.by_door(&at) {
            true => Way::Door(near),
            false => Way::Main(near),
        };
        self.carry_dialed(to, connection, word, way, held);
        Ok(())
    }

    async fn dial_at_web(self: &Arc<Self>, to: &PublicKey, https: &str) -> Result<(), quic::Error> {
        tracing::debug!(target: "ducktape::halo", peer = %to, %https, "halo dials a member at its web address");
        let dialed = self.relay(to, https).await;
        dialed.inspect_err(|error| {
            tracing::debug!(target: "ducktape::halo", peer = %to, %https, %error, reason = "undialed", "halo's dial to a member's web address failed");
        })?;
        tracing::debug!(target: "ducktape::halo", peer = %to, %https, "halo dialed a member at its web address");
        Ok(())
    }

    async fn relay(self: &Arc<Self>, key: &PublicKey, https: &str) -> Result<(), quic::Error> {
        let held = self.dialing(key, 1);
        let pipe = quic::coming_up(&held, self.reach.relay(https)).await?;
        self.dial_over(key, pipe, held, Path::Relayed).await
    }

    async fn dial_over(
        self: &Arc<Self>,
        key: &PublicKey,
        pipe: Pipe,
        held: Held,
        path: Path,
    ) -> Result<(), quic::Error> {
        let session = Session::over(pipe, self.quic.home());
        let quic = self.quic.beside(session.clone())?;
        let spoken_to = self.spoken_to(&quic, key, relay::THERE, path);
        let dialed = quic::coming_up(&held, spoken_to);
        let Some((connection, word)) = session.while_it_lasts(dialed).await? else {
            return Ok(());
        };
        let piped = Piped {
            endpoint: quic.endpoint().clone(),
            session,
            path,
            from: None,
        };
        self.carry_dialed(key, connection, word, Way::Piped(piped), held);
        Ok(())
    }

    /// A stream to an introducer this node links to, to ask it things over.
    pub async fn asking(self: &Arc<Self>, introducer: &PublicKey) -> Result<Asking, Unasked> {
        let stream = self.connect(introducer).await?;
        match quic::introduces(&stream.link) {
            true => Ok(Asking::over(stream)),
            false => Err(Unasked::Older),
        }
    }

    /// Links to a computer of `network` over the introducer it handed its card to. The computer
    /// answers over it as it answers whoever has the network's link alone, and once it lets this key
    /// in it says where it is, so the link gives way to a direct one.
    pub async fn introduced_by(
        self: &Arc<Self>,
        introducer: &PublicKey,
        network: [u8; 32],
        computer: &PublicKey,
    ) -> Result<(), Unasked> {
        let mut asking = self.asking(introducer).await?;
        let carry = finding::Ask::Carry {
            network,
            computer: computer.as_ref().to_vec(),
        };
        match asking.ask(&carry).await? {
            Answer::Carrying => {}
            Answer::Not(turned) => return Err(turned.into()),
            _ => return Err(Unasked::Older),
        }
        let held = self.connections.open_introduced();
        let pipe = asking.into_pipe();
        self.dial_over(computer, pipe, held, Path::Introduced)
            .await?;
        Ok(())
    }

    /// A stream to a key over the link it holds here, which is dialed for nobody.
    pub(crate) async fn open_if_linked(&self, to: &PublicKey) -> Option<Carried> {
        let peer = self.known(to)?;
        let connection = peer.live()?;
        self.open_on(&peer, connection).await
    }

    async fn open_on(&self, peer: &Peer, connection: quinn::Connection) -> Option<Carried> {
        let held = peer.counted(&connection)?;
        let (send, recv) = connection.open_bi().await.ok()?;
        self.opened.inc();
        Some(Carried {
            send,
            recv,
            link: connection,
            held,
            _open: None,
        })
    }

    pub(crate) fn runs(&self, work: impl Future<Output = ()> + Send + 'static) {
        self.quic.home().runs(work);
    }

    /// Dials a halo and hears its first word, unless a silent link to it answers before that and is enough.
    /// Neither end has opened anything over the new one by then, since the far end counts it only once this one
    /// speaks, so it is let go at no loss.
    async fn spoken_to(
        &self,
        quic: &Quic,
        to: &PublicKey,
        at: SocketAddr,
        path: Path,
    ) -> Result<Option<(quic::Wire, quinn::RecvStream)>, quic::Error> {
        let connection = quic.dial(to, at).await?;
        let silent = self
            .known(to)
            .map(|peer| peer.enough_if_they_answer(path))
            .unwrap_or_default();
        let asks = silent
            .into_iter()
            .map(|link| async move { answers(&link).await });
        let mut asks: FuturesUnordered<_> = asks.collect();
        let word = {
            let answered = async {
                while let Some(answered) = asks.next().await {
                    if answered.is_some() {
                        return;
                    }
                }
                std::future::pending().await
            };
            let word = connection.accept_uni();
            futures::pin_mut!(answered, word);
            match futures::future::select(answered, word).await {
                Either::Left(_) => None,
                Either::Right((word, _)) => Some(word?),
            }
        };
        if word.is_none() {
            tracing::debug!(target: "ducktape::halo", peer = %to, %at, "halo lets a dial go, since a link that was silent answers");
            connection.close(0u32.into(), REPLACED);
        }
        Ok(word.map(|word| (connection, word)))
    }

    fn carry_dialed(
        self: &Arc<Self>,
        key: &PublicKey,
        connection: quic::Wire,
        word: quinn::RecvStream,
        way: Way,
        held: Held,
    ) {
        let link = connection.stable_id();
        self.carry(key, connection, Side::Dialed, way, held.clone(), None);
        self.hears_on(key, link, word, held);
    }

    fn carry_accepted(
        self: &Arc<Self>,
        key: &PublicKey,
        connection: quic::Wire,
        words: Words,
        way: Way,
        held: Held,
    ) {
        let link = connection.stable_id();
        let ours = Some(words.ours);
        self.carry(key, connection, Side::Accepted, way, held.clone(), ours);
        self.hears_on(key, link, words.theirs, held);
    }

    fn hears_on(
        self: &Arc<Self>,
        key: &PublicKey,
        link: usize,
        word: quinn::RecvStream,
        held: Held,
    ) {
        let carried = self.known(key).and_then(|peer| peer.over(link));
        if let Some((_, _, answers)) = carried {
            self.hears_words(key, link, word, answers, held);
        }
    }

    fn hears_words(
        self: &Arc<Self>,
        key: &PublicKey,
        link: usize,
        word: quinn::RecvStream,
        answers: mpsc::Sender<Said>,
        held: Held,
    ) {
        let links = Arc::downgrade(self);
        let hearing = hearing(links, key.clone(), link, word, answers, held);
        self.quic.home().runs(hearing);
    }

    fn introduce(&self, key: &PublicKey, peer: &Peer) {
        let peers = self.peers();
        let kept = self.members.kept(key);
        let unfit = !self.members.dialable(key)
            || self.members.coordinating(key)
            || !self.shows_itself(kept, peer)
            || peer.holds_a_direct_link_at_this_end();
        if unfit {
            return;
        }
        let unlinked = kept && !peer.stands() && self.members.https(key).is_none();
        let proof = self.proof(key);
        let carriers = match unlinked {
            true => self.members.kept_keys().into_iter().collect(),
            false => self.members.coordinator_keys(),
        };
        for carrier in carriers.into_iter().filter(|carrier| carrier != key) {
            let Some(carrying) = peers.get(&carrier) else {
                continue;
            };
            let Some(connection) = carrying.live() else {
                continue;
            };
            let place = self.told_through(&carrier, Some(&connection));
            let introduction = Introduction {
                reply: !place.is_empty(),
                place,
                proof: proof.clone(),
            };
            let mut carriers = self.carriers();
            carriers.hold(key, &carrier);
            carrying.ask(key, &introduction, kept);
        }
    }

    fn told_through(&self, carrier: &PublicKey, connection: Option<&quinn::Connection>) -> Place {
        let mut udp = self.mine.borrow().clone();
        let inside = connection
            .filter(|_| self.members.coordinating(carrier))
            .and_then(|connection| self.quic.inside(far(connection)));
        let inside =
            inside.filter(|at| !public(at.ip()) && !at.ip().is_loopback() && !udp.contains(at));
        udp.extend(inside);
        let web = self.members.https(&self.me);
        Place { udp, web }
    }

    fn heard(self: &Arc<Self>, from: &PublicKey, link: usize, said: Said) -> Option<Said> {
        match said {
            Said::Mine { addrs } => {
                if let Some(peer) = self.known(from) {
                    peer.told(control::read_addrs(&addrs));
                }
            }
            Said::Introduce { to, addrs, reply } => {
                return self.pass(from, link, &to, addrs, reply, None);
            }
            Said::IntroduceProven {
                to,
                addrs,
                reply,
                proof,
            } => return self.pass(from, link, &to, addrs, reply, Some(proof)),
            Said::Introduced {
                from: who,
                addrs,
                reply,
            } => self.met(from, link, &who, addrs, reply, None),
            Said::IntroducedProven {
                from: who,
                addrs,
                reply,
                proof,
            } => self.met(from, link, &who, addrs, reply, Some(proof)),
            Said::Unlinked { to } => self.told_unmet(from, link, &to, Unmet::Unlinked),
            Said::Decline { to } => self.decline(from, &to),
            Said::Declined { from: who } => self.told_unmet(from, link, &who, Unmet::Declined),
            Said::Seen { .. } => {}
            Said::Proven { proof } => {
                if let Some(peer) = self.known(from) {
                    peer.proven.send_replace(Some(proof));
                }
            }
            Said::Lanes { lanes } => {
                if let Some(peer) = self.known(from) {
                    peer.theirs.send_replace(Some(lanes.into_iter().collect()));
                }
            }
        }
        None
    }

    fn pass(
        &self,
        from: &PublicKey,
        link: usize,
        to: &[u8],
        addrs: Vec<String>,
        reply: bool,
        proof: Option<Vec<u8>>,
    ) -> Option<Said> {
        let to = PublicKey::decode(Copying(to)).ok()?;
        if proof.is_some() {
            self.older(Old::Proves);
        }
        let peers = self.peers();
        let (connection, over, answers) = peers.get(from)?.over(link)?;
        let passed = to != self.me && self.members.dialable(&to);
        let carried = peers.get(&to).filter(|_| passed);
        let named = Place::read(&addrs);
        let place = match self.coordinates() {
            false => named,
            true if over == Path::Direct => {
                let udp = named.udp.into_iter().map(canonical).collect();
                Place {
                    udp: passed_on(far(&connection), udp),
                    web: named.web,
                }
            }
            true => return None,
        };
        let linked = carried.is_some_and(|carried| carried.live().is_some());
        let unlinked = self.coordinates() && !linked;
        let answer = unlinked.then(|| Said::Unlinked {
            to: to.as_ref().to_vec(),
        });
        let introduction = Introduction {
            place,
            reply,
            proof,
        };
        let mut askers = self.askers();
        let stands = self.coordinates() && to != self.me && (reply || carried.is_some());
        let anew =
            stands && askers.first_heard_over(link, from, &to, introduction.clone(), answers);
        let Some(carried) = carried else {
            if !stands {
                askers.end(from, &to);
            }
            return answer;
        };
        self.carriers().hold(from, &to);
        carried.post(|outbox| outbox.pass(from, introduction, anew));
        answer
    }

    fn told_unmet(&self, from: &PublicKey, link: usize, to: &[u8], step: Unmet) {
        let Ok(to) = PublicKey::decode(Copying(to)) else {
            return;
        };
        let asked = self.members.coordinating(from);
        if let Some(peer) = self.known(&to).filter(|_| asked) {
            peer.unmet(from, step);
            self.hears_of(from, link, to);
        }
    }

    fn hears_of(&self, from: &PublicKey, link: usize, key: PublicKey) {
        let coordinates = self.members.coordinating(from);
        if let Some(coordinator) = self.known(from).filter(|_| coordinates) {
            coordinator.tells_of(link, key);
        }
    }

    fn decline(&self, from: &PublicKey, to: &[u8]) {
        let Ok(to) = PublicKey::decode(Copying(to)) else {
            return;
        };
        let declined = Said::Declined {
            from: from.as_ref().to_vec(),
        };
        self.askers()
            .answer_one(self.quic.home(), from, &to, &declined);
    }

    fn met(
        self: &Arc<Self>,
        from: &PublicKey,
        link: usize,
        who: &[u8],
        addrs: Vec<String>,
        reply: bool,
        proof: Option<Vec<u8>>,
    ) {
        let Ok(who) = PublicKey::decode(Copying(who)) else {
            return;
        };
        if who == self.me {
            return;
        }
        let place = Place::read(&addrs);
        let coordinated = self.members.coordinating(from);
        let peers = self.peers();
        let vouches = match coordinated {
            true => self.members.dialable(&who),
            false => self.members.kept(from) && self.members.kept(&who),
        };
        let let_in = |peer: &Arc<Peer>| peer.let_in() == Some(LetIn::Known);
        let known = self.members.kept(&who) || peers.get(&who).is_some_and(let_in);
        let asked = coordinated && !known && !place.is_empty();
        let Some(admission) = self.admission.clone().filter(|_| asked) else {
            if vouches {
                self.take(peers, from, who.clone(), place, reply);
                self.hears_of(from, link, who);
            }
            return;
        };
        drop(peers);
        let links = Arc::downgrade(self);
        let from = from.clone();
        self.quic.home().runs(async move {
            let verdict = admission.admits(who.clone(), proof).await;
            let Some(links) = links.upgrade() else {
                return;
            };
            match (links.let_in_by(verdict), verdict) {
                (Some(as_whom), _) => {
                    links.admitted(links.peers(), &from, who.clone(), as_whom, place, reply);
                    links.hears_of(&from, link, who);
                }
                (None, Verdict::Refused) => links.declined(&from, link, &who),
                (None, _) => {}
            }
        });
    }

    fn let_in_by(&self, verdict: Verdict) -> Option<LetIn> {
        match verdict {
            Verdict::Admitted => Some(LetIn::Known),
            Verdict::Refused | Verdict::Unread => {
                self.members.welcomes_strangers().then_some(LetIn::Stranger)
            }
        }
    }

    /// Whether this node lets `peer` learn where it is, by a word or by a dial that comes from there. One
    /// an introducer carried it to learns that once this node keeps it: it knows no key of this node's
    /// before, so it would turn an introduction down.
    fn shows_itself(&self, kept: bool, peer: &Peer) -> bool {
        let asks_nobody = self.admission.is_none() && !peer.carried_to.load(Ordering::Acquire);
        kept || asks_nobody || peer.let_in().is_some()
    }

    fn admitted(
        self: &Arc<Self>,
        mut peers: Peers<'_>,
        from: &PublicKey,
        who: PublicKey,
        as_whom: LetIn,
        place: Place,
        reply: bool,
    ) {
        peers.entry(who.clone()).or_default().lets_in(as_whom);
        self.members.link(&who);
        self.take(peers, from, who.clone(), place, reply);
        self.tend(&who);
    }

    fn declined(&self, from: &PublicKey, link: usize, who: &PublicKey) {
        let over = self.known(from).and_then(|carrier| carrier.over(link));
        if let Some((_, _, answers)) = over {
            let to = who.as_ref().to_vec();
            answer(self.quic.home(), answers, Said::Decline { to });
        }
    }

    fn take(
        &self,
        mut peers: Peers<'_>,
        from: &PublicKey,
        who: PublicKey,
        place: Place,
        reply: bool,
    ) {
        let withdrawn = place.is_empty();
        let introduced = peers.entry(who.clone()).or_default().clone();
        let carrier = peers.entry(from.clone()).or_default().clone();
        let let_in_since = !withdrawn && introduced.turned_down_through().contains(from);
        if let_in_since {
            carrier.settle(&who);
        }
        let called = !self.members.kept(&who);
        let came = called && !reply && introduced.comes_from(&place.udp);
        let dialed = match came {
            true => Place::default(),
            false => place.clone(),
        };
        introduced.introduced(from, dialed);
        let asks = reply && !place.udp.is_empty();
        if introduced.asks_anew(from, asks.then(|| place.udp.clone())) {
            introduced.left(|link| {
                let elsewhere = !place.udp.contains(&far(&link.connection));
                elsewhere.then(|| Left::Far(place.udp.clone()))
            });
        }
        let told = self.told_through(from, carrier.live().as_ref());
        let answers = reply && !told.is_empty() && self.shows_itself(!called, &introduced);
        if answers {
            let mut carriers = self.carriers();
            carriers.hold(&who, from);
            carrier.post(|outbox| outbox.answer(who.clone(), told));
        }
        let forgotten = withdrawn && called && introduced.stranded();
        if forgotten {
            self.lets_go(peers, &who);
        }
    }

    fn asks(&self) -> Asks {
        let seen_directly = !self.outside().is_empty();
        let udp = self.quic.local().ok().filter(|_| !seen_directly);
        let Some(udp) = udp else {
            return Asks::new();
        };
        self.members
            .https_asked(&self.me)
            .into_iter()
            .map(|https| {
                let asked = self.reach.seen(&https, udp);
                async move {
                    let ip = asked.await.inspect_err(|error| {
                        tracing::debug!(target: "ducktape::halo", %https, %error, reason = "unseen", "halo could not learn its address from a member's https address");
                    });
                    Some(SocketAddr::new(ip.ok()?.to_canonical(), udp.port()))
                }
                .boxed()
            })
            .collect()
    }

    fn saw(&self, from: &PublicKey, link: usize, addr: String) {
        let seen = control::read_addrs(&[addr])
            .into_iter()
            .map(canonical)
            .find(|at| public(at.ip()));
        let (Some(at), Some(peer)) = (seen, self.known(from)) else {
            return;
        };
        let held = peer.held();
        let direct = held.iter().any(|held| {
            let direct = held.open() && held.path == Path::Direct && !held.by_door;
            direct && held.connection.stable_id() == link
        });
        if !direct {
            return;
        }
        let moved = self.publish(|seeing| {
            seeing.saw(link, at);
        });
        self.sighted.send_replace(());
        drop(held);
        if moved {
            self.stir();
        }
        self.relearn.notify_one();
    }

    /// Answers what a browser offers. The answer says where this node is, so whoever asks has let the
    /// browser in.
    #[cfg(feature = "browsers")]
    pub(crate) fn answers(&self, offer: &str) -> Result<(String, End, Browser), browsers::Unmet> {
        let held = self.connections.open_introduced();
        self.quic.browsers().answers(offer, self.fronts(), held)
    }

    /// The addresses a browser reaches this node at: those it is seen at, and the one inside its own
    /// network, for a browser that is there too.
    #[cfg(feature = "browsers")]
    fn fronts(&self) -> Vec<Front> {
        let seeing = self.seen.lock().expect("the seen lock is never poisoned");
        let (mine, reached) = (seeing.mine(), seeing.reached());
        drop(seeing);
        let front = |told: &SocketAddr| {
            let main = reached.contains(told) && !self.quic.by_door(told);
            let through = if main { Through::Main } else { Through::Door };
            self.quic.front(through, *told)
        };
        let [there, _] = routes::ELSEWHERE;
        let inside = self.quic.front(Through::Main, there).map(|front| Front {
            told: front.base,
            ..front
        });
        mine.iter().filter_map(front).chain(inside).collect()
    }

    #[cfg(feature = "browsers")]
    pub fn offers(&self) -> mpsc::UnboundedReceiver<Offering> {
        let (brings, offers) = mpsc::unbounded_channel();
        *self
            .offers
            .lock()
            .expect("the offers lock is never poisoned") = Some(brings);
        offers
    }

    /// Hands on what an introducer brought. Where nobody takes it, the stream ends with no answer.
    #[cfg(feature = "browsers")]
    fn brought(&self, offering: Offering) {
        let offers = self
            .offers
            .lock()
            .expect("the offers lock is never poisoned");
        if let Some(offers) = offers.as_ref() {
            offers.send(offering).ok();
        }
    }

    #[cfg(feature = "browsers")]
    pub(crate) fn browsers(&self) -> &Arc<Browsers> {
        self.quic.browsers()
    }

    fn outside(&self) -> Vec<IpAddr> {
        self.outside.borrow().clone()
    }

    pub fn here(&self) -> Here {
        Here {
            inside: self.quic.on_its_networks(),
            outside: self.mine.borrow().clone(),
        }
    }

    pub fn seen_outside(&self) -> watch::Receiver<Vec<IpAddr>> {
        self.outside.subscribe()
    }

    pub fn sighted(&self) -> watch::Receiver<()> {
        self.sighted.subscribe()
    }

    pub fn seen_by_coordinators(&self) -> Vec<IpAddr> {
        let listed = self.members.listed_coordinators();
        let mut links = Vec::new();
        for peer in listed.iter().filter_map(|key| self.known(key)) {
            links.extend(peer.held().iter().map(|held| held.connection.stable_id()));
        }
        let seeing = self.seen.lock().expect("the seen lock is never poisoned");
        let seen = links.iter().filter_map(|link| seeing.seen.get(link));
        seen.map(SocketAddr::ip).collect()
    }

    fn unlearned(&self) -> bool {
        let seeing = self.seen.lock().expect("the seen lock is never poisoned");
        seeing.reached().is_empty()
    }

    fn reckon(&self, change: impl FnOnce(&mut Seeing)) {
        if self.publish(change) {
            self.stir();
        }
    }

    fn publish(&self, change: impl FnOnce(&mut Seeing)) -> bool {
        let mut seeing = self.seen.lock().expect("the seen lock is never poisoned");
        change(&mut seeing);
        let outside: Vec<IpAddr> = seeing.ports.keys().copied().collect();
        self.outside.send_if_modified(|seen| {
            let moved = *seen != outside;
            *seen = outside;
            moved
        });
        let reached = seeing.mine();
        let moved = self.mine.send_if_modified(|mine| {
            let moved = *mine != reached;
            if moved {
                mine.clone_from(&reached);
            }
            moved
        });
        if moved {
            tracing::info!(target: "ducktape::halo", event = "halo_learned", at = ?reached, seeing = seeing.seen.len(), "halo learned the address it is reached at directly");
        }
        moved
    }

    fn carry(
        self: &Arc<Self>,
        key: &PublicKey,
        wire: quic::Wire,
        side: Side,
        way: Way,
        held: Held,
        spoken: Option<quinn::SendStream>,
    ) {
        let connection = wire.connection.clone();
        let (path, by_door, near, piped) = match way {
            Way::Main(near) => (Path::Direct, false, near, None),
            Way::Door(near) => (Path::Direct, true, near, None),
            Way::Piped(piped) => (piped.path, false, None, Some(piped)),
        };
        let session = piped.as_ref().map(|piped| piped.session.clone());
        let relayed_from = piped.as_ref().and_then(|piped| piped.from);
        if !quic::introduces(&connection) {
            self.older(Old::Links);
        }
        let (answers, answered) = mpsc::channel(1);
        let link = Link {
            connection: connection.clone(),
            preferred: preferred(&self.me, key, side),
            path,
            since_ms: unix_ms(),
            relayed_from,
            by_door,
            near,
            left: None,
            silent: wire.silent.clone(),
            answers: answers.clone(),
            told_of: HashSet::new(),
            held: held.clone(),
        };
        let mut peers = self.peers();
        let comes_unseated = side == Side::Accepted || path == Path::Introduced;
        if comes_unseated {
            self.members.link(key);
        }
        if !self.members.dialable(key) {
            drop(peers);
            connection.close(0u32.into(), b"unseated");
            return;
        }
        let called = !self.members.kept(key);
        let spoken = spoken.or_else(|| begun(&connection).now_or_never()?.ok());
        let peer = peers.entry(key.clone()).or_default().clone();
        let carried_there = side == Side::Dialed && path == Path::Introduced;
        if carried_there {
            peer.carried_to.store(true, Ordering::Release);
        }
        peer.adopt(link);
        for (asker, introduction) in self.askers().standing_asks(key) {
            self.carriers().hold(asker, key);
            peer.post(|outbox| outbox.pass(asker, introduction.clone(), false));
        }
        let asked_for = called && path == Path::Direct;
        if asked_for {
            let there = far(&connection);
            peer.unasked(|asked| asked.contains(&there));
        }
        drop(peers);
        self.leaves_behind(key, &peer);
        match called {
            true => self.tend(key),
            false => held.belongs(Owner::Node(key.as_ref().to_vec())),
        }
        let home = self.quic.home();
        home.runs(answering(connection.clone(), answered));
        let carrying = carried(
            Arc::downgrade(self),
            key.clone(),
            wire,
            session,
            answers,
            held,
        );
        home.runs(async move {
            carrying.await;
            if let Some(piped) = piped {
                piped.released_once_its_link_is_drained().await;
            }
        });
        if let Some(admission) = self.admission.clone().filter(|_| called) {
            let (links, linked) = (Arc::downgrade(self), connection.clone());
            home.runs(judging(links, key.clone(), peer.clone(), admission, linked));
        }
        self.outlast(&peer);
        let links = Arc::downgrade(self);
        home.runs(telling(links, key.clone(), connection, path, spoken));
        let unlearned = path == Path::Relayed && self.unlearned();
        if unlearned {
            self.relearn.notify_one();
        }
        if peer.direct() {
            self.settled(key);
        }
        let introduces = self.members.kept(key);
        match introduces {
            true => self.stir(),
            false => self.introduce(key, &peer),
        }
    }

    fn settled(&self, key: &PublicKey) {
        let held = self.carriers().0.get(key).cloned();
        for carrier in held.into_iter().flatten() {
            if let Some(carrying) = self.known(&carrier) {
                carrying.settle(key);
            }
        }
    }

    fn release(
        &self,
        mut peers: Peers<'_>,
        key: &PublicKey,
        connection: Option<&quinn::Connection>,
    ) {
        let unlinked = peers.get(key).is_some_and(|peer| {
            if let Some(connection) = connection {
                peer.forget(connection);
            }
            peer.live().is_none()
        });
        let stranded = peers.get(key).is_some_and(|peer| {
            let shown = self.shows_itself(self.members.kept(key), peer);
            peer.stranded() || (unlinked && !shown)
        });
        if stranded {
            self.members.unlink(key);
        }
        let mut askers = self.askers();
        let over = connection.filter(|_| !unlinked);
        askers.end_over_link_or_every_link(key, over.map(quinn::Connection::stable_id));
        if over.is_none() {
            let carriers = self.carriers();
            let carrying = carriers.0.get(key).into_iter().flatten();
            for carrying in carrying.filter_map(|carrier| peers.get(carrier)) {
                carrying.unask(key);
            }
        }
        if unlinked {
            let to = key.as_ref().to_vec();
            askers.answer(self.quic.home(), key, &Said::Unlinked { to });
            askers.end_all_but_asks(key);
        }
        drop(askers);
        let gone = unlinked && !self.members.dialable(key);
        let forgotten = gone.then(|| peers.remove(key)).flatten();
        if let Some(forgotten) = &forgotten {
            self.unsay(&peers, key, forgotten);
        }
        drop(peers);
        if let Some(connection) = connection {
            let link = connection.stable_id();
            self.reckon(|seeing| {
                seeing.closed(link);
            });
        }
        if let Some(forgotten) = forgotten {
            if let Some(forget) = self.forget.get() {
                forget(key);
            }
            forgotten.changed.send_replace(());
        }
    }

    fn lets_go(&self, peers: Peers<'_>, key: &PublicKey) {
        self.members.unlink(key);
        if let Some(peer) = peers.get(key) {
            peer.unseat();
        }
        self.release(peers, key, None);
    }

    /// The peer of a key this node dials. One it dials no more is let go.
    fn dialed_still(&self, key: &PublicKey) -> Option<Arc<Peer>> {
        let peers = self.peers();
        let peer = peers.get(key)?.clone();
        if self.members.dialable(key) {
            return Some(peer);
        }
        self.lets_go(peers, key);
        None
    }

    fn lost(&self, key: &PublicKey, connection: &quinn::Connection) {
        self.links_ended.fetch_add(1, Ordering::AcqRel);
        self.release(self.peers(), key, Some(connection));
        let unseen = self.outside().is_empty();
        if unseen {
            self.relearn.notify_one();
        }
    }

    fn unmet_where_asked(&self, key: &PublicKey, peer: &Peer, heard: &Told) {
        let peers = self.peers();
        let asked_since = peer.told.borrow().introductions != heard.introductions;
        if asked_since {
            return;
        }
        peer.stays(heard);
        if self.members.kept(key) {
            return;
        }
        peer.unasked(|asked| heard.asked_from(asked));
        if peer.stranded() {
            self.release(peers, key, None);
        }
    }

    /// What a round of dials by `whereabouts` came to. The links are looked at last, since one may have come
    /// up while the round went on, or stands again now that it is over.
    fn ends(&self, key: &PublicKey, peer: &Peer, whereabouts: Whereabouts, attempt: Attempt) {
        let ended = match attempt {
            Attempt::Linked | Attempt::Outdated => None,
            Attempt::Unlinked { web_left, .. } => {
                self.unmet_where_asked(key, peer, &whereabouts.told);
                (!peer.direct()).then(|| Ended {
                    whereabouts,
                    beside_a_link: web_left || peer.stands(),
                    under_way: UnderWay::Nothing,
                })
            }
        };
        peer.ended.send_replace(ended);
    }

    /// The last link this end holds to a peer may go while another is dialed, and only from then on is it
    /// asked for.
    async fn asked_for_until_linked(
        &self,
        key: &PublicKey,
        peer: &Peer,
        mut changed: watch::Receiver<()>,
    ) {
        while !peer.direct() {
            if changed.changed().await.is_err() {
                return;
            }
            self.introduce(key, peer);
        }
    }

    async fn keep(
        self: &Arc<Self>,
        key: &PublicKey,
        tries: &mut u32,
        changed: &mut watch::Receiver<()>,
    ) -> Next {
        changed.borrow_and_update();
        let Some(peer) = self.dialed_still(key) else {
            return Next::Wait;
        };
        if peer.direct() {
            *tries = 0;
            peer.ended.send_replace(None);
            return Next::Wait;
        }
        if !self.shows_itself(self.members.kept(key), &peer) {
            return Next::Wait;
        }
        self.introduce(key, &peer);
        let began = Instant::now();
        let whereabouts = self.whereabouts(key, &peer);
        let halo = whereabouts
            .seated_at()
            .into_iter()
            .chain(whereabouts.given());
        let halo: Vec<String> = halo.cloned().collect();
        let targets = self.targets(&peer, &whereabouts).await;
        let unaddressed = targets.is_empty() && whereabouts.web_if_kept().is_none();
        if unaddressed {
            let attempt = Attempt::Unlinked {
                began,
                web_left: false,
            };
            self.ends(key, &peer, whereabouts, attempt);
            return match halo.is_empty() {
                true => Next::Wait,
                false => attempt.next(),
            };
        }
        let attempt = {
            let dialed = self.dial(key, &peer, targets, &whereabouts);
            let arrived = self.asked_for_until_linked(key, &peer, changed.clone());
            futures::pin_mut!(dialed, arrived);
            match futures::future::select(dialed, arrived).await {
                Either::Left((attempt, _)) => attempt,
                Either::Right(((), _)) => Attempt::Linked,
            }
        };
        self.ends(key, &peer, whereabouts, attempt);
        match attempt {
            Attempt::Linked => *tries = 0,
            Attempt::Outdated => {}
            Attempt::Unlinked { .. } => {
                *tries += 1;
                let worth_a_line = *tries == 2 || tries.is_multiple_of(10);
                if worth_a_line {
                    tracing::debug!(target: "ducktape::halo", peer = %key, at = ?halo, attempts = *tries, reason = "undialed", "halo did not reach a member; it dials again once QUIC's idle timeout has passed since this dial began");
                }
            }
        }
        attempt.next()
    }
}

/// Whether QUIC found the other end gone: it answered nothing for as long as a link may idle, or it had
/// started over and knew nothing of the link.
fn found_gone(why: &quinn::ConnectionError) -> bool {
    matches!(
        why,
        quinn::ConnectionError::TimedOut | quinn::ConnectionError::Reset
    )
}

impl Drop for Links {
    fn drop(&mut self) {
        self.quic.close(HALO_STOPPED);
        self.relearn.notify_one();
    }
}

fn let_go(ended: &quinn::Connection) -> bool {
    let Some(quinn::ConnectionError::ApplicationClosed(close)) = ended.close_reason() else {
        return false;
    };
    close.reason.is_empty() || close.reason == REPLACED
}

async fn resolved(quic: &Quic, halo: &str) -> Option<SocketAddr> {
    let found = tokio::net::lookup_host(halo).await.ok()?;
    let reached = found.filter(|at| quic.reaches(at));
    reached.min_by_key(SocketAddr::is_ipv6)
}

enum Moved {
    Rerouted,
    Opened(Option<SocketAddr>),
}

type Opened = watch::Receiver<Option<SocketAddr>>;

fn moved(moves: routes::Moves, opened: Option<Opened>) -> impl Stream<Item = Moved> + Send {
    let rerouted = moves.map(|()| Moved::Rerouted);
    let told = |mut opened: Opened| async move {
        opened.changed().await.ok()?;
        let at = *opened.borrow_and_update();
        Some((Moved::Opened(at), opened))
    };
    let opened = stream::iter(opened).flat_map(move |opened| stream::unfold(opened, told));
    stream::select(rerouted, opened)
}

async fn moving(links: Weak<Links>, moved: impl Stream<Item = Moved> + Send) {
    let Some(mut lost) = links.upgrade().map(|links| links.lost.subscribe()) else {
        return;
    };
    let following = async {
        futures::pin_mut!(moved);
        while let Some(moved) = moved.next().await {
            let Some(links) = links.upgrade() else {
                return;
            };
            match moved {
                Moved::Rerouted => links.rerouted(),
                Moved::Opened(at) => links.reckon(|seeing| seeing.opened = at),
            }
        }
    };
    let gone = async { while lost.changed().await.is_ok() {} };
    futures::pin_mut!(following, gone);
    futures::future::select(following, gone).await;
}

async fn followed(links: Weak<Links>, key: PublicKey, connection: quinn::Connection) {
    if answers(&connection).await.is_none() {
        return;
    }
    let Some(links) = links.upgrade() else {
        return;
    };
    let Some(peer) = links.known(&key) else {
        return;
    };
    let near = links.quic.near(connection.local_ip(), far(&connection));
    peer.carries_on(&connection, near);
    if peer.direct() {
        links.settled(&key);
    }
    links.outlast(&peer);
}

async fn answers(connection: &quinn::Connection) -> Option<()> {
    let mut asked = begun(connection).await.ok()?;
    asked.finish().ok()?;
    asked.stopped().await.ok()?;
    Some(())
}

/// How many times this end sent what the far end is to answer, a stream's bytes or a probe that holds them. Its
/// own answers go out even where a file fills the link and leaves no room to ask.
fn asked(connection: &quinn::Connection) -> u64 {
    connection.stats().frame_tx.stream
}

/// Ends `silent` where its halo answers over `other`, a link that counts, and still not over this one: it was
/// asked here too, which a link full of a file has room for only at its next probe, and had the time an answer
/// takes on its own way, however short the other's is.
async fn outlasted(silent: quic::Wire, other: quinn::Connection) {
    let before = asked(&silent);
    let mut probed = silent.silent.clone();
    let lagged = answers(&silent);
    let answered_elsewhere = async {
        loop {
            probed.borrow_and_update();
            answers(&other).await?;
            if asked(&silent) > before {
                break;
            }
            probed.changed().await.ok()?;
        }
        let since = Instant::now();
        while since.elapsed() < silent.answers_within() {
            answers(&other).await?;
        }
        answers(&other).await
    };
    futures::pin_mut!(lagged, answered_elsewhere);
    let first = futures::future::select(lagged, answered_elsewhere).await;
    let outlasted = matches!(first, Either::Right((Some(()), _))) && silent.is_silent();
    if outlasted {
        silent.close(0u32.into(), REPLACED);
    }
}

async fn keeping(links: Weak<Links>, key: PublicKey, mut changed: watch::Receiver<()>) {
    let mut tries = 0;
    loop {
        let Some(strong) = links.upgrade() else {
            return;
        };
        let next = strong.keep(&key, &mut tries, &mut changed).await;
        drop(strong);
        let woken = match next {
            Next::Again => true,
            Next::Wait => changed.changed().await.is_ok(),
            Next::Until(due) => {
                let woken = changed.changed();
                let paused = tokio::time::sleep_until(due);
                futures::pin_mut!(woken, paused);
                match futures::future::select(woken, paused).await {
                    Either::Left((woken, _)) => woken.is_ok(),
                    Either::Right(((), _)) => true,
                }
            }
        };
        if !woken {
            return;
        }
    }
}

type Asks = FuturesUnordered<futures::future::BoxFuture<'static, Option<SocketAddr>>>;

async fn first_told(asks: &mut Asks) -> SocketAddr {
    while let Some(told) = asks.next().await {
        if let Some(at) = told {
            return at;
        }
    }
    std::future::pending().await
}

async fn learning(links: Weak<Links>) {
    let Some(relearn) = links.upgrade().map(|links| links.relearn.clone()) else {
        return;
    };
    let mut asks = Asks::new();
    loop {
        let told = {
            let told = first_told(&mut asks);
            let relearned = relearn.notified();
            futures::pin_mut!(told, relearned);
            match futures::future::select(told, relearned).await {
                Either::Left((at, _)) => Some(at),
                Either::Right(((), _)) => None,
            }
        };
        let Some(links) = links.upgrade() else {
            return;
        };
        asks = match told {
            Some(at) => {
                links.reckon(|seeing| seeing.guessed = Some(at));
                Asks::new()
            }
            None => links.asks(),
        };
    }
}

async fn accepting(links: Weak<Links>, socket: quic::Socket, way: By) {
    while let Some(incoming) = socket.accept().await {
        let Some(links) = links.upgrade() else {
            return;
        };
        links.arrives(incoming, way);
    }
    if let Some(links) = links.upgrade() {
        links.lost.send_replace(true);
    }
}

async fn arriving(links: Weak<Links>, incoming: quic::Coming, way: By) {
    let taken = links.upgrade().map(|links| {
        let (came_to, far) = (incoming.came_to(), incoming.far());
        (links.connections.open(0), links.quic.near(came_to, far))
    });
    let Some((held, near)) = taken else {
        return;
    };
    let coming = quic::coming_up(&held, incoming.taken());
    let Ok(connection) = coming.await else {
        return;
    };
    let Some(peer) = quic::peer_of(&connection) else {
        connection.close(0u32.into(), b"no node key");
        return;
    };
    let Some(unwelcome) = links.upgrade().map(|links| links.unwelcome(&peer)) else {
        return;
    };
    if let Some(why) = unwelcome {
        connection.close(0u32.into(), why);
        return;
    }
    let Ok(words) = exchanged(&held, &connection).await else {
        return;
    };
    if let Some(links) = links.upgrade() {
        links.carry_accepted(&peer, connection, words, way(near), held);
    }
}

struct Words {
    ours: quinn::SendStream,
    theirs: quinn::RecvStream,
}

async fn exchanged(held: &Held, connection: &quinn::Connection) -> Result<Words, quic::Error> {
    held.promises(quic::UNPROVED);
    let words = async {
        let ours = begun(connection).await.map_err(quic::Error::Io)?;
        let theirs = connection.accept_uni().await?;
        Ok::<_, quic::Error>(Words { ours, theirs })
    };
    let words = quic::coming_up(held, words).await;
    if matches!(words, Err(quic::Error::Crowded)) {
        connection.close(0u32.into(), quic::NO_ROOM);
    }
    words
}

async fn begun(connection: &quinn::Connection) -> io::Result<quinn::SendStream> {
    let mut send = connection.open_uni().await?;
    send.write_all(&[control::VERSION]).await?;
    Ok(send)
}

async fn carried(
    links: Weak<Links>,
    peer: PublicKey,
    wire: quic::Wire,
    session: Option<Arc<Session>>,
    answers: mpsc::Sender<Said>,
    held: Held,
) {
    let quic::Wire {
        connection,
        mut silent,
    } = wire;
    let last_heard = silent.clone();
    let counted = quic::counted(connection.clone(), held.clone());
    let streams = async {
        let open = Arc::new(AtomicU32::new(0));
        let mut allowed = quic::STREAMS_A_LINK_STARTS_WITH;
        while let Ok((send, recv)) = connection.accept_bi().await {
            let Some(links) = links.upgrade() else {
                return;
            };
            let (kept, open_now) = Open::counted(&open, &held);
            let wider = widened(open_now, allowed).filter(|_| !links.coordinates());
            if let Some(wider) = wider {
                allowed = wider;
                connection.set_max_concurrent_bi_streams(wider.into());
            }
            let carried = Carried {
                send,
                recv,
                link: connection.clone(),
                held: held.clone(),
                _open: Some(kept),
            };
            if links.members.coordinating(&peer) {
                links.runs(introduced(Arc::downgrade(&links), carried));
                continue;
            }
            let _ = links.inbound.send((peer.clone(), carried)).await;
        }
    };
    let datagrams = async {
        while let Ok(datagram) = connection.read_datagram().await {
            let Some(links) = links.upgrade() else {
                return;
            };
            held.moved();
            if held.introduced() {
                continue;
            }
            let _ = links.received.try_send((peer.clone(), datagram));
        }
    };
    let said = async {
        while let Ok(recv) = connection.accept_uni().await {
            let Some(links) = links.upgrade() else {
                return;
            };
            let link = connection.stable_id();
            links.hears_words(&peer, link, recv, answers.clone(), held.clone());
        }
    };
    let piped = async {
        match &session {
            Some(session) => {
                session.ended().await;
            }
            None => std::future::pending::<()>().await,
        }
        connection.close(0u32.into(), b"relay ended");
    };
    let silences = async {
        let mut was = false;
        while let Ok(now) = silent.wait_for(|now| *now != was).await.map(|now| *now) {
            was = now;
            tracing::debug!(target: "ducktape::halo", event = "halo_silent", %peer, silent = now, "whether a linked key's halo leaves QUIC's probes unanswered changed");
            let Some(links) = links.upgrade() else {
                return;
            };
            match now {
                true => links.silenced(&peer),
                false => links.answers_again(&peer),
            }
        }
        std::future::pending::<()>().await
    };
    futures::pin_mut!(counted, streams, datagrams, said, piped, silences);
    let ended = futures::future::select(streams, datagrams);
    let ended = futures::future::select(ended, said);
    let ended = futures::future::select(ended, counted);
    let ended = futures::future::select(ended, silences);
    futures::future::select(ended, piped).await;
    if let Some(links) = links.upgrade() {
        let why = connection.close_reason();
        let relay = session.as_deref().and_then(Session::end);
        let peer_named = links.named(&peer);
        tracing::info!(target: "ducktape::halo", peer = peer_named, reason = ?why, ?relay, "halo lost a link to a member");
        let broke = *last_heard.borrow()
            || why.as_ref().is_some_and(found_gone)
            || relay.as_ref().is_some_and(relay::Ended::broke_off);
        if broke {
            links.links_broken.fetch_add(1, Ordering::AcqRel);
        }
        links.lost(&peer, &connection);
    }
}

/// A stream an introducer opened here: a link of somebody it carries, or what a browser offers.
async fn introduced(links: Weak<Links>, mut stream: Carried) {
    let ask = async {
        let length = asking::length(&mut stream).await.ok()??;
        asking::said::<finding::Ask>(&mut stream, length)
            .await
            .ok()?
    };
    let ask = ask.await;
    let Some(links) = links.upgrade() else {
        return;
    };
    match ask {
        Some(finding::Ask::Carried) => arrives(&links, stream).await,
        #[cfg(feature = "browsers")]
        Some(finding::Ask::Offered(offered)) => links.brought(Offering::over(stream, offered)),
        _ => {}
    }
}

async fn arrives(links: &Arc<Links>, stream: Carried) {
    let held = links.connections.open_introduced();
    let arrived = links.arrived_over(asking::pipe(stream), held, Path::Introduced, None);
    if let Err(error) = arrived.await {
        tracing::debug!(target: "ducktape::halo", event = "halo_unintroduced", %error, "a link an introducer carried here did not come up");
    }
}

async fn hearing(
    links: Weak<Links>,
    from: PublicKey,
    link: usize,
    mut recv: quinn::RecvStream,
    answers: mpsc::Sender<Said>,
    held: Held,
) {
    let _saying = held.keeps(control::SAID_BYTES as u64);
    let Ok(version) = recv.read_u8().await else {
        return;
    };
    if version != control::VERSION {
        return;
    }
    loop {
        let said = match control::read(&mut recv).await {
            Ok(Some(said)) => said,
            Ok(None) => return,
            Err(error) => {
                tracing::debug!(target: "ducktape::halo", event = "halo_said_ended", %from, %error, "a linked key's words end here");
                return;
            }
        };
        held.moved();
        let Ok(room) = answers.reserve().await else {
            return;
        };
        let answer = {
            let Some(links) = links.upgrade() else {
                return;
            };
            match said {
                Said::Seen { addr } => {
                    if let Some(peer) = links.known(&from) {
                        peer.held_there(link);
                    }
                    links.saw(&from, link, addr);
                    None
                }
                said => links.heard(&from, link, said),
            }
        };
        if let Some(answer) = answer {
            room.send(answer);
        }
    }
}

async fn answering(connection: quinn::Connection, mut answers: mpsc::Receiver<Said>) {
    let Some(mut answer) = answers.recv().await else {
        return;
    };
    let Ok(mut send) = begun(&connection).await else {
        return;
    };
    while control::write(&mut send, &answer).await.is_ok() {
        let Some(next) = answers.recv().await else {
            return;
        };
        answer = next;
    }
}

fn vouched(kept: bool, anchor: Option<IpAddr>, at: &SocketAddr) -> bool {
    kept || anchor == Some(at.ip().to_canonical())
}

fn beside(outside: &[IpAddr], addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut seen = addrs.iter().filter(|at| public(at.ip())).peekable();
    if seen.peek().is_none() {
        return addrs;
    }
    let behind_mine = seen.any(|at| outside.contains(&at.ip()));
    addrs
        .into_iter()
        .filter(|at| public(at.ip()) || behind_mine)
        .collect()
}

fn passed_on(seen: SocketAddr, named: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let there = |at: &&SocketAddr| at.ip() == seen.ip() && **at != seen;
    let own = |at: &&SocketAddr| global(at.ip()) && at.ip() != seen.ip();
    let port = named.iter().find(there);
    let own = named.iter().find(own);
    let inside = named
        .iter()
        .filter(|at| !public(at.ip()) && at.ip() != seen.ip());
    let besides = port.into_iter().chain(own).chain(inside);
    std::iter::once(&seen).chain(besides).copied().collect()
}

fn where_seen(mut addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let seen = addrs.first().map(SocketAddr::ip);
    addrs.retain(|at| !public(at.ip()) || Some(at.ip()) == seen);
    addrs
}

#[derive(Default)]
struct Seeing {
    guessed: Option<SocketAddr>,
    door: Option<u16>,
    opened: Option<SocketAddr>,
    own: Option<SocketAddr>,
    seen: HashMap<usize, SocketAddr>,
    ports: BTreeMap<IpAddr, BTreeMap<u16, usize>>,
}

impl Seeing {
    fn saw(&mut self, link: usize, at: SocketAddr) {
        self.closed(link);
        self.seen.insert(link, at);
        let links = self.ports.entry(at.ip()).or_default().entry(at.port());
        *links.or_default() += 1;
    }

    fn closed(&mut self, link: usize) {
        let Some(at) = self.seen.remove(&link) else {
            return;
        };
        let Some(ports) = self.ports.get_mut(&at.ip()) else {
            return;
        };
        if let Some(links) = ports.get_mut(&at.port()) {
            *links -= 1;
        }
        ports.retain(|_, links| *links > 0);
        if ports.is_empty() {
            self.ports.remove(&at.ip());
        }
    }

    fn reached(&self) -> Vec<SocketAddr> {
        if self.ports.is_empty() {
            return self.guessed.into_iter().collect();
        }
        let at_one_port = |(ip, ports): (&IpAddr, &BTreeMap<u16, usize>)| {
            let mut ports = ports.keys();
            let port = ports.next()?;
            let only = ports.next().is_none();
            only.then(|| SocketAddr::new(*ip, *port))
        };
        self.ports.iter().filter_map(at_one_port).collect()
    }

    fn by_hand(&self) -> Vec<SocketAddr> {
        let outside = self.ports.keys().filter(|ip| ip.is_ipv4());
        let door = |ip: &IpAddr| Some(SocketAddr::new(*ip, self.door?));
        outside.filter_map(door).collect()
    }

    fn mine(&self) -> Vec<SocketAddr> {
        let mut mine = self.reached();
        let door = match self.opened {
            Some(at) => vec![at],
            None => self.by_hand(),
        };
        for at in door.into_iter().chain(self.own) {
            if !mine.contains(&at) {
                mine.push(at);
            }
        }
        mine
    }
}

pub(crate) fn id_told(lanes: &HashMap<String, LaneId>, name: &str) -> Option<LaneId> {
    let by_name = || lanes.values().copied().find(|id| *id == UNNUMBERED);
    lanes.get(name).copied().or_else(by_name)
}

/// Asks whom a key that linked in is, and again with each proof it says, until the admission knows
/// it or the link ends. Until it is let in, its link carries what it opens and no word of where this
/// node is.
async fn judging(
    links: Weak<Links>,
    key: PublicKey,
    peer: Arc<Peer>,
    admission: Arc<dyn Admission>,
    connection: quinn::Connection,
) {
    let mut proven = peer.proven.subscribe();
    while peer.let_in() != Some(LetIn::Known) {
        let proof = proven.borrow_and_update().clone();
        let verdict = admission.admits(key.clone(), proof).await;
        let Some(strong) = links.upgrade() else {
            return;
        };
        if let Some(as_whom) = strong.let_in_by(verdict) {
            peer.lets_in(as_whom);
            peer.changed.send_replace(());
            peer.posted.send_replace(());
        }
        drop(strong);
        if verdict == Verdict::Admitted {
            return;
        }
        tokio::select! {
            _ = proven.changed() => {}
            _ = connection.closed() => return,
        }
    }
}

async fn telling(
    links: Weak<Links>,
    key: PublicKey,
    connection: quinn::Connection,
    path: Path,
    spoken: Option<quinn::SendStream>,
) {
    let Some(strong) = links.upgrade() else {
        return;
    };
    let mut mine = strong.mine.subscribe();
    let mut ours = strong.lanes.subscribe();
    let mut named = strong.named.subscribe();
    let Some(peer) = strong.known(&key) else {
        return;
    };
    drop(strong);
    let mut posted = peer.posted.subscribe();
    let send = match spoken {
        Some(send) => Ok(send),
        None => begun(&connection).await,
    };
    let Ok(mut send) = send else {
        return;
    };
    if path == Path::Direct {
        let seen = Said::Seen {
            addr: far(&connection).to_string(),
        };
        if control::write(&mut send, &seen).await.is_err() {
            return;
        }
    }
    let mut said_mine: Vec<SocketAddr> = Vec::new();
    let mut said_lanes: Vec<(String, LaneId)> = Vec::new();
    let mut said_proof: (u64, Option<Vec<u8>>) = (0, None);
    let mut words = Spoken::default();
    loop {
        let lanes = ours.borrow_and_update().clone();
        let tells_lanes = !lanes.is_empty() && lanes != said_lanes;
        if tells_lanes {
            let said = Said::Lanes {
                lanes: lanes.clone(),
            };
            if control::write(&mut send, &said).await.is_err() {
                return;
            }
            said_lanes = lanes;
        }
        let Some(strong) = links.upgrade() else {
            return;
        };
        let shown = strong.shows_itself(strong.members.kept(&key), &peer);
        let proof = (*named.borrow_and_update(), strong.proof(&key));
        drop(strong);
        if proof != said_proof {
            let said = Said::Proven {
                proof: proof.1.clone().unwrap_or_default(),
            };
            if control::write(&mut send, &said).await.is_err() {
                return;
            }
            said_proof = proof;
        }
        let reached = mine.borrow_and_update().clone();
        let current = if shown { reached } else { Vec::new() };
        if current != said_mine {
            let said = Said::Mine {
                addrs: control::written(&current),
            };
            if control::write(&mut send, &said).await.is_err() {
                return;
            }
            said_mine = current;
        }
        posted.borrow_and_update();
        for fresh in words.fresh(peer.said()) {
            if control::write(&mut send, &fresh).await.is_err() {
                return;
            }
        }
        let woken = futures::future::select_all([
            mine.changed().boxed(),
            posted.changed().boxed(),
            ours.changed().boxed(),
            named.changed().boxed(),
        ]);
        let closed = connection.closed();
        futures::pin_mut!(closed);
        match futures::future::select(woken, closed).await {
            Either::Left(((Ok(()), _, _), _)) => {}
            Either::Left(_) | Either::Right(_) => return,
        }
    }
}

impl Transport for Arc<Links> {
    type Stream = Carried;

    async fn connect(&self, to: &PublicKey) -> Result<Carried, Error> {
        let mut connection = self.connection(to).await?;
        loop {
            if let Some(peer) = self.known(to)
                && let Some(stream) = self.open_on(&peer, connection.clone()).await
            {
                return Ok(stream);
            }
            connection = self.instead(to, &connection).await?;
        }
    }

    async fn outlived(&self, to: &PublicKey, stream: Carried) -> bool {
        let ended = stream.link.close_reason().is_some();
        ended && self.instead(to, &stream.link).await.is_ok()
    }

    async fn accept(&self) -> Option<(PublicKey, Carried)> {
        self.accepted.lock().await.recv().await
    }

    async fn send_datagram(&self, to: &PublicKey, frame: Bytes) -> Result<(), Error> {
        let connection = self.connection(to).await?;
        let most = connection.max_datagram_size().unwrap_or(0);
        let fits = frame.len() <= most;
        if !fits {
            return Err(Error::Oversized(frame.len()));
        }
        connection
            .send_datagram(frame)
            .map_err(|_| Error::NoDatagrams(to.clone()))
    }

    async fn recv_datagram(&self) -> Option<(PublicKey, Bytes)> {
        self.datagrams.lock().await.recv().await
    }

    fn served(&self, lanes: Vec<(String, LaneId)>) {
        self.lanes.send_replace(lanes);
    }

    fn on_forgotten(&self, forget: impl Fn(&PublicKey) + Send + Sync + 'static) {
        let first = self.forget.set(Box::new(forget)).is_ok();
        assert!(first, "one plane is carried over these links");
    }

    fn holds_link(&self, to: &PublicKey) -> bool {
        self.known(to).is_some_and(|peer| peer.live().is_some())
    }

    fn away(&self, key: &PublicKey) -> bool {
        Links::away(self, key)
    }

    async fn lane_of(&self, to: &PublicKey, name: &str) -> Result<LaneId, Error> {
        let mut connection = self.connection(to).await?;
        let mut theirs = self.peer(to).theirs.subscribe();
        loop {
            let told = theirs
                .borrow_and_update()
                .as_ref()
                .map(|lanes| id_told(lanes, name));
            match told {
                Some(Some(id)) => return Ok(id),
                Some(None) => return Err(Error::NoLane(name.to_owned())),
                None => {}
            }
            let ended = {
                let heard = theirs.changed();
                let closed = connection.closed();
                futures::pin_mut!(heard, closed);
                match futures::future::select(heard, closed).await {
                    Either::Left((Ok(()), _)) => false,
                    Either::Left((Err(_), _)) => return Err(Error::Unreachable(to.clone())),
                    Either::Right(_) => true,
                }
            };
            if ended {
                connection = self.instead(to, &connection).await?;
                theirs = self.peer(to).theirs.subscribe();
            }
        }
    }
}

impl transport::Medium for Arc<Links> {
    fn seated(&self, changed: Vec<PublicKey>) {
        Links::seated(self, changed);
    }

    fn peered(&self, changed: Vec<PublicKey>) {
        Links::peered(self, changed);
    }

    fn unpeered(&self, gone: Vec<PublicKey>) {
        Links::unpeered(self, gone);
    }

    async fn linked(&self, key: &PublicKey) {
        Links::linked(self, key).await;
    }

    async fn unlinked(&self, key: &PublicKey) {
        Links::unlinked(self, key).await;
    }

    fn link_changes(&self, key: &PublicKey) -> watch::Receiver<()> {
        Links::link_changes(self, key)
    }

    fn told_lanes(&self, key: &PublicKey) -> watch::Receiver<Option<HashMap<String, LaneId>>> {
        Links::told_lanes(self, key)
    }

    fn connections(&self) -> &Arc<Connections> {
        Links::connections(self)
    }
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
    use connections::{Left, Sizes};

    use super::*;
    use crate::members::Seat;
    use crate::nat::{Host, Internet, Kind, Router};
    use crate::quic::Routes;

    fn seat(key: PublicKey, port: u16) -> Seat {
        Seat {
            key,
            halo: Some(format!("localhost:{port}")),
            https: None,
            validator: true,
        }
    }

    fn asking(addrs: &[SocketAddr], reply: bool) -> Introduction {
        Introduction {
            place: addrs.to_vec().into(),
            reply,
            proof: None,
        }
    }

    fn started(context: &runtime::Context, seed: u64, seats: Vec<Seat>) -> Arc<Links> {
        reaching(context, seed, seats, crate::reach::Https::shared())
    }

    fn reaching(
        context: &runtime::Context,
        seed: u64,
        seats: Vec<Seat>,
        reach: Arc<dyn Reach>,
    ) -> Arc<Links> {
        counting(context, seed, seats, reach, Arc::default())
    }

    fn counting(
        context: &runtime::Context,
        seed: u64,
        seats: Vec<Seat>,
        reach: Arc<dyn Reach>,
        connections: Arc<Connections>,
    ) -> Arc<Links> {
        let members = Arc::new(Members::default());
        members.seat(seats);
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        Links::start(
            context,
            PrivateKey::from_seed(seed),
            members,
            udp.into(),
            None,
            Queues::default(),
            reach,
            None,
            connections,
        )
        .unwrap()
    }

    fn whereabouts(node: &Arc<Links>, key: &PublicKey) -> Whereabouts {
        node.whereabouts(key, &node.peer(key))
    }

    fn ended_in_vain(node: &Arc<Links>, key: &PublicKey) -> Ended {
        Ended {
            whereabouts: whereabouts(node, key),
            beside_a_link: false,
            under_way: UnderWay::Nothing,
        }
    }

    async fn targets(node: &Arc<Links>, key: &PublicKey) -> Vec<SocketAddr> {
        let by = whereabouts(node, key);
        let at = node.targets(&node.peer(key), &by).await;
        [Vec::from_iter(at.seated), at.told, at.given].concat()
    }

    struct Quiet {
        answers: &'static str,
        asked: mpsc::UnboundedSender<(String, tokio::sync::oneshot::Receiver<()>)>,
    }

    impl Reach for Quiet {
        fn relay(&self, _: &str) -> crate::reach::Reached<Pipe> {
            Box::pin(async { Err(io::ErrorKind::Unsupported.into()) })
        }

        fn seen(&self, https: &str, _: SocketAddr) -> crate::reach::Reached<IpAddr> {
            let (asking, dropped) = tokio::sync::oneshot::channel();
            self.asked.send((https.to_owned(), dropped)).unwrap();
            let answers = https == self.answers;
            Box::pin(async move {
                let _asking = asking;
                if !answers {
                    std::future::pending::<()>().await;
                }
                Ok("203.0.113.7".parse().unwrap())
            })
        }
    }

    fn proxied(seed: u64, https: &str) -> Seat {
        Seat {
            key: PrivateKey::from_seed(seed).public_key(),
            halo: None,
            https: Some(https.to_owned()),
            validator: true,
        }
    }

    #[test]
    fn a_member_that_never_answers_keeps_no_other_from_telling_a_node_its_address() {
        runtime::Runner::default().start(|context| async move {
            let (asked, mut asks) = mpsc::unbounded_channel();
            let quiet = Quiet {
                answers: "wss://speaks",
                asked,
            };
            let seats = vec![
                proxied(1, "wss://quiet-own"),
                proxied(2, "wss://quiet"),
                proxied(3, "wss://speaks"),
            ];
            let links = reaching(&context, 1, seats, Arc::new(quiet));
            links.relearn.notify_one();
            let mut mine = links.reached_at();
            mine.wait_for(|mine| !mine.is_empty()).await.unwrap();
            let port = links.udp().unwrap().port();
            let told = SocketAddr::new("203.0.113.7".parse().unwrap(), port);
            assert_eq!(*mine.borrow(), [told]);
            for _ in 0..3 {
                let (_, dropped) = asks.recv().await.unwrap();
                assert!(dropped.await.is_err(), "no ask outlives the first answer");
            }
        });
    }

    #[test]
    fn a_node_that_waits_for_its_address_ends_with_its_links() {
        runtime::Runner::default().start(|context| async move {
            let (asked, mut asks) = mpsc::unbounded_channel();
            let quiet = Quiet { answers: "", asked };
            let links = reaching(
                &context,
                1,
                vec![proxied(2, "wss://quiet")],
                Arc::new(quiet),
            );
            links.relearn.notify_one();
            let (_, dropped) = asks.recv().await.unwrap();
            let held = Arc::downgrade(&links);
            drop(links);
            assert!(dropped.await.is_err());
            assert!(held.upgrade().is_none());
        });
    }

    #[test]
    fn both_ends_of_a_pair_dial_at_once() {
        runtime::Runner::default().start(|context| async move {
            for (near, far) in [(1, 2), (2, 1)] {
                let key = PrivateKey::from_seed(far).public_key();
                let me = PrivateKey::from_seed(near).public_key();
                let there = started(&context.child("there"), far, vec![seat(me, 1)]);
                let there_at = there.udp().unwrap().port();
                let here = started(
                    &context.child("here"),
                    near,
                    vec![seat(key.clone(), there_at)],
                );
                let peer = here.peer(&key);
                let mut changed = peer.changed.subscribe();
                let next = here.keep(&key, &mut 0, &mut changed).await;
                assert_eq!((next, peer.direct()), (Next::Wait, true));
            }
        });
    }

    fn say(links: &Arc<Links>, from: &PublicKey, said: Said) -> Option<Said> {
        let live = links.known(from).and_then(|peer| peer.live());
        let link = live.map_or(0, |connection| connection.stable_id());
        links.heard(from, link, said)
    }

    #[test]
    fn an_endpoint_that_stops_taking_links_is_told_lost() {
        runtime::Runner::default().start(|context| async move {
            let links = started(&context, 1, vec![]);
            let lost = links.endpoint_lost();
            links.quic.endpoint().close(0u32.into(), b"gone");
            lost.await;
        });
    }

    #[test]
    fn a_member_whose_halo_is_stopping_is_dialed_again_whoever_else_is_linked() {
        runtime::Runner::default().start(|context| async move {
            let [near, other, far] = [1, 2, 3].map(|seed| PrivateKey::from_seed(seed).public_key());
            let standing = started(&context.child("standing"), 2, vec![seat(near.clone(), 1)]);
            let stopping = started(&context.child("stopping"), 3, vec![seat(near, 1)]);
            let [other_at, far_at] =
                [&standing, &stopping].map(|links| links.udp().unwrap().port());
            stopping.quic.close(HALO_STOPPED);
            let seats = vec![seat(other.clone(), other_at), seat(far.clone(), far_at)];
            let here = started(&context.child("here"), 1, seats);
            let kept = async |key: &PublicKey| {
                let mut changed = here.peer(key).changed.subscribe();
                here.keep(key, &mut 0, &mut changed).await
            };
            assert_eq!(kept(&other).await, Next::Wait);
            let next = kept(&far).await;
            assert!(matches!(next, Next::Until(_)), "{next:?}");
            assert_eq!(here.path(&other), Some(Path::Direct));
            drop((standing, stopping));
        });
    }

    #[test]
    fn an_introduction_that_fails_says_why() {
        runtime::Runner::default().start(|context| async move {
            let links = started(&context, 1, vec![]);
            let key = PrivateKey::from_seed(2);
            let elsewhere =
                quic::open_server(&key, b"elsewhere", quic::IDLE, quic::IDLE / 2).unwrap();
            let serving =
                quinn::Endpoint::server(elsewhere, "127.0.0.1:0".parse().unwrap()).unwrap();
            let at = serving.local_addr().unwrap();
            let accepting = serving.clone();
            tokio::spawn(async move {
                while let Some(incoming) = accepting.accept().await {
                    let _ = incoming.await;
                }
            });
            let refused = links.key_at(&at.to_string()).await.unwrap_err();
            assert!(matches!(refused, Unintroduced::Undialed(_)), "{refused}");
            let said = refused.to_string();
            assert!(said.starts_with("undialed: quic: "), "{said}");
        });
    }

    #[test]
    fn a_peer_keeps_the_lane_ids_told_before_it_peered_the_teller_and_a_stranger_tells_none() {
        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let stranger = PrivateKey::from_seed(3).public_key();
            let here = started(&context, 1, vec![seat(near.clone(), 1)]);
            let there = started(&context, 2, vec![seat(far.clone(), 1)]);
            let here_at = here.udp().unwrap().port();
            let there_at = there.udp().unwrap().port();
            here.peered(here.members.peer(1, [seat(far.clone(), there_at)]));
            there.served(vec![("ducktape/crosspond".into(), 7)]);
            let asked = here.lane_of(&far, "ducktape/crosspond");
            let peering = async {
                there.linked(&near).await;
                say(
                    &there,
                    &near,
                    Said::Lanes {
                        lanes: vec![("ducktape/crosspond".into(), 5)],
                    },
                );
                there.peered(there.members.peer(1, [seat(near.clone(), here_at)]));
            };
            let (asked, ()) = futures::join!(asked, peering);
            assert_eq!(asked.unwrap(), 7);
            assert_eq!(there.lane_of(&near, "ducktape/crosspond").await.unwrap(), 5);
            let unserved = here.lane_of(&far, "ducktape/blobs").await;
            assert!(matches!(unserved, Err(Error::NoLane(_))));
            say(
                &here,
                &stranger,
                Said::Lanes {
                    lanes: vec![("ducktape/crosspond".into(), 9)],
                },
            );
            assert!(!here.peers.lock().unwrap().contains_key(&stranger));
        });
    }

    #[test]
    fn a_table_past_the_last_number_is_told_in_one_message_and_its_late_lanes_open_by_name() {
        use abi::role::halo::MAX_NAME;

        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, vec![seat(near, 1)]);
            let there = started(&context.child("there"), 2, vec![seat(far.clone(), 1)]);
            let there_at = there.udp().unwrap().port();
            here.peered(here.members.peer(1, [seat(far.clone(), there_at)]));
            let planed = |links: &Arc<Links>| {
                let members = links.members.clone();
                crate::Plane::new(Arc::new(links.clone()), members, crate::Pacer::unlimited())
            };
            let lane = |name: String, id: LaneId| crate::Lane {
                name,
                id,
                cap: crate::Class::Member,
                enabled: true,
                pinned: false,
                since: 0,
            };
            let long = |n: usize| format!("{n:0>MAX_NAME$}");
            let numbered = |n: usize| LaneId::try_from(n).unwrap_or(UNNUMBERED);
            let late = usize::from(UNNUMBERED) + 1;
            let table = (0..=late).map(|n| lane(long(n), numbered(n)));
            let serving = planed(&there);
            serving.lanes(table.collect());
            let told = there.lanes.borrow().clone();
            let said = Said::Lanes { lanes: told };
            control::write(&mut Vec::new(), &said).await.unwrap();

            let asking = planed(&here);
            asking.lanes(vec![lane(long(late), 7), lane("unserved".into(), 8)]);
            let taking = serving.streams(&long(late), 1).unwrap();
            let member = crate::Class::Member;
            let opened = asking.open(&long(late), &far, member, b"late").await;
            let _open = opened.unwrap();
            assert_eq!(taking.accept().await.unwrap().meta, b"late");
            let unserved = asking.open("unserved", &far, member, b"").await;
            let Err(Error::Refused { reason, .. }) = unserved else {
                panic!("the far end took a lane it does not serve");
            };
            assert_eq!(reason, crate::Refusal::NoLane);
        });
    }

    #[test]
    fn a_word_from_or_about_a_key_that_is_not_seated_moves_nothing() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let member = PrivateKey::from_seed(2).public_key();
            let stranger = PrivateKey::from_seed(3).public_key();
            let links = started(&context, 1, vec![seat(me, 1), seat(member.clone(), 1)]);
            let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            let addrs = control::written(&at);
            say(
                &links,
                &stranger,
                Said::Mine {
                    addrs: addrs.clone(),
                },
            );
            say(
                &links,
                &stranger,
                Said::Introduce {
                    to: member.as_ref().to_vec(),
                    addrs: addrs.clone(),
                    reply: true,
                },
            );
            say(
                &links,
                &stranger,
                Said::Introduced {
                    from: member.as_ref().to_vec(),
                    addrs: addrs.clone(),
                    reply: true,
                },
            );
            say(
                &links,
                &member,
                Said::Introduce {
                    to: stranger.as_ref().to_vec(),
                    addrs: addrs.clone(),
                    reply: true,
                },
            );
            say(
                &links,
                &member,
                Said::Introduced {
                    from: stranger.as_ref().to_vec(),
                    addrs,
                    reply: true,
                },
            );
            let peers = links.peers.lock().unwrap();
            assert!(
                !peers.contains_key(&stranger),
                "nothing is held for a key that is not seated"
            );
            let moved = peers.get(&member).is_some_and(|peer| {
                *peer.told.borrow() != Told::default() || !peer.said().is_empty()
            });
            assert!(!moved, "a stranger's word moved nothing of a member's");
        });
    }

    #[test]
    fn a_link_allows_twice_the_streams_once_its_peer_holds_half() {
        let at_first = quic::STREAMS_A_LINK_STARTS_WITH;
        assert_eq!(widened(at_first / 2 - 1, at_first), None);
        assert_eq!(widened(at_first / 2, at_first), Some(at_first * 2));
        assert_eq!(widened(u32::MAX, u32::MAX), Some(u32::MAX));
    }

    #[test]
    fn a_stream_is_counted_on_its_link_until_it_is_dropped() {
        let open = Arc::new(AtomicU32::new(0));
        let held = Arc::new(Connections::default()).open(0);
        let (first, open_now) = Open::counted(&open, &held);
        assert_eq!(open_now, 1);
        let (second, open_now) = Open::counted(&open, &held);
        assert_eq!(open_now, 2);
        drop(first);
        assert_eq!(open.load(Ordering::Acquire), 1);
        drop(second);
        assert_eq!(open.load(Ordering::Acquire), 0);
    }

    #[test]
    fn a_peer_holding_every_stream_a_link_began_with_opens_more() {
        use tokio::io::AsyncWriteExt as _;

        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let stranger_key = PrivateKey::from_seed(3).public_key();
            let node = started(&context.child("node"), 1, vec![seat(me.clone(), 1)]);
            let port = node.udp().unwrap().port();
            let stranger = started(&context.child("stranger"), 3, vec![seat(me.clone(), port)]);
            let past_two_widenings = quic::STREAMS_A_LINK_STARTS_WITH * 2 + 1;
            let mut held = Vec::new();
            for _ in 0..past_two_widenings {
                let mut opened = stranger.connect(&me).await.unwrap();
                opened.write_all(b"held").await.unwrap();
                let (from, taken) = node.accept().await.unwrap();
                assert_eq!(from, stranger_key);
                held.push((opened, taken));
            }
            let all_held = u32::try_from(held.len()).unwrap();
            assert_eq!(all_held, past_two_widenings, "every stream stayed open");
        });
    }

    #[test]
    fn connected_names_each_linked_key_with_its_path_and_since_until_its_link_ends() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let stranger_key = PrivateKey::from_seed(3).public_key();
            let node = started(&context.child("node"), 1, vec![seat(me.clone(), 1)]);
            assert!(node.connected().is_empty(), "nothing is linked yet");
            let port = node.udp().unwrap().port();
            let stranger = started(&context.child("stranger"), 3, vec![seat(me.clone(), port)]);
            let before = unix_ms();
            let stream = stranger.connect(&me).await.unwrap();
            node.linked(&stranger_key).await;
            assert!(node.round_trip(&stranger_key).is_some());
            assert_eq!(node.round_trip(&me), None, "it holds no link to itself");
            let connected = node.connected();
            assert_eq!(connected.len(), 1, "{connected:?}");
            let linked = &connected[0];
            assert_eq!(linked.key, stranger_key);
            assert!(!linked.member, "a stranger is no seated member");
            assert_eq!(linked.path, Path::Direct);
            assert!(
                linked.since_ms >= before && linked.since_ms <= unix_ms(),
                "{linked:?} since {before}"
            );
            drop(stream);
            drop(stranger);
            node.unlinked(&stranger_key).await;
            assert!(node.connected().is_empty(), "an ended link is not listed");
            while node.links_ended() == 0 {
                tokio::task::yield_now().await;
            }
            assert_eq!((node.links_ended(), node.links_broken()), (1, 0));
        });
    }

    #[test]
    fn a_stranger_carries_no_introduction_and_is_forgotten_once_its_last_link_ends() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let member = PrivateKey::from_seed(2).public_key();
            let stranger_key = PrivateKey::from_seed(3).public_key();
            let node = started(
                &context.child("node"),
                1,
                vec![seat(me.clone(), 1), seat(member.clone(), 1)],
            );
            let port = node.udp().unwrap().port();
            let stranger = started(&context.child("stranger"), 3, vec![seat(me.clone(), port)]);
            let stream = stranger.connect(&me).await.unwrap();
            node.linked(&stranger_key).await;
            node.mine
                .send_replace(vec!["203.0.113.7:9100".parse().unwrap()]);
            node.introduce(&member, &node.peer(&member));
            let peer = node.known(&stranger_key).unwrap();
            let mut changed = peer.changed.subscribe();
            assert!(
                peer.said().is_empty(),
                "no introduction rides a stranger's link"
            );
            drop(stream);
            drop(stranger);
            node.unlinked(&stranger_key).await;
            while node.known(&stranger_key).is_some() {
                changed.changed().await.unwrap();
            }
            let kept = node.peers.lock().unwrap().contains_key(&stranger_key);
            assert!(!kept, "the stranger is forgotten with its last link");
        });
    }

    #[test]
    fn a_strangers_traffic_rows_go_with_its_last_link() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let stranger_key = PrivateKey::from_seed(3).public_key();
            let node = started(&context.child("node"), 1, vec![seat(me.clone(), 1)]);
            let port = node.udp().unwrap().port();
            let plane = crate::Plane::new(
                Arc::new(node.clone()),
                node.members.clone(),
                crate::Pacer::unlimited(),
            );
            let lane = crate::Lane {
                name: "blob".into(),
                id: 1,
                cap: crate::Class::Member,
                enabled: true,
                pinned: false,
                since: 0,
            };
            plane.lanes(vec![lane]);
            let taking = plane.streams("blob", 1).unwrap();
            let stranger = started(&context.child("stranger"), 3, vec![seat(me.clone(), port)]);
            let mut opened = stranger.connect(&me).await.unwrap();
            let hello = [1, u8::from(crate::Class::Member), 0, 0];
            tokio::io::AsyncWriteExt::write_all(&mut opened, &hello)
                .await
                .unwrap();
            let taken = taking.accept().await.unwrap();
            assert_eq!(taken.from, stranger_key);
            let peer = node.known(&stranger_key).unwrap();
            let mut changed = peer.changed.subscribe();
            let page = plane.traffic(None, usize::MAX);
            assert_eq!(page.rows.len(), 1, "{page:?}");
            drop((opened, taken, stranger));
            while !plane.traffic(None, usize::MAX).rows.is_empty() {
                changed.changed().await.unwrap();
            }
            assert_eq!(plane.traffic(None, 0).total.streams_opened, 1);
        });
    }

    #[test]
    fn a_link_holds_one_streams_worth_unread_until_it_is_known_to_be_somebodys() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let stranger_key = PrivateKey::from_seed(3).public_key();
            let node = started(&context.child("node"), 1, vec![seat(me.clone(), 1)]);
            let port = node.udp().unwrap().port();
            let stranger = started(&context.child("stranger"), 3, vec![seat(me.clone(), port)]);
            let full = vec![0; quic::STREAM_WINDOW as usize];
            let (unread, mut held) = filled(&stranger, &node, &me).await;
            assert!(
                unread <= quic::STREAM_WINDOW as usize,
                "a link nobody proved to be theirs holds {unread} unread bytes"
            );
            let peer = node.known(&stranger_key).unwrap();
            for link in peer.held().iter() {
                link.held.belongs(Owner::Account(7));
            }
            let mut wider = stranger.connect(&me).await.unwrap();
            wider.send.write_all(&full).await.unwrap();
            wider.send.finish().unwrap();
            held.push(node.accept().await.unwrap().1);
            let (more, rest) = filled(&stranger, &node, &me).await;
            held.extend(rest);
            let unread = unread + full.len() + more;
            assert!(
                unread <= quic::LINK_WINDOW as usize,
                "a link holds {unread} unread bytes"
            );
            for mut taken in held {
                taken.read_to_end(&mut Vec::new()).await.unwrap();
            }
            let mut past = stranger.connect(&me).await.unwrap();
            past.send.write_all(&full).await.unwrap();
        });
    }

    /// Fills streams one after another until the link takes no more, and answers how much it took.
    async fn filled(from: &Arc<Links>, node: &Arc<Links>, me: &PublicKey) -> (usize, Vec<Carried>) {
        let full = vec![0; quic::STREAM_WINDOW as usize];
        let mut unread = 0;
        let mut held = Vec::new();
        for _ in 0..=quic::STREAMS_A_LINK_STARTS_WITH {
            let mut opened = from.connect(me).await.unwrap();
            let Some(wrote) = opened.send.write(&full).now_or_never() else {
                break;
            };
            unread += wrote.unwrap();
            opened.send.finish().unwrap();
            assert_eq!(opened.send.stopped().await.unwrap(), None);
            held.push(node.accept().await.unwrap().1);
        }
        (unread, held)
    }

    #[test]
    fn links_past_the_room_there_is_let_go_of_the_one_that_moved_longest_ago() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let one_link = Sizes {
                idle: 1,
                largest: quic::UNPROVED + quic::UNPROVED / 2,
            };
            let nothing_left = || Left {
                bytes: Some(0),
                files: None,
            };
            let node = counting(
                &context.child("node"),
                1,
                vec![seat(me.clone(), 1)],
                crate::reach::Https::shared(),
                Connections::measured(one_link, nothing_left),
            );
            let port = node.udp().unwrap().port();
            let at = SocketAddr::from(([127, 0, 0, 1], port));
            let stranger = |seed| {
                let members = Arc::new(Members::default());
                members.seat([seat(me.clone(), port)]);
                let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
                Quic::bind(udp, &PrivateKey::from_seed(seed), members).unwrap()
            };
            let (first, second) = (stranger(3), stranger(4));
            let stopped = first.dial(&me, at).await.unwrap();
            answers(&stopped).await.unwrap();
            node.linked(&PrivateKey::from_seed(3).public_key()).await;
            let speaking = second.dial(&me, at).await.unwrap();
            answers(&speaking).await.unwrap();
            let quinn::ConnectionError::ApplicationClosed(closed) = stopped.closed().await else {
                panic!("the node closes the link it lets go");
            };
            assert_eq!(closed.reason, b"no room".as_slice());
            let (mut send, _recv) = speaking.open_bi().await.unwrap();
            send.write_all(b"served").await.unwrap();
            let (from, _stream) = node.accept().await.unwrap();
            assert_eq!(from, PrivateKey::from_seed(4).public_key());
        });
    }

    #[test]
    fn strangers_who_crowd_in_never_cost_a_node_its_own_dial_to_a_member() {
        runtime::Runner::default().start(|context| async move {
            let member = PrivateKey::from_seed(2).public_key();
            let two_connections = Sizes {
                idle: 1,
                largest: 2,
            };
            let nothing_left = || Left {
                bytes: Some(0),
                files: None,
            };
            let node = counting(
                &context.child("node"),
                1,
                Vec::new(),
                crate::reach::Https::shared(),
                Connections::measured(two_connections, nothing_left),
            );
            node.members.seat([seat(member.clone(), 1)]);
            let to_a_member = node.dialing(&member, 0);
            let to_a_caller = node.dialing(&PrivateKey::from_seed(3).public_key(), 0);
            let _newcomer = node.connections.open(0);
            assert!(to_a_caller.is_over(), "a stranger's moved longest ago");
            assert!(!to_a_member.is_over(), "the dial to the member goes on");
        });
    }

    #[test]
    fn a_stream_ends_once_its_far_end_lets_it_go_or_its_link_is_lost() {
        runtime::Runner::default().start(|context| async move {
            use tokio::io::AsyncWriteExt as _;
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, vec![seat(near.clone(), 1)]);
            let there = started(&context.child("there"), 2, vec![seat(far.clone(), 1)]);
            let there_at = there.udp().unwrap().port();
            let holder = here.members.holder();
            here.peered(here.members.peer(holder, [seat(far.clone(), there_at)]));
            here.linked(&far).await;

            let mut let_go = here.connect(&far).await.unwrap();
            let_go.write_all(b"a").await.unwrap();
            let (_, told_let_go) = there.accept().await.unwrap();
            drop(let_go);
            told_let_go.ended().await;

            let mut kept = here.connect(&far).await.unwrap();
            kept.write_all(b"b").await.unwrap();
            let (_, mut told_lost) = there.accept().await.unwrap();
            told_lost.shutdown().await.unwrap();
            here.unlink(&far);
            told_lost.ended().await;
            drop(kept);
        });
    }

    #[test]
    fn a_halo_that_hangs_up_tells_each_peer_it_stopped_and_links_to_none_after() {
        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, vec![seat(far.clone(), 1)]);
            let there = started(&context.child("there"), 2, vec![seat(near.clone(), 1)]);
            let link = dialed(&here, &far, &there).await;
            there.linked(&near).await;
            there.hang_up().await;
            tells_it_stopped(link.closed().await);
            assert!(there.quic.dial(&near, at(&here)).await.is_err());
        });
    }

    fn tells_it_stopped(heard: quinn::ConnectionError) {
        let quinn::ConnectionError::ApplicationClosed(close) = heard else {
            panic!("the peer heard {heard:?} and not that the halo stopped");
        };
        assert_eq!(close.reason, HALO_STOPPED);
    }

    /// Two linked halos, each on a computer of its own, and the first's end of their link. The first computer
    /// runs only while a test has it do something, so what the other sends it meanwhile waits unheard.
    fn linked_from_a_computer_that_stands_still() -> (
        tokio::runtime::Runtime,
        tokio::runtime::Runtime,
        Arc<Links>,
        Arc<Links>,
        quinn::Connection,
    ) {
        let context = runtime::Runner::default().start(|context| async move { context });
        let still = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let other = tokio::runtime::Runtime::new().unwrap();
        let internet = Internet::default();
        let start = |name, seed: u8| {
            let public = std::net::Ipv4Addr::new(203, 0, 113, seed);
            let host = Router::new(Kind::Open, public, &internet);
            Links::start(
                &context.child(name),
                PrivateKey::from_seed(seed.into()),
                Arc::new(Members::default()),
                host.behind(9100).unwrap().into(),
                None,
                Queues::default(),
                crate::reach::Https::shared(),
                None,
                Arc::default(),
            )
            .unwrap()
        };
        let here = still.block_on(async { start("here", 1) });
        let there = other.block_on(async { start("there", 2) });
        for (halo, far) in [(&here, &there), (&there, &here)] {
            halo.members.seat([Seat {
                halo: None,
                ..seat(far.me.clone(), 0)
            }]);
        }
        let link = still.block_on(async {
            let at = "203.0.113.2:9100".parse().unwrap();
            let link = here.quic.dial(&there.me, at).await.unwrap();
            let held = here.connections.open(0);
            let way = Way::Main(None);
            here.carry(&there.me, link.clone(), Side::Dialed, way, held, None);
            there.linked(&here.me).await;
            link.connection
        });
        (still, other, here, there, link)
    }

    #[test]
    fn a_peer_a_halo_still_sends_to_hears_that_it_stopped() {
        use tokio::io::AsyncWriteExt as _;
        let (still, other, here, there, link) = linked_from_a_computer_that_stands_still();
        other.block_on(async {
            let mut sending = there.connect(&here.me).await.unwrap();
            let link = there.known(&here.me).and_then(|peer| peer.live()).unwrap();
            let before = link.stats().udp_tx.bytes;
            sending.write_all(&vec![0; 1 << 20]).await.unwrap();
            let window = link.stats().path.cwnd;
            while link.stats().udp_tx.bytes < before + window / 2 {
                tokio::task::yield_now().await;
            }
            there.hang_up().await;
        });
        tells_it_stopped(still.block_on(link.closed()));
    }

    #[test]
    fn a_peer_that_listens_only_once_the_link_is_forgotten_hears_that_the_halo_stopped() {
        let (still, other, here, there, link) = linked_from_a_computer_that_stands_still();
        other.block_on(async {
            there.hang_up().await;
            there.quic.endpoint().wait_idle().await;
        });
        still.block_on(here.quic.endpoint().wait_idle());
        tells_it_stopped(link.close_reason().unwrap());
    }

    /// Two halos and the first's end of their link, which the second dialed on a runtime that is gone.
    async fn linked_by_a_runtime_gone(
        context: &runtime::Context,
    ) -> (Arc<Links>, Arc<Links>, quinn::Connection) {
        let near = PrivateKey::from_seed(1).public_key();
        let far = PrivateKey::from_seed(2).public_key();
        let here = started(&context.child("here"), 1, vec![seat(far.clone(), 1)]);
        let seats = vec![seat(near.clone(), at(&here).port())];
        let there = started(&context.child("there"), 2, seats);
        let elsewhere = tokio::runtime::Runtime::new().unwrap();
        let dialing = there.clone();
        let dialed = elsewhere.spawn(async move { dialing.connection(&near).await.is_ok() });
        assert!(dialed.await.unwrap());
        here.linked(&far).await;
        let link = here.known(&far).and_then(|peer| peer.live()).unwrap();
        tokio::task::spawn_blocking(move || drop(elsewhere))
            .await
            .unwrap();
        (here, there, link)
    }

    #[test]
    fn a_link_dialed_on_a_runtime_that_is_gone_is_still_served() {
        use tokio::io::AsyncWriteExt as _;

        runtime::Runner::default().start(|context| async move {
            let (here, there, _link) = linked_by_a_runtime_gone(&context).await;
            let peer = there.known(&here.me).unwrap();
            let answers = peer.held()[0].answers.clone();
            assert!(!answers.is_closed(), "its words are still answered");

            let mut opened = here.connect(&there.me).await.unwrap();
            opened.write_all(b"served").await.unwrap();
            let (from, _taken) = there.accept().await.unwrap();
            assert_eq!(from, here.me);
        });
    }

    #[test]
    fn a_link_dialed_on_a_runtime_that_is_gone_is_closed_as_its_halo_hangs_up() {
        runtime::Runner::default().start(|context| async move {
            let (_here, there, link) = linked_by_a_runtime_gone(&context).await;
            let hanging_up = tokio::spawn(async move { there.hang_up().await });
            tells_it_stopped(link.closed().await);
            hanging_up.await.unwrap();
        });
    }

    #[test]
    fn a_halo_that_hangs_up_waits_for_no_peer() {
        let context = runtime::Runner::default().start(|context| async move { context });
        let alone = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        alone.block_on(async {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, vec![seat(far.clone(), 1)]);
            let there = started(&context.child("there"), 2, vec![seat(near.clone(), 1)]);
            dialed(&here, &far, &there).await;
            there.linked(&near).await;
            tokio::time::pause();
            let began = tokio::time::Instant::now();
            there.hang_up().await;
            assert_eq!(began.elapsed(), std::time::Duration::ZERO);
        });
    }

    fn at(links: &Arc<Links>) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], links.udp().unwrap().port()))
    }

    async fn dialed(here: &Arc<Links>, far: &PublicKey, there: &Arc<Links>) -> quinn::Connection {
        let way = Way::Main(here.quic.leaves(at(there)));
        let link = here.quic.dial(far, at(there)).await.unwrap();
        let held = here.connections.open(0);
        here.carry(far, link.clone(), Side::Dialed, way, held, None);
        link.connection
    }

    const ANOTHER: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 2));

    /// The address a test has a computer's packets leave from, and whether it keeps the one before.
    struct Computer(Mutex<(IpAddr, bool)>);

    impl Computer {
        fn started(
            self: &Arc<Self>,
            context: &runtime::Context,
            seed: u64,
            seats: Vec<Seat>,
        ) -> Arc<Links> {
            let members = Arc::new(Members::default());
            members.seat(seats);
            let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let runtime = quinn::default_runtime().unwrap();
            let socket = runtime.wrap_udp_socket(udp).unwrap();
            Links::start(
                context,
                PrivateKey::from_seed(seed),
                members,
                Udp::Abstract(socket, self.clone()),
                None,
                Queues::default(),
                crate::reach::Https::shared(),
                None,
                Arc::default(),
            )
            .unwrap()
        }

        fn sends_from(&self, now: IpAddr, keeps: bool) {
            *self.0.lock().unwrap() = (now, keeps);
        }
    }

    impl Routes for Computer {
        fn leaves(&self, _: IpAddr, toward: SocketAddr) -> Option<IpAddr> {
            toward.is_ipv4().then(|| self.0.lock().unwrap().0)
        }

        fn holds(&self, ip: IpAddr) -> bool {
            let (now, keeps) = *self.0.lock().unwrap();
            keeps || ip == now
        }

        fn held(&self) -> Vec<IpAddr> {
            vec![self.0.lock().unwrap().0]
        }

        fn moves(&self) -> routes::Moves {
            Box::pin(stream::pending())
        }
    }

    async fn on_a_computer(
        context: &runtime::Context,
    ) -> (Arc<Computer>, Arc<Links>, Arc<Links>, PublicKey) {
        let near = PrivateKey::from_seed(1).public_key();
        let far = PrivateKey::from_seed(2).public_key();
        let here = IpAddr::from([127, 0, 0, 1]);
        let computer = Arc::new(Computer(Mutex::new((here, true))));
        let here = computer.started(&context.child("here"), 1, vec![seat(far.clone(), 1)]);
        let there = started(&context.child("there"), 2, vec![seat(near, 1)]);
        (computer, here, there, far)
    }

    #[test]
    fn a_link_whose_far_end_followed_this_computer_to_another_address_goes_on() {
        runtime::Runner::default().start(|context| async move {
            for keeps in [true, false] {
                let context = context.child("one").with_attribute("keeps", keeps);
                let (computer, here, there, far) = on_a_computer(&context).await;
                let link = dialed(&here, &far, &there).await;
                let peer = here.known(&far).unwrap();
                computer.sends_from(ANOTHER, keeps);
                here.rerouted();
                followed(Arc::downgrade(&here), far, link.clone()).await;
                assert!(peer.direct(), "it answers, so nothing else is looked for");
                assert_eq!(peer.held()[0].near, Some(ANOTHER));
                assert!(link.close_reason().is_none());
            }
        });
    }

    #[test]
    fn another_link_ends_only_one_this_computer_has_no_address_left_for() {
        runtime::Runner::default().start(|context| async move {
            for keeps in [true, false] {
                let context = context.child("one").with_attribute("keeps", keeps);
                let (computer, here, there, far) = on_a_computer(&context).await;
                let was = dialed(&here, &far, &there).await;
                let peer = here.known(&far).unwrap();
                computer.sends_from(ANOTHER, keeps);
                assert_eq!(peer.left(|link| here.went(link)).len(), 1);
                assert!(!peer.direct(), "another is looked for at once");
                let other = dialed(&here, &far, &there).await;
                assert!(peer.direct());
                peer.held_there(other.stable_id());
                assert_eq!(was.close_reason().is_none(), keeps);
            }
        });
    }

    /// A link nothing answers over any more, and the halo it led to, whose packets come from elsewhere now.
    async fn dead(
        context: &runtime::Context,
        here: &Arc<Links>,
        far: &PublicKey,
    ) -> (quinn::Connection, Arc<Links>) {
        let gone = started(&context.child("gone"), 2, vec![seat(here.me.clone(), 1)]);
        let link = dialed(here, far, &gone).await;
        answers(&link).await.unwrap();
        let elsewhere = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        gone.quic.endpoint().rebind(elsewhere).unwrap();
        (link, gone)
    }

    async fn linked_over(
        path: Path,
        here: &Arc<Links>,
        far: &PublicKey,
        there: &Arc<Links>,
    ) -> quinn::Connection {
        if path == Path::Direct {
            return dialed(here, far, there).await;
        }
        let link = here.quic.dial(far, at(there)).await.unwrap();
        let pipe = Way::Piped(Piped {
            endpoint: here.quic.endpoint().clone(),
            session: piped(Box::pin(futures::stream::pending())),
            path,
            from: None,
        });
        let held = here.connections.open(0);
        here.carry(far, link.clone(), Side::Dialed, pipe, held, None);
        link.connection
    }

    #[test]
    fn a_link_whose_far_end_stays_silent_ends_once_another_answers_whichever_came_first() {
        runtime::Runner::default().start(|context| async move {
            let cases = [
                (Path::Direct, true, false),
                (Path::Direct, false, false),
                (Path::Relayed, false, false),
                (Path::Direct, true, true),
            ];
            for (case, (path, before, full)) in cases.into_iter().enumerate() {
                let context = context.child("one").with_attribute("case", case);
                let far = PrivateKey::from_seed(2).public_key();
                let here = started(&context.child("here"), 1, vec![seat(far.clone(), 1)]);
                let (silent, _gone) = dead(&context, &here, &far).await;
                let back = started(&context.child("back"), 2, vec![seat(here.me.clone(), 1)]);
                if full {
                    let mut file = silent.open_uni().await.unwrap();
                    tokio::spawn(async move {
                        let _ = file.write_all(&vec![0; 1 << 20]).await;
                    });
                }
                let first = match before {
                    true => Some(linked_over(path, &here, &far, &back).await),
                    false => None,
                };
                let asked = silent.clone();
                tokio::spawn(async move { answers(&asked).await });
                let other = match first {
                    Some(other) => other,
                    None => {
                        here.strayed(&far).await;
                        linked_over(path, &here, &far, &back).await
                    }
                };
                let ended = silent.closed().await;
                assert_eq!(ended, quinn::ConnectionError::LocallyClosed, "case {case}");
                while here.links_ended() == 0 {
                    tokio::task::yield_now().await;
                }
                let gone = (here.links_ended(), here.links_broken());
                assert_eq!(gone, (1, 1), "case {case}");
                assert!(other.close_reason().is_none(), "case {case}");
            }
        });
    }

    /// A halo that takes a link and never says a word over it.
    fn mute(seed: u64, members: Members) -> (Quic, SocketAddr) {
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let quic = Quic::bind(udp, &PrivateKey::from_seed(seed), Arc::new(members)).unwrap();
        let at = quic.local().unwrap();
        (quic, at)
    }

    async fn taken(quic: &Quic) -> quic::Wire {
        let coming = quic.main_socket().accept().await.unwrap();
        coming.taken().await.unwrap()
    }

    #[test]
    fn a_dial_is_let_go_before_a_word_goes_over_it_where_a_silent_link_answers_after_all() {
        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, vec![seat(far.clone(), 1)]);
            let there = started(&context.child("there"), 2, vec![seat(near, 1)]);
            let link = here.quic.dial(&far, at(&there)).await.unwrap().connection;
            let lagged = quic::Wire {
                connection: link.clone(),
                silent: watch::channel(true).1,
            };
            let way = Way::Main(here.quic.leaves(at(&there)));
            let held = here.connections.open(0);
            here.carry(&far, lagged, Side::Dialed, way, held, None);
            let (mute, mute_at) = mute(2, Members::default());
            let dialed = here.spoken_to(&here.quic, &far, mute_at, Path::Direct);
            let (dialed, taken) = futures::join!(dialed, taken(&mute));
            assert!(dialed.unwrap().is_none());
            assert!(link.close_reason().is_none());
            let word = taken.accept_uni().await;
            assert!(word.is_err(), "a word went over it");
        });
    }

    #[test]
    fn a_link_that_only_answers_was_not_asked_anything() {
        runtime::Runner::default().start(|_| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let members = Members::default();
            members.link(&me);
            let (here, here_at) = mute(1, Members::default());
            let (there, _) = mute(2, members);
            let (dialed, taken) = futures::join!(there.dial(&me, here_at), taken(&here));
            let (dialed, before) = (dialed.unwrap(), taken.stats());
            answers(&dialed).await.unwrap();
            let after = taken.stats();
            assert!(after.udp_tx.datagrams > before.udp_tx.datagrams);
            assert_eq!(asked(&taken), before.frame_tx.stream);
        });
    }

    #[test]
    fn a_link_counts_again_with_its_streams_once_a_far_end_that_fell_silent_answers() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let (still, other, here, there, _) = linked_from_a_computer_that_stands_still();
        let (link, mut sending) = other.block_on(async {
            let mut sending = there.connect(&here.me).await.unwrap();
            sending.write_all(b"before ").await.unwrap();
            there.strayed(&here.me).await;
            let link = there.known(&here.me).and_then(|peer| peer.live());
            (
                link.expect("it ended before anything else was looked for"),
                sending,
            )
        });
        still.block_on(async {
            there.direct(&here.me).await;
            sending.write_all(b"after").await.unwrap();
            sending.shutdown().await.unwrap();
            let (_, mut taken) = here.accept().await.unwrap();
            let mut heard = Vec::new();
            taken.read_to_end(&mut heard).await.unwrap();
            assert_eq!(heard, b"before after");
        });
        assert!(link.close_reason().is_none());
    }

    #[test]
    fn as_the_routes_change_each_link_is_asked_though_they_say_what_they_said() {
        runtime::Runner::default().start(|context| async move {
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, vec![seat(far.clone(), 1)]);
            let (link, _gone) = dead(&context, &here, &far).await;
            let asked = || link.stats().frame_tx.stream;
            let before = asked();
            here.rerouted();
            here.strayed(&far).await;
            assert!(link.close_reason().is_none(), "its end alone told of it");
            assert!(asked() > before, "it was left to a keep-alive");
        });
    }

    #[test]
    fn as_a_far_end_falls_silent_the_coordinators_are_asked_whether_they_still_answer() {
        runtime::Runner::default().start(|context| async move {
            let (_coordinator, key, meeting) = coordinated(&context);
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, vec![seat(far.clone(), 1)]);
            meeting(&here);
            here.linked(&key).await;
            let coordinator = here.known(&key).and_then(|peer| peer.live()).unwrap();
            answers(&coordinator).await.unwrap();
            let asked = || coordinator.stats().frame_tx.stream;
            let before = asked();
            let (silent, _gone) = dead(&context, &here, &far).await;
            let link = silent.clone();
            tokio::spawn(async move { answers(&link).await });
            let heard = async {
                while asked() == before {
                    tokio::task::yield_now().await;
                }
            };
            let ended = silent.closed();
            futures::pin_mut!(heard, ended);
            let first = futures::future::select(heard, ended).await;
            assert!(
                matches!(first, Either::Left(_)),
                "it ended, and nobody was asked"
            );
        });
    }

    #[test]
    fn a_link_left_behind_ends_only_once_the_far_end_says_it_holds_the_new_one() {
        runtime::Runner::default().start(|context| async move {
            let (computer, here, there, far) = on_a_computer(&context).await;
            let was = dialed(&here, &far, &there).await;
            let peer = here.known(&far).unwrap();
            computer.sends_from(ANOTHER, false);
            assert_eq!(peer.left(|link| here.went(link)).len(), 1);
            computer.sends_from(at(&here).ip(), true);
            let newer = there.quic.dial(&here.me, at(&here)).await.unwrap();
            let mut word = begun(&newer).await.unwrap();
            let lanes = vec![("ducktape/crosspond".to_owned(), 5)];
            control::write(&mut word, &Said::Lanes { lanes })
                .await
                .unwrap();
            let mut told = here.told_lanes(&far);
            let named = |lanes: &Option<HashMap<String, LaneId>>| {
                lanes.as_ref().is_some_and(|lanes| !lanes.is_empty())
            };
            told.wait_for(named).await.unwrap();
            assert!(was.close_reason().is_none(), "it speaks before it holds");
            let addr = "192.0.2.1:9100".to_owned();
            control::write(&mut word, &Said::Seen { addr })
                .await
                .unwrap();
            was.closed().await;
        });
    }

    #[test]
    fn a_link_that_came_up_before_this_computer_moved_is_left_behind_as_it_counts() {
        runtime::Runner::default().start(|context| async move {
            let (computer, here, there, far) = on_a_computer(&context).await;
            let there_at = at(&there);
            let way = Way::Main(here.quic.leaves(there_at));
            let link = here.quic.dial(&far, there_at).await.unwrap();
            let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            there.quic.endpoint().rebind(silent).unwrap();
            computer.sends_from(ANOTHER, false);
            let held = here.connections.open(0);
            here.carry(&far, link, Side::Dialed, way, held, None);
            let peer = here.known(&far).unwrap();
            assert!(!peer.direct(), "another is looked for at once");
            assert_eq!(peer.held()[0].left, Some(super::Left::Near));
        });
    }

    #[test]
    fn a_link_the_far_end_dialed_stays_while_this_computer_has_the_address_it_came_to() {
        runtime::Runner::default().start(|context| async move {
            let (computer, here, there, far) = on_a_computer(&context).await;
            dialed(&there, &here.me, &here).await;
            here.direct(&far).await;
            let peer = here.known(&far).unwrap();
            computer.sends_from(ANOTHER, true);
            assert!(peer.left(|link| here.went(link)).is_empty());
            assert!(peer.direct());
            computer.sends_from(ANOTHER, false);
            assert_eq!(peer.left(|link| here.went(link)).len(), 1);
            assert_eq!(peer.held()[0].left, Some(super::Left::Near));
        });
    }

    async fn doubly_linked(
        context: &runtime::Context,
    ) -> (Arc<Links>, Arc<Links>, PublicKey, quinn::Connection) {
        let near = PrivateKey::from_seed(1).public_key();
        let far = PrivateKey::from_seed(2).public_key();
        let here = started(
            &context.child("here"),
            1,
            vec![seat(near.clone(), 1), seat(far.clone(), 1)],
        );
        let there = started(&context.child("there"), 2, vec![seat(near, 1)]);
        for _ in 0..2 {
            dialed(&here, &far, &there).await;
        }
        let later = here.known(&far).unwrap().live().unwrap();
        (here, there, far, later)
    }

    #[test]
    fn a_lane_asked_for_over_a_link_that_ends_is_heard_of_over_the_one_that_remains() {
        runtime::Runner::default().start(|context| async move {
            let (here, there, far, later) = doubly_linked(&context).await;
            let asked = here.lane_of(&far, "ducktape/crosspond");
            futures::pin_mut!(asked);
            assert!(futures::poll!(asked.as_mut()).is_pending());
            later.close(0u32.into(), b"");
            assert!(
                futures::poll!(asked.as_mut()).is_pending(),
                "a key another link holds is not unreachable"
            );
            there.served(vec![("ducktape/crosspond".to_owned(), 5)]);
            assert_eq!(asked.await.unwrap(), 5);
        });
    }

    #[test]
    fn a_lane_asked_for_is_unreachable_once_no_link_holds_its_key() {
        runtime::Runner::default().start(|context| async move {
            let (here, _there, far, later) = doubly_linked(&context).await;
            let asked = here.lane_of(&far, "ducktape/crosspond");
            futures::pin_mut!(asked);
            assert!(futures::poll!(asked.as_mut()).is_pending());
            later.close(0u32.into(), b"");
            here.unlink(&far);
            assert!(matches!(asked.await, Err(Error::Unreachable(_))));
        });
    }

    async fn called_by(
        here: &Arc<Links>,
        there: &Arc<Links>,
    ) -> (quinn::Connection, quinn::Connection) {
        let near = PrivateKey::from_seed(1).public_key();
        let far = PrivateKey::from_seed(2).public_key();
        let dialed = there.quic.dial(&near, at(here)).await.unwrap();
        answers(&dialed).await.unwrap();
        here.linked(&far).await;
        let taken = here.known(&far).unwrap().live().unwrap();
        (dialed.connection, taken)
    }

    #[test]
    fn a_link_counts_where_it_was_taken_only_once_the_end_that_dialed_it_keeps_it() {
        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let seats = vec![seat(near.clone(), 1), seat(far.clone(), 1)];
            let here = started(&context.child("here"), 1, seats);
            let there = started(&context.child("there"), 2, vec![seat(near.clone(), 1)]);
            let let_go = there.quic.dial(&near, at(&here)).await.unwrap();
            let word = let_go.accept_uni().await.unwrap();
            assert!(here.connected().is_empty(), "nobody keeps it yet");
            drop((let_go, word));
            dialed(&there, &near, &here).await;
            here.linked(&far).await;
            assert_eq!(here.connected()[0].ended, 0, "the one let go never counted");
        });
    }

    #[test]
    fn a_lane_asked_for_over_a_dial_that_was_let_go_is_heard_of_over_the_next_link_that_lands() {
        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let unanswered = silent.local_addr().unwrap().port();
            let seats = vec![seat(near.clone(), 1), seat(far.clone(), unanswered)];
            let here = started(&context.child("here"), 1, seats);
            let there = started(&context.child("there"), 2, vec![seat(near, 1)]);
            let (dialed, taken) = called_by(&here, &there).await;
            let asked = here.lane_of(&far, "ducktape/crosspond");
            futures::pin_mut!(asked);
            assert!(futures::poll!(asked.as_mut()).is_pending());
            drop(dialed);
            taken.closed().await;
            assert!(
                futures::poll!(asked.as_mut()).is_pending(),
                "a dial is let go because another link stands"
            );
            let landed = here.quic.dial(&far, at(&there)).await.unwrap();
            let held = here.connections.open(0);
            let way = Way::Main(here.quic.leaves(at(&there)));
            here.carry(&far, landed, Side::Dialed, way, held, None);
            there.served(vec![("ducktape/crosspond".to_owned(), 5)]);
            assert_eq!(asked.await.unwrap(), 5);
        });
    }

    #[test]
    fn a_lane_asked_for_over_a_dial_that_was_let_go_is_heard_of_at_an_address_told_meanwhile() {
        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let unanswered = silent.local_addr().unwrap().port();
            let seats = vec![seat(near.clone(), 1), seat(far.clone(), unanswered)];
            let here = started(&context.child("here"), 1, seats);
            let there = started(&context.child("there"), 2, vec![seat(near, 1)]);
            let (dialed, _taken) = called_by(&here, &there).await;
            there.served(vec![("ducktape/crosspond".to_owned(), 5)]);
            let telling = async {
                drop(dialed);
                silent.recv_from(&mut [0u8; 1]).await.unwrap();
                assert!(here.peer(&far).told(vec![at(&there)]));
                Ok(())
            };
            let asked = here.lane_of(&far, "ducktape/crosspond");
            let (id, ()) = futures::future::try_join(asked, telling).await.unwrap();
            assert_eq!(id, 5);
        });
    }

    #[test]
    fn a_lane_asked_for_over_a_link_its_far_end_refused_is_unreachable_at_once() {
        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let seats = vec![seat(near.clone(), 1), seat(far.clone(), 1)];
            let here = started(&context.child("here"), 1, seats);
            let there = started(&context.child("there"), 2, vec![seat(near, 1)]);
            let (dialed, taken) = called_by(&here, &there).await;
            let asked = here.lane_of(&far, "ducktape/crosspond");
            futures::pin_mut!(asked);
            assert!(futures::poll!(asked.as_mut()).is_pending());
            dialed.close(0u32.into(), b"unadmitted");
            taken.closed().await;
            let answered = futures::poll!(asked.as_mut());
            assert!(matches!(answered, Poll::Ready(Err(Error::Unreachable(_)))));
        });
    }

    #[test]
    fn a_stream_that_waits_on_a_link_that_ends_is_opened_on_the_one_that_remains() {
        runtime::Runner::default().start(|context| async move {
            let (here, _there, far, later) = doubly_linked(&context).await;
            let mut held = Vec::new();
            for _ in 0..quic::STREAMS_A_LINK_STARTS_WITH {
                held.push(later.open_bi().await.unwrap());
            }
            let opening = here.connect(&far);
            futures::pin_mut!(opening);
            assert!(futures::poll!(opening.as_mut()).is_pending());
            later.close(0u32.into(), b"");
            let opened = opening.await.unwrap();
            assert_ne!(opened.link.stable_id(), later.stable_id());
        });
    }

    #[test]
    fn a_stream_whose_link_ends_before_it_is_taken_is_asked_for_over_the_one_that_remains() {
        runtime::Runner::default().start(|context| async move {
            use tokio::io::AsyncWriteExt as _;
            let (here, there, far, later) = doubly_linked(&context).await;
            let plane = crate::Plane::new(
                Arc::new(here.clone()),
                here.members.clone(),
                crate::Pacer::unlimited(),
            );
            plane.lanes(vec![crate::Lane {
                name: "asked".into(),
                id: 9,
                cap: crate::Class::Member,
                enabled: true,
                pinned: false,
                since: 0,
            }]);
            let answering = async {
                let (_, _unanswered) = there.accept().await.unwrap();
                later.close(0u32.into(), b"");
                let (_, mut asked) = there.accept().await.unwrap();
                asked.write_u8(0).await.unwrap();
                Ok(asked)
            };
            let opening = plane.open("asked", &far, crate::Class::Member, b"hi");
            let taken = futures::future::try_join(opening, answering).await;
            assert!(taken.is_ok(), "{:?}", taken.err());
        });
    }

    #[test]
    fn a_dial_that_hears_of_another_address_goes_on_there() {
        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let there = started(&context.child("there"), 2, vec![seat(near.clone(), 1)]);
            let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let unanswered = silent.local_addr().unwrap().port();
            let here = started(
                &context.child("here"),
                1,
                vec![seat(near, 1), seat(far.clone(), unanswered)],
            );
            let telling = async {
                silent.recv_from(&mut [0u8; 1]).await.unwrap();
                assert!(here.peer(&far).told(vec![at(&there)]));
                Ok(())
            };
            let opened = futures::future::try_join(here.connect(&far), telling).await;
            assert!(opened.is_ok(), "{:?}", opened.err());
        });
    }

    /// Ends once `node` has a link to `key` other than `first`, which it holds until then: quinn's `stable_id`
    /// is where a link lies in memory, and the next link may lie there once the first is freed.
    async fn linked_anew(node: &Links, key: &PublicKey, first: quinn::Connection) {
        let another = |link: quinn::Connection| link.stable_id() != first.stable_id();
        node.reached(key, |peer| peer.live().is_some_and(another))
            .await;
    }

    #[test]
    fn a_peers_link_that_drops_is_dialed_again() {
        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, vec![seat(near.clone(), 1)]);
            let there = started(&context.child("there"), 2, vec![seat(far.clone(), 1)]);
            let there_at = there.udp().unwrap().port();
            let holder = here.members.holder();
            here.peered(here.members.peer(holder, [seat(far.clone(), there_at)]));
            here.linked(&far).await;
            let first = here.known(&far).unwrap().live().unwrap();
            there.linked(&near).await;
            there.unlink(&near);
            linked_anew(&here, &far, first).await;
            let mut changed = here.known(&far).unwrap().changed.subscribe();
            here.unpeered(here.members.let_go(holder));
            while here.known(&far).is_some() {
                if changed.changed().await.is_err() {
                    break;
                }
            }
            assert!(here.known(&far).is_none() && !here.members.dialable(&far));
        });
    }

    #[test]
    fn of_two_connections_between_a_pair_both_ends_prefer_the_one_the_lower_key_dialed() {
        let one = PrivateKey::from_seed(1).public_key();
        let two = PrivateKey::from_seed(2).public_key();
        let (low, high) = if one < two { (one, two) } else { (two, one) };
        assert!(preferred(&low, &high, Side::Dialed));
        assert!(preferred(&high, &low, Side::Accepted));
        assert!(!preferred(&high, &low, Side::Dialed));
        assert!(!preferred(&low, &high, Side::Accepted));
    }

    #[test]
    fn an_introduction_is_said_while_held_and_not_once_its_member_is_forgotten() {
        let to = PrivateKey::from_seed(3).public_key();
        let mine: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
        let mut outbox = Outbox::default();
        let asked = Introduction {
            place: mine.clone().into(),
            reply: true,
            proof: None,
        };
        assert!(outbox.ask(&to, &asked, true));
        assert_eq!(outbox.said().len(), 1);
        assert_eq!(outbox.said(), outbox.said());
        outbox.forget(&to);
        assert!(outbox.said().is_empty());
    }

    #[test]
    fn a_members_newest_addresses_replace_what_it_told_before() {
        let peer = Peer::default();
        let first: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
        let second: Vec<SocketAddr> = vec!["198.51.100.2:9100".parse().unwrap()];
        assert!(peer.told(first));
        assert!(peer.told(second.clone()));
        assert_eq!(peer.told.borrow().said, second);
    }

    #[test]
    fn a_node_is_reached_where_its_direct_links_see_it_and_nowhere_on_an_ip_seen_at_two_ports() {
        let guessed: SocketAddr = "203.0.113.7:9100".parse().unwrap();
        let seen: SocketAddr = "203.0.113.7:40000".parse().unwrap();
        let other: SocketAddr = "203.0.113.7:40001".parse().unwrap();
        let mut seeing = Seeing {
            guessed: Some(guessed),
            ..Seeing::default()
        };
        assert_eq!(seeing.reached(), [guessed]);
        seeing.saw(1, seen);
        seeing.saw(2, seen);
        assert_eq!(seeing.reached(), [seen]);
        seeing.saw(3, other);
        assert!(seeing.reached().is_empty());
        seeing.closed(3);
        assert_eq!(seeing.reached(), [seen]);
        seeing.closed(1);
        assert_eq!(
            seeing.reached(),
            [seen],
            "one of the two links still sees it"
        );
        seeing.closed(2);
        assert_eq!(seeing.reached(), [guessed]);
    }

    #[test]
    fn an_address_seen_from_inside_a_private_network_is_not_where_a_node_is_reached() {
        for inside in [
            "192.168.1.7",
            "10.0.0.1",
            "100.64.0.1",
            "169.254.1.1",
            "fd00::1",
            "fe80::1",
        ] {
            assert!(!public(inside.parse().unwrap()), "{inside}");
        }
        assert!(public("203.0.113.7".parse().unwrap()));
        assert!(public("2001:db8::1".parse().unwrap()));
    }

    #[test]
    fn a_key_this_node_does_not_keep_is_dialed_only_where_its_relayed_link_came_from() {
        let from: IpAddr = "203.0.113.7".parse().unwrap();
        let told: SocketAddr = "203.0.113.7:9100".parse().unwrap();
        let elsewhere: SocketAddr = "198.51.100.9:9100".parse().unwrap();
        assert!(vouched(false, Some(from), &told));
        assert!(!vouched(false, Some(from), &elsewhere));
        assert!(!vouched(false, None, &told));
        assert!(vouched(true, None, &elsewhere));
    }

    #[test]
    fn a_coordinators_introduction_of_a_key_that_linked_in_is_dialed_and_a_members_is_not() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let member = PrivateKey::from_seed(2).public_key();
            let coordinator = PrivateKey::from_seed(3).public_key();
            let stranger = PrivateKey::from_seed(4).public_key();
            let node = started(
                &context.child("node"),
                1,
                vec![seat(me.clone(), 1), seat(member.clone(), 1)],
            );
            node.members.coordinate([seat(coordinator.clone(), 1)]);
            assert!(node.members.link(&stranger));
            let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            let introduced = Said::Introduced {
                from: stranger.as_ref().to_vec(),
                addrs: control::written(&at),
                reply: false,
            };
            say(&node, &member, introduced.clone());
            assert!(
                targets(&node, &stranger).await.is_empty(),
                "a member vouches only for a key this node keeps"
            );
            say(&node, &coordinator, introduced);
            assert_eq!(
                targets(&node, &stranger).await,
                at,
                "a coordinator vouches for a key that linked in"
            );
            let far = PrivateKey::from_seed(5).public_key();
            node.members.seat([
                seat(me.clone(), 1),
                seat(member.clone(), 1),
                seat(far.clone(), 1),
            ]);
            let seen: SocketAddr = "198.51.100.9:9100".parse().unwrap();
            let about = |addrs: &[SocketAddr]| Said::Introduced {
                from: far.as_ref().to_vec(),
                addrs: control::written(addrs),
                reply: false,
            };
            say(&node, &coordinator, about(&[seen]));
            say(&node, &member, about(&at));
            say(&node, &member, about(&[]));
            let targets = targets(&node, &far).await;
            assert!(
                targets.contains(&seen) && !targets.contains(&at[0]),
                "a member's take-back leaves the address a coordinator saw"
            );
        });
    }

    #[test]
    fn an_ask_that_came_through_is_not_held_for_a_key_known_by_its_call_alone() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let coordinator = PrivateKey::from_seed(3).public_key();
            let phone_key = PrivateKey::from_seed(4).public_key();
            let node = started(&context.child("node"), 1, vec![seat(me.clone(), 1)]);
            let phone = started(&context.child("phone"), 4, vec![seat(me.clone(), 1)]);
            dialed(&phone, &me, &node).await;
            node.direct(&phone_key).await;
            let peer = node.known(&phone_key).unwrap();
            let from = vec![phone.udp().unwrap()];
            node.take(
                node.peers(),
                &coordinator,
                phone_key.clone(),
                from.into(),
                false,
            );
            assert!(peer.told.borrow().introduced.is_empty());
            let elsewhere: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            node.take(
                node.peers(),
                &coordinator,
                phone_key.clone(),
                elsewhere.into(),
                false,
            );
            assert!(!peer.told.borrow().introduced.is_empty());
            let back = vec![phone.udp().unwrap()];
            node.take(node.peers(), &coordinator, phone_key, back.into(), false);
            assert!(peer.told.borrow().introduced.is_empty());
        });
    }

    #[test]
    fn a_coordinator_passes_an_ask_on_at_the_address_it_saw_the_asker_at() {
        runtime::Runner::default().start(|context| async move {
            let coordinating = PrivateKey::from_seed(9);
            let key = coordinating.public_key();
            let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let coordinator = Links::coordinate(
                &context.child("coordinator"),
                coordinating,
                udp.into(),
                1,
                crate::reach::Https::shared(),
                Box::new(|_| {}),
            )
            .unwrap();
            let port = coordinator.udp().unwrap().port();
            let meeting = |node: &Arc<Links>| {
                let changed = node.members.coordinate([seat(key.clone(), port)]);
                node.seated(changed);
            };
            let asking = PrivateKey::from_seed(1).public_key();
            let asked = PrivateKey::from_seed(2).public_key();
            let asker = started(&context.child("asker"), 1, Vec::new());
            meeting(&asker);
            let later = started(&context.child("asked"), 2, Vec::new());
            meeting(&later);
            coordinator.linked(&asking).await;
            coordinator.linked(&asked).await;
            let inside: SocketAddr = "192.168.75.20:9100".parse().unwrap();
            let web = Some("wss://asker.example:443".to_owned());
            let written = Place {
                udp: vec!["203.0.113.7:9100".parse().unwrap(), inside],
                web: web.clone(),
            };
            say(
                &coordinator,
                &asking,
                Said::Introduce {
                    to: asked.as_ref().to_vec(),
                    addrs: written.written(),
                    reply: true,
                },
            );
            let carried = coordinator.peer(&asked);
            let mut posted = carried.posted.subscribe();
            while carried.said().is_empty() {
                posted.changed().await.unwrap();
            }
            let seen = Place {
                udp: vec![asker.udp().unwrap(), inside],
                web,
            };
            let passed = Said::Introduced {
                from: asking.as_ref().to_vec(),
                addrs: seen.written(),
                reply: true,
            };
            let said = || Spoken::default().fresh(carried.said());
            assert_eq!(said(), [passed]);
            say(
                &coordinator,
                &asking,
                Said::IntroduceProven {
                    to: asked.as_ref().to_vec(),
                    addrs: written.written(),
                    reply: true,
                    proof: b"proof".to_vec(),
                },
            );
            let proven = Said::IntroducedProven {
                from: asking.as_ref().to_vec(),
                addrs: seen.written(),
                reply: true,
                proof: b"proof".to_vec(),
            };
            assert_eq!(
                said(),
                [proven],
                "the asker's proof rides on with its introduction"
            );
        });
    }

    #[test]
    fn an_inside_address_is_dialed_only_where_its_node_is_seen_at_this_nodes_outside_ip() {
        let at = |text: &str| -> SocketAddr { text.parse().unwrap() };
        let outside: [IpAddr; 2] = [
            "198.51.100.4".parse().unwrap(),
            "198.51.100.4".parse().unwrap(),
        ];
        let home = vec![at("198.51.100.4:54859"), at("192.168.75.20:9100")];
        assert_eq!(
            beside(&outside, home.clone()),
            home,
            "behind one NAT, whatever port each link left at"
        );
        let away = vec![at("203.0.113.7:9002"), at("192.168.75.20:9100")];
        assert_eq!(beside(&outside, away), vec![at("203.0.113.7:9002")]);
        let unseen = vec![at("203.0.113.7:9002"), at("192.168.75.20:9100")];
        assert_eq!(beside(&[], unseen), vec![at("203.0.113.7:9002")]);
        let seen_inside = vec![at("10.42.0.7:9100")];
        assert_eq!(
            beside(&[], seen_inside.clone()),
            seen_inside,
            "a coordinator that saw a private address vouches for it"
        );
    }

    #[test]
    fn a_coordinator_passes_on_one_other_port_there_one_ipv6_address_and_what_is_inside() {
        let at = |text: &str| -> SocketAddr { text.parse().unwrap() };
        let seen = at("203.0.113.7:9002");
        let door = at("203.0.113.7:50060");
        let own = at("[2001:db8::7]:50060");
        let inside = at("192.168.0.4:9100");
        let named = vec![
            seen,
            door,
            at("203.0.113.7:1111"),
            at("198.51.100.9:53"),
            own,
            at("[2001:db8::8]:50060"),
            inside,
        ];
        assert_eq!(passed_on(seen, named), [seen, door, own, inside]);
        assert_eq!(passed_on(seen, Vec::new()), [seen]);
    }

    #[test]
    fn a_key_nobody_vouched_for_is_dialed_only_where_it_was_seen_or_inside() {
        let at = |text: &str| -> SocketAddr { text.parse().unwrap() };
        let [seen, door] = ["203.0.113.7:9002", "203.0.113.7:50060"].map(at);
        let inside = at("192.168.0.4:9100");
        let named = vec![seen, door, at("[2001:db8::7]:50060"), inside];
        assert_eq!(where_seen(named), [seen, door, inside]);
    }

    #[test]
    fn a_node_no_path_opens_to_is_reached_at_the_web_address_it_tells_as_it_is_introduced() {
        runtime::Runner::default().start(|context| async move {
            let (coordinator, _, meeting) = coordinated(&context);
            let [asking, asked] = [1, 2].map(|seed| PrivateKey::from_seed(seed).public_key());
            let seats = vec![proxied(2, "wss://asked.example"), unaddressed(&asking)];
            let (relay, _relays) = mpsc::unbounded_channel();
            let relays = Arc::new(Relay(relay));
            let there = reaching(&context.child("asked"), 2, Vec::new(), relays);
            there.seated(there.members.seat(seats));
            let (_passing, passes) = watch::channel(true);
            let reach = Arc::new(Waiting {
                there: there.clone(),
                passes,
                open: Mutex::default(),
            });
            let asker = reaching(&context.child("asker"), 1, Vec::new(), reach);
            let holder = asker.members.holder();
            asker.peered(asker.members.peer(holder, [unaddressed(&asked)]));
            meeting(&asker);
            coordinator.linked(&asking).await;
            meeting(&there);
            assert_eq!(asker.sought(&asked).await, Ok(()));
            assert_eq!(asker.path(&asked), Some(Path::Relayed));
        });
    }

    #[test]
    fn a_node_introduced_at_its_web_address_alone_keeps_the_link_it_has() {
        runtime::Runner::default().start(|context| async move {
            let [near, far, coordinator] =
                [1, 2, 9].map(|seed| PrivateKey::from_seed(seed).public_key());
            let there = started(&context.child("there"), 2, vec![seat(near, 1)]);
            let seats = vec![seat(far.clone(), there.udp().unwrap().port())];
            let here = started(&context.child("here"), 1, seats);
            let peer = here.peer(&far);
            let mut changed = peer.changed.subscribe();
            let next = here.keep(&far, &mut 0, &mut changed).await;
            assert_eq!((next, peer.stands()), (Next::Wait, true));
            let told = Place {
                udp: Vec::new(),
                web: Some("wss://there.example".to_owned()),
            };
            here.take(here.peers(), &coordinator, far, told, true);
            assert!(peer.stands());
        });
    }

    #[test]
    fn a_web_address_is_called_for_a_key_this_node_keeps_and_never_for_a_stranger() {
        runtime::Runner::default().start(|context| async move {
            let node = started(&context, 1, Vec::new());
            let [coordinator, key] = [3, 4].map(|seed| PrivateKey::from_seed(seed).public_key());
            node.members.coordinate([seat(coordinator.clone(), 1)]);
            assert!(node.members.link(&key));
            let told = Place {
                udp: vec!["203.0.113.7:9100".parse().unwrap()],
                web: Some("wss://told.example".to_owned()),
            };
            node.take(node.peers(), &coordinator, key.clone(), told, false);
            assert_eq!(whereabouts(&node, &key).web_if_kept(), None);
            let holder = node.members.holder();
            node.members.peer(holder, [unaddressed(&key)]);
            assert_eq!(
                whereabouts(&node, &key).web_if_kept(),
                Some("wss://told.example")
            );
            node.members.seat([proxied(4, "wss://seated.example")]);
            assert_eq!(
                whereabouts(&node, &key).web_if_kept(),
                Some("wss://seated.example")
            );
        });
    }

    #[test]
    fn a_door_is_told_where_the_router_opened_it_else_where_a_person_would_have() {
        let at = |text: &str| -> SocketAddr { text.parse().unwrap() };
        let mut seeing = Seeing {
            door: Some(50060),
            own: Some(at("[2001:db8::7]:50060")),
            ..Seeing::default()
        };
        assert_eq!(seeing.mine(), [at("[2001:db8::7]:50060")]);
        seeing.saw(1, at("203.0.113.7:9100"));
        let by_hand = [
            "203.0.113.7:9100",
            "203.0.113.7:50060",
            "[2001:db8::7]:50060",
        ];
        assert_eq!(seeing.mine(), by_hand.map(at));
        seeing.saw(2, at("198.51.100.4:9100"));
        let at_each = [
            "198.51.100.4:9100",
            "203.0.113.7:9100",
            "198.51.100.4:50060",
            "203.0.113.7:50060",
            "[2001:db8::7]:50060",
        ];
        assert_eq!(seeing.mine(), at_each.map(at));
        seeing.closed(2);
        seeing.opened = Some(at("203.0.113.7:40001"));
        let opened = [
            "203.0.113.7:9100",
            "203.0.113.7:40001",
            "[2001:db8::7]:50060",
        ];
        assert_eq!(seeing.mine(), opened.map(at));
        let shut = Seeing {
            door: None,
            opened: None,
            own: None,
            ..seeing
        };
        assert_eq!(shut.mine(), [at("203.0.113.7:9100")]);
    }

    #[test]
    fn an_answer_says_that_this_node_still_asks_until_its_own_ask_came_through() {
        let to = PrivateKey::from_seed(3).public_key();
        let left: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
        let now: Vec<SocketAddr> = vec!["198.51.100.2:9100".parse().unwrap()];
        let asked = Introduction {
            proof: Some(b"invited".to_vec()),
            ..asking(&left, true)
        };
        let mut outbox = Outbox::default();
        assert!(outbox.ask(&to, &asked, true));
        outbox.answer(to.clone(), now.clone().into());
        let still = Introduction {
            place: now.clone().into(),
            ..asked
        };
        assert_eq!(outbox.introduce[&to].introduction, still);
        assert!(outbox.settle(&to));
        outbox.answer(to.clone(), now.clone().into());
        assert_eq!(outbox.introduce[&to].introduction, asking(&now, false));
    }

    #[test]
    fn two_ends_that_both_ask_hear_each_other_once_and_fall_silent() {
        #[derive(Default)]
        struct End {
            outbox: Outbox,
            to_carrier: Spoken,
            passed: Outbox,
            from_carrier: Spoken,
        }

        let keys = [1, 2].map(|seed| PrivateKey::from_seed(seed).public_key());
        let at: [Vec<SocketAddr>; 2] =
            ["203.0.113.7:9100", "198.51.100.2:9100"].map(|at| vec![at.parse().unwrap()]);
        let mut ends = [End::default(), End::default()];
        for (from, to) in [(0, 1), (1, 0)] {
            let asked = asking(&at[from], true);
            assert!(ends[from].outbox.ask(&keys[to], &asked, true));
        }
        let mut round = || {
            let mut heard = Vec::new();
            for (from, to) in [(0, 1), (1, 0)] {
                let end = &mut ends[from];
                for said in end.to_carrier.fresh(end.outbox.said()) {
                    let Said::Introduce { addrs, reply, .. } = said else {
                        panic!("an end says only where it asks from");
                    };
                    let passed = asking(&control::read_addrs(&addrs), reply);
                    ends[to].passed.pass(&keys[from], passed, false);
                }
                let end = &mut ends[to];
                for said in end.from_carrier.fresh(end.passed.said()) {
                    let Said::Introduced { reply, .. } = said else {
                        panic!("a carrier only passes on");
                    };
                    heard.push((to, reply));
                    if reply {
                        end.outbox.answer(keys[from].clone(), at[to].clone().into());
                    }
                }
            }
            heard
        };
        assert_eq!(round(), [(1, true), (0, true)]);
        assert!(round().is_empty(), "a carrier passes on no word twice");
        assert!(round().is_empty(), "nothing is left to say");
    }

    #[test]
    fn an_ask_that_came_through_is_said_again_without_one_and_a_new_one_asks_anew() {
        let to = PrivateKey::from_seed(2).public_key();
        let asked = asking(&["203.0.113.7:9100".parse().unwrap()], true);
        let mut outbox = Outbox::default();
        assert!(outbox.ask(&to, &asked, true));
        assert!(!outbox.ask(&to, &asked, true), "it was asked already");
        assert!(outbox.settle(&to));
        assert!(!outbox.introduce[&to].introduction.reply);
        assert!(!outbox.settle(&to), "nothing is said twice");
        assert!(outbox.ask(&to, &asked, true), "the link it brought is gone");
        assert!(outbox.introduce[&to].introduction.reply);
    }

    #[test]
    fn an_answer_or_an_ask_made_anew_is_said_though_the_last_one_read_the_same() {
        let key = PrivateKey::from_seed(2).public_key();
        let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
        let mut outbox = Outbox::default();
        let mut link = Spoken::default();
        let mut fresh = |outbox: &Outbox| link.fresh(outbox.said()).len();
        outbox.answer(key.clone(), at.clone().into());
        assert_eq!(fresh(&outbox), 1);
        outbox.forget(&key);
        outbox.answer(key.clone(), at.clone().into());
        assert_eq!(fresh(&outbox), 1, "a key forgotten asked again at once");
        outbox.pass(&key, asking(&at, true), true);
        assert_eq!(fresh(&outbox), 1);
        outbox.pass(&key, asking(&at, true), false);
        assert_eq!(fresh(&outbox), 0, "the ask that was passed on already");
        outbox.pass(&key, asking(&at, true), true);
        assert_eq!(fresh(&outbox), 1, "an ask over another link");
        outbox.pass(&key, asking(&at, false), false);
        outbox.pass(&key, asking(&at, true), false);
        assert_eq!(fresh(&outbox), 1, "an ask after one that was over");
    }

    #[test]
    fn an_ask_after_one_that_is_over_is_said_behind_the_word_that_ended_it() {
        let to = PrivateKey::from_seed(2).public_key();
        let asked = asking(&["203.0.113.7:9100".parse().unwrap()], true);
        let replies = |link: &mut Spoken, outbox: &Outbox| -> Vec<bool> {
            let said = link.fresh(outbox.said()).into_iter();
            let reply = said.map(|said| matches!(said, Said::Introduce { reply: true, .. }));
            reply.collect()
        };
        let mut outbox = Outbox::default();
        let mut link = Spoken::default();
        outbox.ask(&to, &asked, true);
        assert_eq!(replies(&mut link, &outbox), [true]);
        outbox.settle(&to);
        outbox.ask(&to, &asked, true);
        assert_eq!(replies(&mut link, &outbox), [false, true]);
        outbox.settle(&to);
        assert_eq!(replies(&mut link, &outbox), [false]);
        outbox.ask(&to, &asked, true);
        assert_eq!(replies(&mut link, &outbox), [true]);
        outbox.settle(&to);
        outbox.answer(to.clone(), asked.place.clone());
        outbox.ask(&to, &asked, true);
        assert_eq!(
            replies(&mut link, &outbox),
            [false, true],
            "an answer between the two hides no word that ended an ask"
        );
    }

    #[test]
    fn a_key_that_turned_this_node_down_and_asks_for_it_since_is_told_anew_where_it_is() {
        runtime::Runner::default().start(|context| async move {
            let node = started(&context, 1, Vec::new());
            let coordinator = PrivateKey::from_seed(3).public_key();
            let home = PrivateKey::from_seed(4).public_key();
            holding(&node, &home, vec![seat(coordinator.clone(), 1)]);
            let at: Vec<SocketAddr> = vec!["198.51.100.9:9100".parse().unwrap()];
            node.mine.send_replace(at.clone());
            let carrying = node.peer(&coordinator);
            carrying.ask(&home, &asking(&at, true), true);
            let mut link = Spoken::default();
            assert_eq!(link.fresh(carrying.said()).len(), 1);
            let from = home.as_ref().to_vec();
            say(&node, &coordinator, Said::Declined { from: from.clone() });
            let introduced = Said::Introduced {
                from,
                addrs: vec!["203.0.113.7:9100".to_owned()],
                reply: true,
            };
            say(&node, &coordinator, introduced);
            let ended = Said::Introduce {
                to: home.as_ref().to_vec(),
                addrs: control::written(&at),
                reply: false,
            };
            assert_eq!(
                link.fresh(carrying.said()).first(),
                Some(&ended),
                "the same words again are passed on by no coordinator"
            );
        });
    }

    fn coordinated(context: &runtime::Context) -> (Arc<Links>, PublicKey, impl Fn(&Arc<Links>)) {
        let coordinating = PrivateKey::from_seed(9);
        let key = coordinating.public_key();
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let coordinator = Links::coordinate(
            &context.child("coordinator"),
            coordinating,
            udp.into(),
            1,
            crate::reach::Https::shared(),
            Box::new(|_| {}),
        )
        .unwrap();
        let port = coordinator.udp().unwrap().port();
        let listed = key.clone();
        let meeting = move |node: &Arc<Links>| {
            let changed = node.members.coordinate([seat(listed.clone(), port)]);
            node.seated(changed);
        };
        (coordinator, key, meeting)
    }

    #[test]
    fn a_coordinator_from_before_introducers_is_asked_for_no_network() {
        runtime::Runner::default().start(|context| async move {
            let coordinating = PrivateKey::from_seed(9);
            let key = coordinating.public_key();
            let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let members = Arc::new(Members::default());
            let quic = Quic::before_introducers(udp.into(), &coordinating, members.clone());
            let coordinator = Links::over(
                &context.child("coordinator"),
                coordinating,
                members,
                quic.unwrap(),
                Queues::default(),
                crate::reach::Https::shared(),
                Some(Box::new(|_| {})),
                None,
                Arc::default(),
            );
            let port = coordinator.udp().unwrap().port();
            let node = started(&context.child("node"), 1, Vec::new());
            node.seated(node.members.coordinate([seat(key.clone(), port)]));
            let asking = node.asking(&key).await;
            assert!(matches!(asking, Err(Unasked::Older)));
            coordinator.linked(&node.me).await;
            assert_eq!(coordinator.path(&node.me), Some(Path::Direct));
        });
    }

    #[test]
    fn a_computer_from_before_introducers_meets_at_one_and_is_heard_of_as_older() {
        runtime::Runner::default().start(|context| async move {
            let (heard, mut hearing) = mpsc::unbounded_channel();
            let coordinator = Links::coordinate(
                &context.child("coordinator"),
                PrivateKey::from_seed(9),
                std::net::UdpSocket::bind("127.0.0.1:0").unwrap().into(),
                1,
                crate::reach::Https::shared(),
                Box::new(move |old| {
                    let _ = heard.send(old);
                }),
            )
            .unwrap();
            let at = coordinator.udp().unwrap();
            let newer = started(&context.child("newer"), 1, Vec::new());
            let listed = seat(coordinator.me.clone(), at.port());
            newer.seated(newer.members.coordinate([listed]));
            newer.linked(&coordinator.me).await;
            let computer = PrivateKey::from_seed(2);
            let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let members = Arc::new(Members::default());
            let older = Quic::before_introducers(udp.into(), &computer, members).unwrap();
            let link = older.dial(&coordinator.me, at).await.unwrap();
            let mut stream = begun(&link).await.unwrap();
            coordinator.linked(&computer.public_key()).await;
            assert_eq!(hearing.recv().await, Some(Old::Links));
            let proven = Said::IntroduceProven {
                to: newer.me.as_ref().to_vec(),
                addrs: vec!["198.51.100.2:4433".into()],
                reply: true,
                proof: b"proof".to_vec(),
            };
            control::write(&mut stream, &proven).await.unwrap();
            assert_eq!(hearing.recv().await, Some(Old::Proves));
        });
    }

    #[test]
    fn a_coordinator_passes_each_ask_on_at_the_address_of_the_link_it_came_over() {
        runtime::Runner::default().start(|context| async move {
            let (coordinator, _, meeting) = coordinated(&context);
            let device = PrivateKey::from_seed(1).public_key();
            let one = started(&context.child("one"), 1, Vec::new());
            meeting(&one);
            coordinator.linked(&device).await;
            let other = started(&context.child("other"), 1, Vec::new());
            meeting(&other);
            let held = coordinator.peer(&device);
            let mut linked = held.changed.subscribe();
            while held.paths().len() < 2 {
                linked.changed().await.unwrap();
            }
            let asked = PrivateKey::from_seed(2).public_key();
            let node = started(&context.child("asked"), 2, Vec::new());
            meeting(&node);
            coordinator.linked(&asked).await;
            for asker in [&one, &other] {
                let at = asker.udp().unwrap();
                let link = held
                    .held()
                    .iter()
                    .map(|link| link.connection.clone())
                    .find(|connection| connection.remote_address() == at)
                    .unwrap();
                let ask = Said::Introduce {
                    to: asked.as_ref().to_vec(),
                    addrs: control::written(&[at]),
                    reply: true,
                };
                coordinator.heard(&device, link.stable_id(), ask);
                let passed = Said::Introduced {
                    from: device.as_ref().to_vec(),
                    addrs: control::written(&[at]),
                    reply: true,
                };
                let told = coordinator.peer(&asked).said();
                assert!(told.iter().any(|(_, said)| *said == passed), "{told:?}");
            }
        });
    }

    #[test]
    fn a_coordinator_passes_on_again_what_a_device_opened_again_asks_from_where_it_was() {
        on_a_clock_that_waits(|context| async move {
            let internet = Internet::default();
            let start = |name: &'static str, seed: u64, host: Arc<Host>| {
                Links::start(
                    &context.child(name),
                    PrivateKey::from_seed(seed),
                    Arc::new(Members::default()),
                    host.into(),
                    None,
                    Queues::default(),
                    crate::reach::Https::shared(),
                    None,
                    Arc::default(),
                )
                .unwrap()
            };
            let behind = |kind: Kind, last: u8| {
                let public = std::net::Ipv4Addr::new(203, 0, 113, last);
                Router::new(kind, public, &internet).behind(9100).unwrap()
            };
            let coordinator = Links::coordinate(
                &context.child("coordinator"),
                PrivateKey::from_seed(9),
                behind(Kind::Open, 9).into(),
                1,
                crate::reach::Https::shared(),
                Box::new(|_| {}),
            )
            .unwrap();
            let listed = Seat {
                halo: Some("203.0.113.9:9100".to_owned()),
                ..seat(coordinator.me.clone(), 0)
            };
            let meeting = |node: &Arc<Links>| {
                node.seated(node.members.coordinate([listed.clone()]));
            };
            let node = start("node", 2, behind(Kind::Cone, 2));
            meeting(&node);
            coordinator.linked(&node.me).await;
            let host = behind(Kind::Cone, 1);
            let gone = start("gone", 1, host.clone());
            meeting(&gone);
            coordinator.linked(&gone.me).await;
            let nowhere = std::net::Ipv4Addr::new(203, 0, 113, 7);
            host.moves_behind(&Router::new(Kind::Cone, nowhere, &Internet::default()))
                .unwrap();
            let back = start("back", 1, behind(Kind::Cone, 1));
            meeting(&back);
            let held = coordinator.peer(&back.me);
            let mut linked = held.changed.subscribe();
            while held.paths().len() < 2 {
                linked.changed().await.unwrap();
            }
            let over: Vec<usize> = held
                .held()
                .iter()
                .map(|link| link.connection.stable_id())
                .collect();
            let passed = |link: &usize| {
                let ask = Said::Introduce {
                    to: node.me.as_ref().to_vec(),
                    addrs: control::written(&["203.0.113.1:9100".parse().unwrap()]),
                    reply: true,
                };
                assert_eq!(coordinator.heard(&back.me, *link, ask), None);
                coordinator.peer(&node.me).said()
            };
            let [first, again, anew] = [&over[0], &over[0], &over[1]].map(passed);
            assert_eq!(first, again, "one ask is passed on once");
            assert_ne!(again, anew, "the device opened again asks for itself");
        });
    }

    #[test]
    fn whoever_an_introducer_carries_this_node_to_learns_where_it_is_once_this_node_keeps_it() {
        runtime::Runner::default().start(|context| async move {
            let (_coordinator, key, meeting) = coordinated(&context);
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, Vec::new());
            let there = started(&context.child("there"), 2, vec![seat(here.me.clone(), 1)]);
            meeting(&here);
            here.linked(&key).await;
            let introducer = here.peer(&key);
            let link = introducer.live().unwrap().stable_id();
            here.saw(&key, link, "203.0.113.7:9100".to_owned());
            let introduced = || Said::Introduced {
                from: far.as_ref().to_vec(),
                addrs: control::written(&["203.0.113.2:9100".parse().unwrap()]),
                reply: true,
            };

            let carried = linked_over(Path::Introduced, &here, &far, &there).await;
            say(&here, &key, introduced());
            assert!(introducer.said().is_empty());
            let mut changed = here.peer(&far).changed.subscribe();
            carried.close(0u32.into(), b"gone");
            while here.known(&far).is_some() {
                changed.changed().await.unwrap();
            }

            let _carried = linked_over(Path::Introduced, &here, &far, &there).await;
            say(&here, &key, introduced());
            assert!(introducer.said().is_empty());
            let mut posted = introducer.posted.subscribe();
            let holder = here.members.holder();
            here.peered(here.members.peer(holder, [seat(far.clone(), 1)]));
            while introducer.said().is_empty() {
                posted.changed().await.unwrap();
            }
            assert!(!here.peer(&far).told.borrow().introduced.is_empty());
        });
    }

    #[test]
    fn an_ask_for_a_key_with_no_link_is_answered_and_passed_on_each_time_that_key_links() {
        runtime::Runner::default().start(|context| async move {
            let (coordinator, key, meeting) = coordinated(&context);
            let asking = PrivateKey::from_seed(1).public_key();
            let asked = PrivateKey::from_seed(2).public_key();
            let asker = started(&context.child("asker"), 1, Vec::new());
            meeting(&asker);
            coordinator.linked(&asking).await;
            let written: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            let ask = || Said::Introduce {
                to: asked.as_ref().to_vec(),
                addrs: control::written(&written),
                reply: true,
            };
            let unlinked = Said::Unlinked {
                to: asked.as_ref().to_vec(),
            };
            assert_eq!(say(&coordinator, &asking, ask()), Some(unlinked));
            let kept = coordinator.peer(&asking).said();
            assert!(kept.is_empty(), "{kept:?}");
            let mut told = asker.peer(&asked).told.subscribe();
            for start in ["first", "again"] {
                let node = started(&context.child(start), 2, Vec::new());
                meeting(&node);
                coordinator.linked(&asked).await;
                let passed = coordinator.peer(&asked).said();
                let who = asking.as_ref().to_vec();
                let hears = |said: &Said| match said {
                    Said::Introduced { from, reply, .. } => *reply && *from == who,
                    _ => false,
                };
                assert!(
                    passed.iter().any(|(_, said)| hears(said)),
                    "{start}: a key that links hears who asked for it before: {passed:?}"
                );
                assert_eq!(say(&coordinator, &asking, ask()), None);
                asker.peer(&asked).tell(|told| {
                    told.unmet.clear();
                    true
                });
                drop(node);
                let left = told.wait_for(|told| told.unmet.get(&key) == Some(&Unmet::Unlinked));
                let answered = left.await;
                assert!(
                    answered.is_ok(),
                    "an asker hears that the key it was passed on to left"
                );
            }
        });
    }

    #[test]
    fn every_ask_on_a_link_is_answered_there_however_many_keys_it_makes_up() {
        runtime::Runner::default().start(|context| async move {
            let (coordinator, key, meeting) = coordinated(&context);
            let asking = PrivateKey::from_seed(1).public_key();
            let asker = started(&context.child("asker"), 1, Vec::new());
            meeting(&asker);
            asker.linked(&key).await;
            coordinator.linked(&asking).await;
            let made_up: Vec<PublicKey> = (100..400)
                .map(|seed| PrivateKey::from_seed(seed).public_key())
                .collect();
            let told: Vec<Arc<Peer>> = made_up.iter().map(|to| asker.peer(to)).collect();
            let link = asker.peer(&key).live().unwrap();
            let mut asks = link.open_uni().await.unwrap();
            asks.write_all(&[control::VERSION]).await.unwrap();
            for to in &made_up {
                let ask = Said::Introduce {
                    to: to.as_ref().to_vec(),
                    addrs: Vec::new(),
                    reply: true,
                };
                control::write(&mut asks, &ask).await.unwrap();
            }
            for peer in told {
                let mut told = peer.told.subscribe();
                let answered = told.wait_for(|told| told.unmet.contains_key(&key)).await;
                assert!(answered.is_ok());
            }
            let kept = coordinator.peer(&asking).said();
            assert!(kept.is_empty(), "{kept:?}");
            assert_eq!(coordinator.askers().of.len(), made_up.len());
            let link = coordinator.peer(&asking).live().unwrap();
            coordinator.release(coordinator.peers(), &asking, Some(&link));
            let askers = coordinator.askers();
            assert!(
                askers.of.is_empty() && askers.asked.is_empty(),
                "what a link asked ends with it"
            );
        });
    }

    #[test]
    fn a_coordinator_keeps_for_a_key_with_no_link_the_asks_alone_and_none_taken_back() {
        runtime::Runner::default().start(|context| async move {
            let (coordinator, _, meeting) = coordinated(&context);
            let [here, there] = [1, 2].map(|seed| PrivateKey::from_seed(seed).public_key());
            let one = started(&context.child("one"), 1, Vec::new());
            let other = started(&context.child("other"), 2, Vec::new());
            for node in [&one, &other] {
                meeting(node);
                coordinator.linked(&node.me).await;
            }
            let word = |to: &PublicKey, at: &[SocketAddr], reply: bool| Said::Introduce {
                to: to.as_ref().to_vec(),
                addrs: control::written(at),
                reply,
            };
            let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            let asked_for = |key: &PublicKey| coordinator.askers().of.contains_key(key);
            say(&coordinator, &here, word(&there, &at, false));
            say(&coordinator, &there, word(&here, &at, true));
            assert!(asked_for(&there) && asked_for(&here));
            let link = coordinator.peer(&there).live().unwrap();
            coordinator.release(coordinator.peers(), &there, Some(&link));
            assert!(!asked_for(&here), "who left asks no more");
            assert!(!asked_for(&there), "who left is told no answer");
            say(&coordinator, &here, word(&there, &at, false));
            assert!(!asked_for(&there), "an answer to who left goes nowhere");
            say(&coordinator, &here, word(&there, &at, true));
            assert!(asked_for(&there), "an ask waits for who left");
            say(&coordinator, &here, word(&there, &[], false));
            assert!(!asked_for(&there), "an ask taken back waits for no one");
        });
    }

    struct LetsIn;

    impl Admission for LetsIn {
        fn admits(
            &self,
            _: PublicKey,
            _: Option<Vec<u8>>,
        ) -> futures::future::BoxFuture<'static, Verdict> {
            futures::future::ready(Verdict::Admitted).boxed()
        }

        fn strangers(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_device_left_open_is_linked_again_once_the_node_it_lost_has_started_again() {
        on_a_clock_that_waits(|context| async move {
            let internet = Internet::default();
            let router = |kind: Kind, last: u8| {
                Router::new(kind, std::net::Ipv4Addr::new(203, 0, 113, last), &internet)
            };
            let coordinator = Links::coordinate(
                &context.child("coordinator"),
                PrivateKey::from_seed(9),
                router(Kind::Open, 9).behind(9100).unwrap().into(),
                1,
                crate::reach::Https::shared(),
                Box::new(|_| {}),
            )
            .unwrap();
            let listed = Seat {
                halo: Some("203.0.113.9:9100".to_owned()),
                ..seat(coordinator.me.clone(), 0)
            };
            let start = |name: &'static str, seed: u64, host: Arc<Host>| {
                Links::start(
                    &context.child(name),
                    PrivateKey::from_seed(seed),
                    Arc::new(Members::default()),
                    host.into(),
                    None,
                    Queues::default(),
                    crate::reach::Https::shared(),
                    (seed == 2).then(|| Arc::new(LetsIn) as Arc<dyn Admission>),
                    Arc::default(),
                )
                .unwrap()
            };
            let home = router(Kind::Cone, 2);
            let node_key = PrivateKey::from_seed(2).public_key();
            let device = start("device", 1, router(Kind::Cone, 1).behind(9100).unwrap());
            holding(&device, &node_key, vec![listed.clone()]);
            for (name, port) in [("first", 9100), ("again", 9101), ("later", 9102)] {
                tokio::time::sleep(quic::IDLE).await;
                assert!(!device.holds_link(&node_key), "{name}: the node is away");
                let node = start(name, 2, home.behind(port).unwrap());
                node.seated(node.members.coordinate([listed.clone()]));
                tokio::time::sleep(quic::IDLE).await;
                assert!(
                    device.peer(&node_key).direct(),
                    "{name}: a device that stayed is linked once its node is there"
                );
            }
        });
    }

    fn unaddressed(key: &PublicKey) -> Seat {
        Seat {
            halo: None,
            ..seat(key.clone(), 1)
        }
    }

    fn holding(node: &Arc<Links>, key: &PublicKey, coordinators: Vec<Seat>) {
        let holder = node.members.holder();
        let changed = (node.members).hold(holder, [unaddressed(key)], coordinators);
        node.seated(changed);
    }

    #[test]
    fn sought_names_each_coordinators_step_once_none_is_left_asking() {
        runtime::Runner::default().start(|context| async move {
            let (_coordinator, key, meeting) = coordinated(&context);
            let asked = PrivateKey::from_seed(2).public_key();
            let asker = started(&context.child("asker"), 1, Vec::new());
            meeting(&asker);
            asker.linked(&key).await;
            assert_eq!(
                asker.sought(&asked).await,
                Err(Vec::new()),
                "a key this node does not keep is asked of no one"
            );
            holding(&asker, &asked, Vec::new());
            let unlinked = || Said::Unlinked {
                to: asked.as_ref().to_vec(),
            };
            say(&asker, &key, unlinked());
            assert_eq!(
                asker.sought(&asked).await,
                Err(vec![(key.clone(), Unmet::Unlinked)])
            );
            say(
                &asker,
                &key,
                Said::Introduced {
                    from: asked.as_ref().to_vec(),
                    addrs: vec!["[2001:db8::7]:9100".to_owned()],
                    reply: false,
                },
            );
            assert_eq!(
                asker.sought(&asked).await,
                Err(vec![(key.clone(), Unmet::Undialed { inside: false })]),
                "an introduction to an address this node's socket cannot dial"
            );
            say(&asker, &key, unlinked());
            assert_eq!(
                asker.sought(&asked).await,
                Err(vec![(key.clone(), Unmet::Unlinked)]),
                "a key that went away since it was introduced"
            );
            let first = asker.peer(&key).live().unwrap();
            first.close(0u32.into(), b"gone");
            linked_anew(&asker, &key, first).await;
            let sought = asker.sought(&asked);
            futures::pin_mut!(sought);
            assert!(
                futures::poll!(sought.as_mut()).is_pending(),
                "it was said over a link that is gone"
            );
            say(&asker, &key, unlinked());
            assert_eq!(sought.await, Err(vec![(key.clone(), Unmet::Unlinked)]));
        });
    }

    #[test]
    fn a_key_is_away_where_a_coordinator_holds_no_link_to_it_and_none_says_otherwise() {
        runtime::Runner::default().start(|context| async move {
            let (_coordinator, key, meeting) = coordinated(&context);
            let asked = PrivateKey::from_seed(2).public_key();
            let unresolved = Seat {
                halo: Some("a name with no port".to_owned()),
                ..seat(PrivateKey::from_seed(3).public_key(), 1)
            };
            let alone = started(&context.child("alone"), 4, Vec::new());
            assert!(!alone.away(&asked), "a key this node does not keep");
            holding(&alone, &asked, vec![unresolved.clone()]);
            assert!(!alone.away(&asked), "nobody told where it is");
            let asker = started(&context.child("asker"), 1, Vec::new());
            meeting(&asker);
            asker.linked(&key).await;
            holding(&asker, &asked, vec![unresolved]);
            let unlinked = || Said::Unlinked {
                to: asked.as_ref().to_vec(),
            };
            say(&asker, &key, unlinked());
            assert!(asker.away(&asked));
            let introduced = Said::Introduced {
                from: asked.as_ref().to_vec(),
                addrs: vec!["[2001:db8::7]:9100".to_owned()],
                reply: false,
            };
            say(&asker, &key, introduced);
            assert!(
                !asker.away(&asked),
                "it is on and only this node does not get there"
            );
            let declined = Said::Declined {
                from: asked.as_ref().to_vec(),
            };
            say(&asker, &key, declined);
            assert!(!asker.away(&asked), "it is on and turned this node down");
            say(&asker, &key, unlinked());
            assert!(asker.away(&asked));
            let first = asker.peer(&key).live().unwrap();
            first.close(0u32.into(), b"gone");
            linked_anew(&asker, &key, first).await;
            assert!(
                !asker.away(&asked),
                "its coordinator has said nothing yet over the link it goes by now"
            );
        });
    }

    #[test]
    fn a_key_with_a_web_address_is_sought_until_the_dial_there_ends() {
        runtime::Runner::default().start(|context| async move {
            let asked = PrivateKey::from_seed(2).public_key();
            let (relay, mut relays) = mpsc::unbounded_channel();
            let asker = reaching(&context, 1, vec![], Arc::new(Relay(relay)));
            let at_the_web = Seat {
                https: Some("wss://far.example".to_owned()),
                ..unaddressed(&asked)
            };
            let holder = asker.members.holder();
            asker.peered(asker.members.peer(holder, [at_the_web]));
            assert_eq!(relays.recv().await.as_deref(), Some("wss://far.example"));
            let sought = asker.sought(&asked);
            futures::pin_mut!(sought);
            assert!(futures::poll!(sought.as_mut()).is_pending());
            let ended = ended_in_vain(&asker, &asked);
            asker.peer(&asked).ended.send_replace(Some(ended));
            assert_eq!(sought.await, Err(vec![(asked.clone(), Unmet::Unreached)]));
        });
    }

    #[test]
    fn a_direct_link_forgets_how_the_dials_before_it_ended() {
        runtime::Runner::default().start(|context| async move {
            let [near, far] = [1, 2].map(|seed| PrivateKey::from_seed(seed).public_key());
            let there = started(&context.child("there"), 2, vec![seat(near, 1)]);
            let seats = vec![seat(far.clone(), there.udp().unwrap().port())];
            let here = started(&context.child("here"), 1, seats);
            let peer = here.peer(&far);
            let mut changed = peer.changed.subscribe();
            here.keep(&far, &mut 0, &mut changed).await;
            assert!(peer.direct());
            let before = ended_in_vain(&here, &far);
            peer.ended.send_replace(Some(before));
            here.keep(&far, &mut 0, &mut changed).await;
            assert!(peer.ended.borrow().is_none());
        });
    }

    #[test]
    fn a_round_of_dials_beside_a_link_over_the_relay_is_the_last_for_a_direct_link_alone() {
        runtime::Runner::default().start(|context| async move {
            let asking = PrivateKey::from_seed(1).public_key();
            let asked = PrivateKey::from_seed(2).public_key();
            let there = started(&context.child("asked"), 2, vec![unaddressed(&asking)]);
            let (passing, passes) = watch::channel(true);
            let reach = Arc::new(Waiting {
                there: there.clone(),
                passes,
                open: Mutex::default(),
            });
            let asker = reaching(&context.child("asker"), 1, Vec::new(), reach);
            let at_the_web = Seat {
                https: Some("wss://asked.example".to_owned()),
                ..unaddressed(&asked)
            };
            let holder = asker.members.holder();
            asker.peered(asker.members.peer(holder, [at_the_web]));
            asker.linked(&asked).await;
            let peer = asker.peer(&asked);
            let mut ended = peer.ended.subscribe();
            ended.wait_for(Option::is_some).await.unwrap();
            let by = whereabouts(&asker, &asked);
            assert!(!peer.undialed(Seeking::AnyLink, UnderWay::Nothing, &by));
            assert!(peer.undialed(Seeking::ADirectOne, UnderWay::Nothing, &by));
            passing.send_replace(false);
            peer.live().unwrap().close(0u32.into(), b"relay ended");
            asker.unlinked(&asked).await;
            let sought = asker.sought(&asked);
            futures::pin_mut!(sought);
            assert!(
                futures::poll!(sought.as_mut()).is_pending(),
                "the web address is dialed anew once the link over it went"
            );
        });
    }

    #[test]
    fn a_key_given_addresses_is_linked_with_at_the_one_it_is_at_and_unreached_where_it_is_at_none()
    {
        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, Vec::new());
            let there = started(&context.child("there"), 2, vec![unaddressed(&near)]);
            let holder = here.members.holder();
            let given = |at: &[&str]| {
                let at = at.iter().map(|at| (*at).to_owned()).collect();
                let changed = here.members.peer_at(holder, &far, at);
                here.peered(changed.into_iter().collect());
            };
            given(&["a name with no port"]);
            assert_eq!(
                here.sought(&far).await,
                Err(vec![(far.clone(), Unmet::Unreached)])
            );
            let at = format!("127.0.0.1:{}", there.udp().unwrap().port());
            given(&["a name with no port", &at]);
            assert_eq!(here.sought(&far).await, Ok(()));
        });
    }

    #[test]
    fn the_dial_to_an_address_a_key_was_given_is_waited_on_while_no_coordinator_has_told_of_it() {
        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let coordinator = PrivateKey::from_seed(9).public_key();
            let here = started(&context.child("here"), 1, Vec::new());
            let there = started(&context.child("there"), 2, vec![unaddressed(&near)]);
            let holder = here.members.holder();
            let given = |at: SocketAddr| {
                let changed = here.members.peer_at(holder, &far, vec![at.to_string()]);
                here.peered(changed.into_iter().collect());
            };
            let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            given(silent.local_addr().unwrap());
            let unresolved = Seat {
                halo: Some("a name with no port".to_owned()),
                ..seat(coordinator.clone(), 1)
            };
            here.seated(here.members.coordinate([unresolved]));
            let mut ended = here.peer(&coordinator).ended.subscribe();
            ended.wait_for(Option::is_some).await.unwrap();
            let sought = here.sought(&far);
            futures::pin_mut!(sought);
            assert!(futures::poll!(sought.as_mut()).is_pending());
            given(there.udp().unwrap());
            assert_eq!(sought.await, Ok(()));
        });
    }

    #[test]
    fn a_computer_tells_where_it_is_on_its_own_networks_apart_from_where_it_is_seen() {
        runtime::Runner::default().start(|context| async move {
            let at_home = IpAddr::from([192, 168, 0, 7]);
            let computer = Arc::new(Computer(Mutex::new((at_home, true))));
            let node = computer.started(&context, 1, Vec::new());
            let port = node.udp().unwrap().port();
            let seen: SocketAddr = "203.0.113.7:4000".parse().unwrap();
            node.publish(|seeing| seeing.saw(0, seen));
            let here = node.here();
            assert_eq!(here.inside, [SocketAddr::new(at_home, port)]);
            assert_eq!(here.outside, [seen]);
            computer.sends_from([127, 0, 0, 1].into(), true);
            assert!(node.here().inside.is_empty());
        });
    }

    #[test]
    fn a_web_address_a_key_is_given_once_a_dial_to_it_ended_is_sought_until_one_there_ends() {
        runtime::Runner::default().start(|context| async move {
            let asked = PrivateKey::from_seed(2).public_key();
            let (relay, mut relays) = mpsc::unbounded_channel();
            let asker = reaching(&context, 1, vec![], Arc::new(Relay(relay)));
            holding(&asker, &asked, Vec::new());
            let mut ended = asker.peer(&asked).ended.subscribe();
            ended.wait_for(Option::is_some).await.unwrap();
            let changed = asker.members.seat([proxied(2, "wss://far.example")]);
            let sought = asker.sought(&asked);
            futures::pin_mut!(sought);
            assert!(
                futures::poll!(sought.as_mut()).is_pending(),
                "the dial that ended never went there"
            );
            asker.seated(changed);
            assert_eq!(relays.recv().await.as_deref(), Some("wss://far.example"));
            assert!(futures::poll!(sought.as_mut()).is_pending());
        });
    }

    #[test]
    fn a_node_whose_own_socket_is_gone_says_nothing_of_its_coordinator() {
        runtime::Runner::default().start(|context| async move {
            let node = started(&context, 1, Vec::new());
            let asked = PrivateKey::from_seed(2).public_key();
            let coordinator = PrivateKey::from_seed(9).public_key();
            node.quic.endpoint().close(0u32.into(), b"gone");
            holding(&node, &asked, vec![seat(coordinator.clone(), 1)]);
            let mut ended = node.peer(&coordinator).ended.subscribe();
            ended.wait_for(Option::is_some).await.unwrap();
            assert_eq!(node.sought(&asked).now_or_never(), None);
        });
    }

    #[test]
    fn a_coordinator_whose_name_does_not_resolve_is_unreached_and_dialed_again() {
        runtime::Runner::default().start(|context| async move {
            let node = started(&context, 1, Vec::new());
            let asked = PrivateKey::from_seed(2).public_key();
            let coordinator = PrivateKey::from_seed(9).public_key();
            let unresolved = Seat {
                halo: Some("a name with no port".to_owned()),
                ..seat(coordinator.clone(), 1)
            };
            holding(&node, &asked, vec![unresolved]);
            assert_eq!(
                node.sought(&asked).await,
                Err(vec![(coordinator.clone(), Unmet::Unreached)])
            );
            let mut changed = node.peer(&coordinator).changed.subscribe();
            let next = node.keep(&coordinator, &mut 0, &mut changed).await;
            assert!(matches!(next, Next::Until(_)), "{next:?}");
        });
    }

    #[test]
    fn sought_says_whether_an_address_inside_the_askers_own_network_was_dialed() {
        runtime::Runner::default().start(|context| async move {
            let (_coordinator, key, meeting) = coordinated(&context);
            let asked = PrivateKey::from_seed(2).public_key();
            let asker = started(&context.child("asker"), 1, Vec::new());
            meeting(&asker);
            asker.linked(&key).await;
            let holder = asker.members.holder();
            (asker.members).hold(holder, [unaddressed(&asked)], Vec::new());
            let peer = asker.peer(&asked);
            let unmet = async |outside: &str, asker: &Arc<Links>| {
                let mine: SocketAddr = outside.parse().unwrap();
                asker.publish(|seeing| {
                    *seeing = Seeing::default();
                    seeing.saw(0, mine);
                });
                let at = ["203.0.113.7:9100", "192.168.0.7:9100"];
                let at: Vec<SocketAddr> = at.map(|at| at.parse().unwrap()).to_vec();
                let introduced = Said::Introduced {
                    from: asked.as_ref().to_vec(),
                    addrs: control::written(&at),
                    reply: false,
                };
                say(asker, &key, introduced);
                let ended = ended_in_vain(asker, &asked);
                peer.ended.send_replace(Some(ended));
                asker.sought(&asked).await.unwrap_err()
            };
            assert_eq!(
                unmet("203.0.113.7:4000", &asker).await,
                [(key.clone(), Unmet::Undialed { inside: true })]
            );
            assert_eq!(
                unmet("198.51.100.4:4000", &asker).await,
                [(key.clone(), Unmet::Undialed { inside: false })]
            );
        });
    }

    #[test]
    fn a_coordinator_held_for_a_linked_networks_peer_introduces_it_where_none_is_listed() {
        runtime::Runner::default().start(|context| async move {
            let node = started(&context, 1, Vec::new());
            let coordinator = PrivateKey::from_seed(3).public_key();
            let relay = PrivateKey::from_seed(4).public_key();
            holding(&node, &relay, vec![seat(coordinator.clone(), 2)]);
            assert_eq!(node.members.coordinator_keys(), vec![coordinator.clone()]);
            let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            say(
                &node,
                &coordinator,
                Said::Introduced {
                    from: relay.as_ref().to_vec(),
                    addrs: control::written(&at),
                    reply: true,
                },
            );
            assert_eq!(targets(&node, &relay).await, at);
        });
    }

    #[test]
    fn an_introduction_takes_back_its_coordinators_word_that_it_was_unmet() {
        let coordinator = PrivateKey::from_seed(9).public_key();
        let peer = Peer::default();
        for step in [Unmet::Unlinked, Unmet::Declined] {
            peer.unmet(&coordinator, step);
            let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            peer.introduced(&coordinator, at.into());
            assert!(peer.told.borrow().unmet.is_empty());
        }
    }

    struct Asked(mpsc::UnboundedSender<(PublicKey, Option<Vec<u8>>)>, bool);

    impl Admission for Asked {
        fn admits(
            &self,
            key: PublicKey,
            proof: Option<Vec<u8>>,
        ) -> futures::future::BoxFuture<'static, Verdict> {
            let verdict = match proof.as_deref() {
                Some(b"standing") => Verdict::Admitted,
                _ => Verdict::Refused,
            };
            let _ = self.0.send((key, proof));
            futures::future::ready(verdict).boxed()
        }

        fn strangers(&self) -> bool {
            self.1
        }
    }

    fn admitting(context: &runtime::Context, admission: Asked) -> Arc<Links> {
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        Links::start(
            context,
            PrivateKey::from_seed(1),
            Arc::new(Members::default()),
            udp.into(),
            None,
            Queues::default(),
            crate::reach::Https::shared(),
            Some(Arc::new(admission)),
            Arc::default(),
        )
        .unwrap()
    }

    #[test]
    fn an_ask_and_its_passing_say_the_askers_proof() {
        let key = PrivateKey::from_seed(3).public_key();
        let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
        let proven = Introduction {
            place: at.clone().into(),
            reply: true,
            proof: Some(b"proof".to_vec()),
        };
        let mut outbox = Outbox::default();
        assert!(outbox.ask(&key, &proven, true));
        outbox.pass(&key, proven, true);
        let said: Vec<Said> = outbox.said().into_iter().map(|(_, said)| said).collect();
        let asked = Said::IntroduceProven {
            to: key.as_ref().to_vec(),
            addrs: control::written(&at),
            reply: true,
            proof: b"proof".to_vec(),
        };
        let passed = Said::IntroducedProven {
            from: key.as_ref().to_vec(),
            addrs: control::written(&at),
            reply: true,
            proof: b"proof".to_vec(),
        };
        assert!(said.contains(&asked) && said.contains(&passed));
    }

    #[test]
    fn only_a_coordinators_introduction_with_addresses_is_put_to_the_admission_with_its_proof() {
        runtime::Runner::default().start(|context| async move {
            let (asked, mut heard) = mpsc::unbounded_channel();
            let node = admitting(&context, Asked(asked, true));
            let coordinator = PrivateKey::from_seed(3).public_key();
            let device = PrivateKey::from_seed(4).public_key();
            node.members.coordinate([seat(coordinator.clone(), 1)]);
            let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            let proven = |addrs: &[SocketAddr], proof: &[u8]| Said::IntroducedProven {
                from: device.as_ref().to_vec(),
                addrs: control::written(addrs),
                reply: true,
                proof: proof.to_vec(),
            };
            say(&node, &coordinator, proven(&[], b"withdrawn"));
            let member = PrivateKey::from_seed(5).public_key();
            say(&node, &member, proven(&at, b"member"));
            say(&node, &coordinator, proven(&at, b"proof"));
            assert_eq!(
                heard.recv().await,
                Some((device.clone(), Some(b"proof".to_vec())))
            );
            assert!(
                !node.members.dialable(&device),
                "nothing is dialed before the admission answers"
            );
        });
    }

    #[test]
    fn a_key_the_admission_turns_down_hears_so_where_it_asked_and_no_address() {
        runtime::Runner::default().start(|context| async move {
            let (coordinator, key, meeting) = coordinated(&context);
            let (asked, _heard) = mpsc::unbounded_channel();
            let node = admitting(&context.child("node"), Asked(asked, true));
            let node_key = PrivateKey::from_seed(1).public_key();
            let device = PrivateKey::from_seed(2).public_key();
            let bystander = PrivateKey::from_seed(4).public_key();
            let asking = started(&context.child("asking"), 2, Vec::new());
            let beside = started(&context.child("beside"), 4, Vec::new());
            for (links, linking) in [
                (&node, &node_key),
                (&asking, &device),
                (&beside, &bystander),
            ] {
                meeting(links);
                links.linked(&key).await;
                coordinator.linked(linking).await;
            }
            holding(&asking, &node_key, Vec::new());
            holding(&beside, &node_key, Vec::new());
            let ask = Said::IntroduceProven {
                to: node_key.as_ref().to_vec(),
                addrs: vec!["192.168.0.7:9100".to_owned()],
                reply: true,
                proof: b"used".to_vec(),
            };
            assert_eq!(say(&coordinator, &device, ask), None);
            assert_eq!(
                asking.sought(&node_key).await,
                Err(vec![(key.clone(), Unmet::Declined)])
            );
            assert!(!node.members.dialable(&device));
            assert!(
                node.peer(&key).said().is_empty(),
                "a key turned down is told no address"
            );
            let unasked = beside.peer(&node_key).told.borrow().clone();
            assert_eq!(unasked, Told::default(), "a key that did not ask");
        });
    }

    /// The device of seed 2, which reaches `node` at its web address alone.
    fn by_the_web(context: &runtime::Context, node: &Arc<Links>) -> Arc<Links> {
        let reach = Waiting {
            there: node.clone(),
            passes: watch::channel(true).1,
            open: Mutex::default(),
        };
        let device = reaching(context, 2, Vec::new(), Arc::new(reach));
        holding(&device, &PrivateKey::from_seed(1).public_key(), Vec::new());
        device
    }

    #[test]
    fn a_key_that_links_in_is_told_where_this_node_is_only_once_it_proves_who_it_is() {
        runtime::Runner::default().start(|context| async move {
            let (asked, mut heard) = mpsc::unbounded_channel();
            let node = admitting(&context.child("node"), Asked(asked, true));
            let at: Vec<SocketAddr> = vec!["198.51.100.9:9100".parse().unwrap()];
            node.mine.send_replace(at.clone());
            node.lanes.send_replace(vec![("first".to_owned(), 1)]);
            let (me, device) = (node.me.clone(), PrivateKey::from_seed(2).public_key());
            let there = by_the_web(&context.child("there"), &node);
            there.relay(&me, "wss://there").await.unwrap();
            assert_eq!(heard.recv().await, Some((device.clone(), None)));
            let mut lanes = there.peer(&me).theirs.subscribe();
            for (name, id) in [("first", 1), ("second", 2)] {
                node.lanes.send_replace(vec![(name.to_owned(), id)]);
                let tells = |told: &Option<HashMap<String, LaneId>>| {
                    let told = told.as_ref();
                    told.is_some_and(|told| told.contains_key(name))
                };
                lanes.wait_for(tells).await.unwrap();
            }
            let mut told = there.peer(&me).told.subscribe();
            assert!(
                told.borrow().said.is_empty(),
                "the lanes said last come after any address said first"
            );
            assert!(targets(&node, &device).await.is_empty());
            there.names_itself();
            let asked_again = Some((device.clone(), Some(Vec::new())));
            assert_eq!(heard.recv().await, asked_again);
            there.prove(&me, Some(b"standing".to_vec()));
            let proven = Some(b"standing".to_vec());
            assert_eq!(heard.recv().await, Some((device, proven)));
            let told = told.wait_for(|told| !told.said.is_empty()).await;
            assert_eq!(told.unwrap().said, at);
        });
    }

    #[test]
    fn a_linked_key_the_admission_turns_down_hears_no_address_through_a_coordinator() {
        runtime::Runner::default().start(|context| async move {
            let (coordinator, key, meeting) = coordinated(&context);
            let (asked, _heard) = mpsc::unbounded_channel();
            let node = admitting(&context.child("node"), Asked(asked, true));
            let (me, device) = (node.me.clone(), PrivateKey::from_seed(2).public_key());
            let there = by_the_web(&context.child("there"), &node);
            there.relay(&me, "wss://there").await.unwrap();
            node.linked(&device).await;
            for (links, linking) in [(&node, &me), (&there, &device)] {
                meeting(links);
                links.linked(&key).await;
                coordinator.linked(linking).await;
            }
            let ask = Said::IntroduceProven {
                to: me.as_ref().to_vec(),
                addrs: vec!["192.168.0.7:9100".to_owned()],
                reply: true,
                proof: b"used".to_vec(),
            };
            assert_eq!(say(&coordinator, &device, ask), None);
            let mut told = there.peer(&me).told.subscribe();
            let declined = |told: &Told| told.unmet.values().any(|step| *step == Unmet::Declined);
            told.wait_for(declined).await.unwrap();
            assert!(node.peer(&key).said().is_empty());
            assert!(targets(&node, &device).await.is_empty());
        });
    }

    #[test]
    fn a_key_the_admission_does_not_know_is_let_in_only_while_a_holder_welcomes_strangers() {
        runtime::Runner::default().start(|context| async move {
            let (asked, _heard) = mpsc::unbounded_channel();
            let node = admitting(&context, Asked(asked, true));
            let unknown = || node.let_in_by(Verdict::Refused);
            let (relaying, other) = (node.members.holder(), node.members.holder());
            assert_eq!(unknown(), None);
            node.members.welcome_strangers(relaying);
            node.members.welcome_strangers(other);
            assert_eq!(unknown(), Some(LetIn::Stranger));
            assert_eq!(node.let_in_by(Verdict::Admitted), Some(LetIn::Known));
            node.members.let_go(other);
            assert_eq!(unknown(), Some(LetIn::Stranger));
            node.members.let_go(relaying);
            assert_eq!(unknown(), None, "its holders are gone");
        });
    }

    #[test]
    fn an_admitted_key_is_dialed_and_answered_and_let_go_once_taken_back() {
        runtime::Runner::default().start(|context| async move {
            let (asked, _heard) = mpsc::unbounded_channel();
            let node = admitting(&context, Asked(asked, false));
            let coordinator = PrivateKey::from_seed(3).public_key();
            let device = PrivateKey::from_seed(4).public_key();
            node.members.coordinate([seat(coordinator.clone(), 1)]);
            node.mine
                .send_replace(vec!["198.51.100.9:9100".parse().unwrap()]);
            let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            assert!(!node.members.dialable(&device) && !node.welcomes(&device));
            node.admitted(
                node.peers(),
                &coordinator,
                device.clone(),
                LetIn::Known,
                at.clone().into(),
                true,
            );
            assert!(node.members.dialable(&device) && node.welcomes(&device));
            assert_eq!(targets(&node, &device).await, at);
            assert_eq!(
                node.peer(&coordinator).said().len(),
                1,
                "an admitted key is answered with this node's addresses"
            );
            let withdrawn = Said::Introduced {
                from: device.as_ref().to_vec(),
                addrs: Vec::new(),
                reply: false,
            };
            say(&node, &coordinator, withdrawn);
            assert!(
                !node.members.dialable(&device) && !node.welcomes(&device),
                "a key admitted for an introduction taken back before it linked is let go"
            );
        });
    }

    #[test]
    fn a_link_is_left_once_its_far_end_asks_from_elsewhere_and_every_ask_is_answered() {
        runtime::Runner::default().start(|context| async move {
            let (here, there, far, _) = doubly_linked(&context).await;
            let coordinator = PrivateKey::from_seed(3).public_key();
            here.members.coordinate([seat(coordinator.clone(), 1)]);
            here.mine
                .send_replace(vec!["198.51.100.9:9100".parse().unwrap()]);
            let direct = || here.known(&far).unwrap().direct();
            let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let elsewhere = silent.local_addr().unwrap();
            here.take(
                here.peers(),
                &coordinator,
                far.clone(),
                vec![at(&there)].into(),
                true,
            );
            assert!(direct(), "it asks from where its link is");
            let answered = here.peer(&coordinator).said();
            assert_eq!(answered.len(), 1, "it asks since it holds no link");
            here.take(
                here.peers(),
                &coordinator,
                far.clone(),
                vec![elsewhere].into(),
                false,
            );
            assert!(direct(), "an answer is no ask");
            assert_eq!(here.peer(&coordinator).said(), answered);
            here.take(
                here.peers(),
                &coordinator,
                far.clone(),
                vec![elsewhere].into(),
                true,
            );
            assert!(!direct(), "it asks from elsewhere");
            here.strayed(&far).await;
            assert!(here.peer(&coordinator).said() != answered);
            assert_eq!(
                here.path(&far),
                Some(Path::Direct),
                "the link left carries on until another is up"
            );
            let peer = here.known(&far).unwrap();
            peer.stays(&Told::default());
            assert!(
                !direct(),
                "a dial that began before the ask says nothing of it"
            );
            let heard = peer.told.borrow().clone();
            peer.stays(&heard);
            assert!(direct(), "nothing came up where it asked from");
        });
    }

    /// Runs `test` on a clock that goes on only while nothing is left to do.
    fn on_a_clock_that_waits<T: Future<Output = ()>>(test: impl FnOnce(runtime::Context) -> T) {
        let context = runtime::Runner::default().start(|context| async move { context });
        let alone = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        alone.block_on(async {
            tokio::time::pause();
            test(context).await;
        });
    }

    #[test]
    fn a_device_that_asks_again_as_a_dial_to_it_ends_is_kept_and_answered() {
        on_a_clock_that_waits(|context| async move {
            let (asked, _heard) = mpsc::unbounded_channel();
            let node = admitting(&context, Asked(asked, false));
            let coordinator = PrivateKey::from_seed(3).public_key();
            let device = PrivateKey::from_seed(4).public_key();
            node.mine
                .send_replace(vec!["198.51.100.9:9100".parse().unwrap()]);
            let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            let asks = || {
                let place = at.clone().into();
                node.take(node.peers(), &coordinator, device.clone(), place, true);
            };
            node.members.link(&device);
            node.peer(&device).lets_in(LetIn::Known);
            asks();
            let mut link = Spoken::default();
            assert_eq!(link.fresh(node.peer(&coordinator).said()).len(), 1);
            let peer = node.known(&device).unwrap();
            let dialed = peer.told.borrow().clone();
            asks();
            node.unmet_where_asked(&device, &peer, &dialed);
            assert!(node.members.dialable(&device));
            assert!(!peer.stranded(), "it is dialed where it asks from");
            assert_eq!(link.fresh(node.peer(&coordinator).said()).len(), 1);
            let dialed = peer.told.borrow().clone();
            node.unmet_where_asked(&device, &peer, &dialed);
            assert!(node.known(&device).is_none(), "it asked no more");
            assert!(!node.members.dialable(&device));
        });
    }

    /// Four halos linked at addresses of one private network, where no coordinator sees them: each says
    /// of itself an address of the internet's that nobody answers at.
    async fn linked_inside(context: &runtime::Context) -> [Arc<Links>; 4] {
        let internet = Internet::default();
        let start = |(name, seed): (&'static str, u8)| {
            let inside = std::net::Ipv4Addr::new(10, 0, 0, seed);
            let host = Router::new(Kind::Open, inside, &internet);
            let halo = Links::start(
                &context.child(name),
                PrivateKey::from_seed(seed.into()),
                Arc::new(Members::default()),
                host.behind(9100).unwrap().into(),
                None,
                Queues::default(),
                crate::reach::Https::shared(),
                None,
                Arc::default(),
            )
            .unwrap();
            let said = SocketAddr::from(([203, 0, 113, seed], 9100));
            halo.publish(|seeing| seeing.guessed = Some(said));
            halo
        };
        let halos = [("first", 1), ("second", 2), ("third", 3), ("fourth", 4)].map(start);
        let seats = halos.iter().zip(1u8..).map(|(halo, seed)| Seat {
            halo: Some(format!("10.0.0.{seed}:9100")),
            ..seat(halo.me.clone(), 0)
        });
        let seats: Vec<Seat> = seats.collect();
        for halo in &halos {
            halo.seated(halo.members.seat(seats.clone()));
        }
        for near in &halos {
            for far in halos.iter().filter(|far| far.me != near.me) {
                near.direct(&far.me).await;
            }
        }
        halos
    }

    #[test]
    fn an_ask_its_carrier_never_lets_go_of_is_dialed_once_and_not_on_each_new_link() {
        on_a_clock_that_waits(|context| async move {
            let [node, one, other, _far] = linked_inside(&context).await;
            let peer = node.known(&one.me).unwrap();
            let links = || peer.held().len() as u64 + peer.links_ended.load(Ordering::Acquire);
            let silent = async || {
                let mut changed = peer.changed.subscribe();
                let dialed_on_and_on = async {
                    while links() < 20 {
                        changed.changed().await.unwrap();
                    }
                };
                let silence = tokio::time::sleep(quic::IDLE / 2);
                futures::pin_mut!(silence, dialed_on_and_on);
                let ended = futures::future::select(silence, dialed_on_and_on).await;
                assert!(
                    matches!(ended, Either::Left(_)),
                    "each new link to one has the other dialed again"
                );
            };
            silent().await;
            for (carrier, asker) in [(&one, &other), (&other, &one)] {
                let left = "203.0.113.9:9100".parse().unwrap();
                carrier.peer(&node.me).post(|outbox| {
                    outbox.pass(&asker.me, asking(&[left], true), true);
                });
            }
            silent().await;
            assert!(peer.direct());
        });
    }

    #[test]
    fn a_node_asked_for_from_elsewhere_answers_and_asks_nobody_for_the_peer_it_is_linked_to() {
        on_a_clock_that_waits(|context| async move {
            let [node, asker, carrier, another] = linked_inside(&context).await;
            tokio::time::sleep(quic::IDLE / 2).await;
            let elsewhere: Vec<SocketAddr> = vec!["203.0.113.9:9100".parse().unwrap()];
            node.take(
                node.peers(),
                &carrier.me,
                asker.me.clone(),
                elsewhere.into(),
                true,
            );
            node.introduce(&asker.me, &node.peer(&asker.me));
            let asks = |carrier: &Links| {
                let carrying = node.peer(&carrier.me);
                let outbox = carrying.outbox.lock().unwrap();
                let word = outbox.introduce.get(&asker.me);
                word.map(|word| word.introduction.reply)
            };
            assert_eq!(asks(&carrier), Some(false));
            assert_ne!(asks(&another), Some(true));
        });
    }

    #[test]
    fn a_kept_peer_whose_last_link_here_goes_while_it_is_dialed_is_asked_for_at_once() {
        on_a_clock_that_waits(|context| async move {
            let [node, gone, carrier, another] = linked_inside(&context).await;
            tokio::time::sleep(quic::IDLE / 2).await;
            let seats = [&node, &gone, &carrier, &another].map(|halo| unaddressed(&halo.me));
            node.seated(node.members.seat(seats));
            let elsewhere: Vec<SocketAddr> = vec!["203.0.113.9:9100".parse().unwrap()];
            node.take(
                node.peers(),
                &carrier.me,
                gone.me.clone(),
                elsewhere.into(),
                true,
            );
            let asks = || {
                let carrying = node.peer(&carrier.me);
                let outbox = carrying.outbox.lock().unwrap();
                let word = outbox.introduce.get(&gone.me);
                word.map(|word| word.introduction.reply)
            };
            tokio::time::sleep(quic::IDLE / 4).await;
            assert!(
                !node.peer(&gone.me).direct(),
                "nobody is where it asked from"
            );
            assert_eq!(asks(), Some(false), "the link it left is still held here");
            gone.hang_up().await;
            tokio::time::sleep(quic::IDLE / 4).await;
            assert_eq!(asks(), Some(true), "it waits out a dial to where nobody is");
        });
    }

    #[test]
    fn a_dial_under_way_starts_over_once_this_computer_is_on_another_network() {
        runtime::Runner::default().start(|context| async move {
            let internet = Internet::default();
            let behind = |last| {
                let public = std::net::Ipv4Addr::new(203, 0, 113, last);
                Router::new(Kind::Cone, public, &internet)
            };
            let host = behind(1).behind(9100).unwrap();
            let here = Links::start(
                &context,
                PrivateKey::from_seed(1),
                Arc::new(Members::default()),
                host.clone().into(),
                None,
                Queues::default(),
                crate::reach::Https::shared(),
                None,
                Arc::default(),
            )
            .unwrap();
            let far = PrivateKey::from_seed(2).public_key();
            let peer = here.peer(&far);
            let began_by = whereabouts(&here, &far);
            let nobody = Targets {
                seated: Some("198.51.100.9:9100".parse().unwrap()),
                told: Vec::new(),
                given: Vec::new(),
            };
            let dialed = here.dial(&far, &peer, nobody, &began_by);
            let moves = async {
                host.moves_behind(&behind(2)).unwrap();
                std::future::pending::<()>().await;
            };
            futures::pin_mut!(dialed, moves);
            match futures::future::select(dialed, moves).await {
                Either::Left((attempt, _)) => assert_eq!(attempt, Attempt::Outdated),
                Either::Right(_) => unreachable!("it moves once"),
            }
        });
    }

    struct Relay(mpsc::UnboundedSender<String>);

    impl Reach for Relay {
        fn relay(&self, https: &str) -> crate::reach::Reached<Pipe> {
            self.0.send(https.to_owned()).unwrap();
            Box::pin(std::future::pending())
        }

        fn seen(&self, _: &str, _: SocketAddr) -> crate::reach::Reached<IpAddr> {
            Box::pin(std::future::pending())
        }
    }

    #[test]
    fn a_dial_under_way_takes_the_relay_once_the_link_over_it_is_lost() {
        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let there = started(&context.child("there"), 2, vec![seat(near, 1)]);
            let (relay, mut relays) = mpsc::unbounded_channel();
            let reach = Arc::new(Relay(relay));
            let here = reaching(&context.child("here"), 1, vec![], reach);
            assert!(here.members.link(&far));
            let link = quic::Wire {
                silent: watch::channel(false).1,
                ..here.quic.dial(&far, at(&there)).await.unwrap()
            };
            let pipe = Way::Piped(Piped {
                endpoint: here.quic.endpoint().clone(),
                session: piped(Box::pin(futures::stream::pending())),
                path: Path::Relayed,
                from: None,
            });
            let held = here.connections.open(0);
            here.carry(&far, link.clone(), Side::Accepted, pipe, held, None);
            let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let port = silent.local_addr().unwrap().port();
            let holder = here.members.holder();
            let seated = Seat {
                https: Some("https://far.example".to_owned()),
                ..seat(far.clone(), port)
            };
            here.peered(here.members.peer(holder, [seated]));
            silent.recv_from(&mut [0u8; 1]).await.unwrap();
            assert!(
                relays.try_recv().is_err(),
                "a link over the relay stands, so the dial leaves the relay alone"
            );
            let mut ended = here.known(&far).unwrap().ended.subscribe();
            link.close(0u32.into(), b"relay ended");
            let relayed = relays.recv();
            let undialed = ended.changed();
            futures::pin_mut!(relayed, undialed);
            match futures::future::select(relayed, undialed).await {
                Either::Left((https, _)) => {
                    assert_eq!(https.as_deref(), Some("https://far.example"));
                }
                Either::Right(_) => {
                    panic!("the dial kept off the relay until its own silence ended")
                }
            }
        });
    }

    async fn halfway_through_a_dial_to_where_a_coordinator_introduced_it(
        context: &runtime::Context,
        reach: Arc<dyn Reach>,
    ) -> (Arc<Links>, Arc<Links>) {
        let internet = Internet::default();
        let start = |name: &'static str, seed: u8| {
            let public = std::net::Ipv4Addr::new(203, 0, 113, seed);
            let host = Router::new(Kind::Open, public, &internet);
            Links::start(
                &context.child(name),
                PrivateKey::from_seed(seed.into()),
                Arc::new(Members::default()),
                host.behind(9100).unwrap().into(),
                None,
                Queues::default(),
                reach.clone(),
                None,
                Arc::default(),
            )
            .unwrap()
        };
        let (here, there) = (start("here", 1), start("there", 2));
        let coordinator = PrivateKey::from_seed(3).public_key();
        let nobody: Vec<SocketAddr> = vec!["198.51.100.9:9100".parse().unwrap()];
        here.admitted(
            here.peers(),
            &coordinator,
            there.me.clone(),
            LetIn::Known,
            nobody.into(),
            true,
        );
        tokio::time::sleep(quic::IDLE / 2).await;
        (here, there)
    }

    #[test]
    fn a_dial_begun_before_its_key_was_seated_starts_over_at_the_seats_web_address() {
        on_a_clock_that_waits(|context| async move {
            let (relay, mut relays) = mpsc::unbounded_channel();
            let reach = Arc::new(Relay(relay));
            let dialing = halfway_through_a_dial_to_where_a_coordinator_introduced_it;
            let (here, _there) = dialing(&context, reach).await;
            let seat = proxied(2, "wss://far.example");
            let seated = Instant::now();
            here.seated(here.members.seat([seat.clone()]));
            assert_eq!(relays.recv().await.as_deref(), Some("wss://far.example"));
            assert!(
                seated.elapsed() < quic::IDLE / 4,
                "the dial begun before waited out its silence"
            );
            let no_validator = Seat {
                validator: false,
                ..seat
            };
            here.seated(here.members.seat([no_validator]));
            tokio::time::sleep(quic::IDLE / 4).await;
            assert!(
                relays.try_recv().is_err(),
                "a seat that names the same addresses drops no dial under way"
            );
        });
    }

    #[test]
    fn a_dial_begun_before_its_key_was_seated_starts_over_at_the_seats_halo_address() {
        on_a_clock_that_waits(|context| async move {
            let reach = crate::reach::Https::shared();
            let dialing = halfway_through_a_dial_to_where_a_coordinator_introduced_it;
            let (here, there) = dialing(&context, reach).await;
            let seat = Seat {
                halo: Some("203.0.113.2:9100".to_owned()),
                ..unaddressed(&there.me)
            };
            let seated = Instant::now();
            here.seated(here.members.seat([seat]));
            here.direct(&there.me).await;
            assert!(
                seated.elapsed() < quic::IDLE / 4,
                "the dial begun before waited out its silence"
            );
        });
    }

    /// Relays nothing, and tells of each time it was asked to.
    struct Refusing(mpsc::UnboundedSender<String>);

    impl Reach for Refusing {
        fn relay(&self, https: &str) -> crate::reach::Reached<Pipe> {
            self.0.send(https.to_owned()).unwrap();
            Box::pin(async { Err(io::ErrorKind::ConnectionRefused.into()) })
        }

        fn seen(&self, _: &str, _: SocketAddr) -> crate::reach::Reached<IpAddr> {
            Box::pin(std::future::pending())
        }
    }

    #[test]
    fn a_link_asked_for_joins_the_dial_under_way_and_is_asked_for_anew_where_one_was_refused() {
        on_a_clock_that_waits(|context| async move {
            let (relay, mut refused) = mpsc::unbounded_channel();
            let reach = Arc::new(Refusing(relay));
            let dialing = halfway_through_a_dial_to_where_a_coordinator_introduced_it;
            let (here, there) = dialing(&context, reach).await;
            let seat = Seat {
                halo: Some("198.51.100.9:9100".to_owned()),
                https: Some("https://far.example".to_owned()),
                ..unaddressed(&there.me)
            };
            here.seated(here.members.seat([seat]));
            refused.recv().await.unwrap();
            tokio::time::sleep(quic::IDLE / 2).await;
            assert!(refused.try_recv().is_err(), "its first dial is under way");
            let asked = Instant::now();
            let refused_anew = async {
                refused.recv().await.unwrap();
                asked.elapsed()
            };
            let link = here.connection(&there.me);
            let (refused_anew, link) = futures::join!(refused_anew, link);
            assert!(
                refused_anew < quic::IDLE / 4,
                "it waited for the dial to the silent address before it asked the relay again"
            );
            assert!(matches!(link, Err(Error::Unreachable(_))));
            assert!(
                asked.elapsed() < quic::IDLE,
                "it waited out a second dial to where the first found nobody"
            );
            refused.recv().await.unwrap();
            assert!(
                asked.elapsed() < quic::IDLE,
                "a kept key is dialed again as soon as a dial has waited out QUIC's idle timeout"
            );
        });
    }

    #[test]
    fn a_coordinators_last_word_is_told_while_every_address_but_the_seats_is_dialed_still() {
        runtime::Runner::default().start(|context| async move {
            let (_coordinator, key, meeting) = coordinated(&context);
            let asked = PrivateKey::from_seed(2).public_key();
            let (relay, _refused) = mpsc::unbounded_channel();
            let reach = Arc::new(Refusing(relay));
            let asker = reaching(&context.child("asker"), 1, Vec::new(), reach);
            let silent = [(); 2].map(|()| std::net::UdpSocket::bind("127.0.0.1:0").unwrap());
            let [introduced, given] = silent.each_ref().map(|udp| udp.local_addr().unwrap());
            let at_the_web = Seat {
                https: Some("wss://far.example".to_owned()),
                ..unaddressed(&asked)
            };
            let holder = asker.members.holder();
            let mut changed = asker.members.peer(holder, [at_the_web]);
            let given_at = vec![given.to_string()];
            changed.extend(asker.members.peer_at(holder, &asked, given_at));
            asker.peered(changed);
            meeting(&asker);
            asker.linked(&key).await;
            asker.peer(&asked).introduced(&key, vec![introduced].into());
            let unlinked = Said::Unlinked {
                to: asked.as_ref().to_vec(),
            };
            say(&asker, &key, unlinked);
            assert_eq!(
                asker.sought(&asked).await,
                Err(vec![
                    (asked.clone(), Unmet::Unreached),
                    (key, Unmet::Unlinked)
                ])
            );
            let peer = asker.peer(&asked);
            let dialing = peer.dialing.lock().unwrap();
            let under_way = dialing.iter().filter(|dial| dial.under_way().is_some());
            let at: Vec<&At> = under_way.map(|dial| &dial.at).collect();
            assert_eq!(at, [&At::Address(introduced), &At::Address(given)]);
        });
    }

    /// Relays to `there` over one pipe that keeps what it brings waiting unless it `passes`, and that
    /// holds `open` for as long as it lasts.
    struct Waiting {
        there: Arc<Links>,
        passes: watch::Receiver<bool>,
        open: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    impl Reach for Waiting {
        fn relay(&self, _: &str) -> crate::reach::Reached<Pipe> {
            let (near, far) = Pipe::pair();
            let there = self.there.clone();
            let held = there.connections.open(1);
            tokio::spawn(async move { there.relayed(far, held, None).await });
            let passes = self.passes.clone();
            let open = self.open.lock().unwrap().take();
            let recv = near.recv.then(move |packet| {
                let _ = &open;
                let mut passes = passes.clone();
                async move {
                    let _ = passes.wait_for(|passes| *passes).await;
                    packet
                }
            });
            let pipe = Pipe {
                send: near.send,
                recv: Box::pin(recv),
            };
            Box::pin(futures::future::ready(Ok(pipe)))
        }

        fn seen(&self, _: &str, _: SocketAddr) -> crate::reach::Reached<IpAddr> {
            Box::pin(std::future::pending())
        }
    }

    #[test]
    fn a_pipe_ends_with_its_link_while_a_stream_of_it_is_held_and_packets_still_come() {
        use std::time::Duration;
        use tokio::io::AsyncWriteExt as _;

        let context = runtime::Runner::default().start(|context| async move { context });
        let alone = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        alone.block_on(async {
            tokio::time::pause();
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let there = started(&context.child("there"), 2, vec![seat(near, 1)]);
            let (passing, passes) = watch::channel(true);
            let (open, closed) = tokio::sync::oneshot::channel();
            let reach = Arc::new(Waiting {
                there: there.clone(),
                passes,
                open: Mutex::new(Some(open)),
            });
            let here = reaching(&context.child("here"), 1, vec![seat(far.clone(), 1)], reach);
            here.relay(&far, "wss://there").await.unwrap();
            let mut held = here.connect(&far).await.unwrap();
            held.write_all(b"held").await.unwrap();
            let (_, mut taken) = there.accept().await.unwrap();
            passing.send_replace(false);
            taken.write_all(&vec![0; 1 << 16]).await.unwrap();
            drop(taken);
            tokio::time::sleep(Duration::from_secs(1)).await;
            here.unlink(&far);
            tokio::time::sleep(quic::IDLE).await;
            passing.send_replace(true);
            let ended = tokio::time::timeout(quic::IDLE, closed).await;
            assert!(ended.is_ok(), "the pipe stays for whoever holds the stream");
            assert!(held.read_u8().await.is_err());
        });
    }

    #[test]
    fn a_device_opened_again_is_linked_where_it_asks_from_while_its_dead_link_still_stands() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let device = PrivateKey::from_seed(4).public_key();
            let coordinator = PrivateKey::from_seed(3).public_key();
            let node = started(&context.child("node"), 1, vec![seat(me.clone(), 1)]);
            node.members.coordinate([seat(coordinator.clone(), 1)]);
            let gone = started(&context.child("gone"), 4, vec![seat(me.clone(), 1)]);
            let dead = gone.quic.dial(&me, at(&node)).await.unwrap();
            answers(&dead).await.unwrap();
            node.linked(&device).await;
            let back = started(&context.child("back"), 4, vec![seat(me.clone(), 1)]);
            node.take(
                node.peers(),
                &coordinator,
                device.clone(),
                vec![at(&back)].into(),
                true,
            );
            back.linked(&me).await;
            node.direct(&device).await;
            let live = node.known(&device).unwrap().live().unwrap();
            assert_eq!(live.remote_address(), at(&back));
            assert!(dead.close_reason().is_none(), "its old link ends by itself");
            let peer = node.known(&device).unwrap();
            assert!(peer.told.borrow().introduced.is_empty(), "its ask is over");
            let mut changed = peer.changed.subscribe();
            node.unlink(&device);
            while node.known(&device).is_some() {
                changed.changed().await.unwrap();
            }
            assert!(!node.members.dialable(&device));
        });
    }

    #[test]
    fn a_device_whose_link_ends_is_kept_until_the_dial_it_asked_for_has_ended() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let device = PrivateKey::from_seed(4).public_key();
            let coordinator = PrivateKey::from_seed(3).public_key();
            let node = started(&context.child("node"), 1, vec![seat(me.clone(), 1)]);
            node.members.coordinate([seat(coordinator.clone(), 1)]);
            let gone = started(&context.child("gone"), 4, vec![seat(me.clone(), 1)]);
            let dead = gone.quic.dial(&me, at(&node)).await.unwrap();
            answers(&dead).await.unwrap();
            node.linked(&device).await;
            let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let asked = vec![silent.local_addr().unwrap()];
            node.take(
                node.peers(),
                &coordinator,
                device.clone(),
                asked.clone().into(),
                true,
            );
            dead.close(0u32.into(), b"");
            node.unlinked(&device).await;
            assert!(node.members.dialable(&device));
            assert_eq!(targets(&node, &device).await, asked);
            let peer = node.known(&device).unwrap();
            let heard = peer.told.borrow().clone();
            node.unmet_where_asked(&device, &peer, &heard);
            assert!(!node.members.dialable(&device));
            assert!(node.known(&device).is_none());
        });
    }

    #[test]
    fn a_key_that_is_not_seated_is_introduced_to_no_one() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let member = PrivateKey::from_seed(2).public_key();
            let stranger = PrivateKey::from_seed(3).public_key();
            let far = PrivateKey::from_seed(4).public_key();
            let node = started(
                &context.child("node"),
                1,
                vec![
                    seat(me.clone(), 1),
                    seat(member.clone(), 1),
                    seat(far.clone(), 1),
                ],
            );
            let port = node.udp().unwrap().port();
            let linking = started(
                &context.child("member"),
                2,
                vec![seat(me.clone(), port), seat(member.clone(), 1)],
            );
            let _stream = linking.connect(&me).await.unwrap();
            node.linked(&member).await;
            node.mine
                .send_replace(vec!["203.0.113.7:9100".parse().unwrap()]);
            node.introduce(&stranger, &node.peer(&stranger));
            assert!(
                node.peer(&member).said().is_empty(),
                "no member is asked to introduce a key that is not seated"
            );
            node.introduce(&far, &node.peer(&far));
            assert!(
                !node.peer(&member).said().is_empty(),
                "a seated member unlinked is introduced over the same carrier"
            );
        });
    }

    #[test]
    fn a_member_unseated_with_nothing_linked_is_forgotten() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let member = PrivateKey::from_seed(2).public_key();
            let node = started(
                &context,
                1,
                vec![seat(me.clone(), 1), seat(member.clone(), 1)],
            );
            let peer = node.peer(&member);
            node.members.seat([seat(me, 1)]);
            let mut changed = peer.changed.subscribe();
            let mut tries = 0;
            node.keep(&member, &mut tries, &mut changed).await;
            let kept = node.peers.lock().unwrap().contains_key(&member);
            assert!(!kept, "the unseated member is forgotten");
        });
    }

    #[test]
    fn a_member_unseated_is_unlinked_and_its_waiters_woken_before_the_move_returns() {
        runtime::Runner::default().start(|context| async move {
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, vec![]);
            let there = started(&context.child("there"), 2, vec![]);
            let there_at = there.udp().unwrap().port();
            here.seated(here.members.seat([seat(far.clone(), there_at)]));
            here.linked(&far).await;
            let mut unlinked = Box::pin(here.unlinked(&far));
            assert!(
                futures::FutureExt::now_or_never(unlinked.as_mut()).is_none(),
                "a linked member is waited on"
            );
            here.seated(here.members.seat(Vec::new()));
            assert!(
                here.path(&far).is_none() && here.known(&far).is_none(),
                "the unseated member's links are gone once the move returns"
            );
            unlinked.await;
        });
    }

    #[test]
    fn a_link_dialed_to_a_key_unseated_while_it_was_dialed_is_closed_as_it_arrives() {
        runtime::Runner::default().start(|context| async move {
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, vec![]);
            let there = started(&context.child("there"), 2, vec![]);
            let there_at = there.udp().unwrap();
            here.members.seat([seat(far.clone(), there_at.port())]);
            let connection = here.quic.dial(&far, there_at).await.unwrap();
            here.members.seat(Vec::new());
            let held = here.connections.open(0);
            let link = connection.clone();
            let way = Way::Main(here.quic.leaves(there_at));
            here.carry(&far, link, Side::Dialed, way, held, None);
            assert!(here.path(&far).is_none(), "the late link is not kept");
            assert!(
                connection.close_reason().is_some(),
                "the late link is closed"
            );
        });
    }

    #[test]
    fn an_introduction_is_withdrawn_once_the_node_is_reached_nowhere() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let member = PrivateKey::from_seed(2).public_key();
            let far = PrivateKey::from_seed(4).public_key();
            let node = started(
                &context.child("node"),
                1,
                vec![
                    seat(me.clone(), 1),
                    seat(member.clone(), 1),
                    seat(far.clone(), 1),
                ],
            );
            let port = node.udp().unwrap().port();
            let linking = started(
                &context.child("member"),
                2,
                vec![seat(me.clone(), port), seat(member.clone(), 1)],
            );
            let _stream = linking.connect(&me).await.unwrap();
            node.linked(&member).await;
            let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            let carrying = node.peer(&member);
            let asked = || {
                let outbox = carrying.outbox.lock().unwrap();
                outbox.introduce[&far].introduction.clone()
            };
            node.mine.send_replace(at.clone());
            node.introduce(&far, &node.peer(&far));
            assert_eq!(asked(), asking(&at, true));
            node.mine.send_replace(Vec::new());
            node.introduce(&far, &node.peer(&far));
            assert_eq!(asked(), asking(&[], false));
            let told = |addrs: &[SocketAddr]| Said::Introduced {
                from: far.as_ref().to_vec(),
                addrs: control::written(addrs),
                reply: false,
            };
            say(&node, &member, told(&at));
            assert_eq!(
                node.peer(&far).told.borrow().introduced.get(&member),
                Some(&at.clone().into())
            );
            say(&node, &member, told(&[]));
            assert!(node.peer(&far).told.borrow().introduced.is_empty());
        });
    }

    #[test]
    fn a_carrier_passes_an_introduction_on_only_while_the_key_that_asked_is_linked() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let member = PrivateKey::from_seed(2).public_key();
            let far = PrivateKey::from_seed(4).public_key();
            let node = started(
                &context.child("node"),
                1,
                vec![
                    seat(me.clone(), 1),
                    seat(member.clone(), 1),
                    seat(far.clone(), 1),
                ],
            );
            let port = node.udp().unwrap().port();
            let linking = started(
                &context.child("member"),
                2,
                vec![seat(me.clone(), port), seat(member.clone(), 1)],
            );
            let stream = linking.connect(&me).await.unwrap();
            node.linked(&member).await;
            let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            let ask = || Said::Introduce {
                to: far.as_ref().to_vec(),
                addrs: control::written(&at),
                reply: true,
            };
            let carried = node.peer(&far);
            say(&node, &far, ask());
            assert!(carried.said().is_empty(), "a key with no link asks nothing");
            say(&node, &member, ask());
            assert_eq!(carried.said().len(), 1, "a linked key's ask is passed on");
            let mut posted = carried.posted.subscribe();
            drop(stream);
            drop(linking);
            while !carried.said().is_empty() {
                posted.changed().await.unwrap();
            }
        });
    }

    #[test]
    fn a_link_that_comes_or_goes_wakes_only_the_peers_that_carry_a_word_about_its_key() {
        runtime::Runner::default().start(|context| async move {
            let asking = PrivateKey::from_seed(1).public_key();
            let asked = PrivateKey::from_seed(2).public_key();
            let bystander = PrivateKey::from_seed(3).public_key();
            let (coordinator, key, meeting) = coordinated(&context);
            coordinator.served(vec![("ducktape/blobs".into(), 7)]);
            let carrying = started(&context.child("asked"), 2, Vec::new());
            meeting(&carrying);
            coordinator.linked(&asked).await;
            let beside = started(&context.child("bystander"), 3, Vec::new());
            meeting(&beside);
            let mut lanes = beside.told_lanes(&key);
            lanes.wait_for(Option::is_some).await.unwrap();
            let bystander = coordinator.known(&bystander).unwrap();
            let carried = coordinator.known(&asked).unwrap();
            let changed = bystander.changed.subscribe();
            let posted = bystander.posted.subscribe();
            let mut told = carried.posted.subscribe();

            let asker = started(&context.child("asker"), 1, Vec::new());
            meeting(&asker);
            coordinator.linked(&asking).await;
            let written: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            let ask = Said::Introduce {
                to: asked.as_ref().to_vec(),
                addrs: control::written(&written),
                reply: true,
            };
            let link = coordinator.known(&asking).unwrap().live().unwrap();
            coordinator.heard(&asking, link.stable_id(), ask);
            assert_eq!(carried.said().len(), 1);
            assert!(coordinator.askers().asked.contains_key(&asking));
            asker.quic.endpoint().close(0u32.into(), b"gone");
            coordinator.unlink(&asking);
            while !carried.said().is_empty() {
                told.changed().await.unwrap();
            }
            assert!(
                !coordinator.askers().asked.contains_key(&asking),
                "an asker that left is answered no more"
            );
            coordinator.unpeered(vec![asking]);
            assert!(!changed.has_changed().unwrap(), "no one asked about it");
            assert!(!posted.has_changed().unwrap(), "it holds no word of it");
        });
    }

    #[test]
    fn where_a_direct_link_sees_the_node_counts_only_while_that_link_is_open() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let member = PrivateKey::from_seed(2).public_key();
            let node = started(
                &context.child("node"),
                1,
                vec![seat(me.clone(), 1), seat(member.clone(), 1)],
            );
            let port = node.udp().unwrap().port();
            let linking = started(
                &context.child("member"),
                2,
                vec![seat(me.clone(), port), seat(member.clone(), 1)],
            );
            let stream = linking.connect(&me).await.unwrap();
            node.direct(&member).await;
            let link = node.known(&member).unwrap().live().unwrap().stable_id();
            let seen: SocketAddr = "203.0.113.7:40000".parse().unwrap();
            node.saw(&member, link.wrapping_add(1), seen.to_string());
            assert!(
                node.mine.borrow().is_empty(),
                "a link the node does not hold says nothing"
            );
            node.saw(&member, link, "192.168.1.7:40000".into());
            assert!(
                node.mine.borrow().is_empty(),
                "an address inside a private network is not counted"
            );
            node.saw(&member, link, seen.to_string());
            assert_eq!(*node.mine.borrow(), [seen]);
            let mut mine = node.reached_at();
            drop(stream);
            drop(linking);
            mine.wait_for(|mine| mine.is_empty()).await.unwrap();
        });
    }

    #[test]
    fn only_a_listed_coordinators_word_says_where_the_node_is_seen_by_coordinators() {
        runtime::Runner::default().start(|context| async move {
            let (_coordinator, key, meeting) = coordinated(&context);
            let node = started(&context.child("node"), 1, Vec::new());
            meeting(&node);
            node.direct(&key).await;
            let link = node.known(&key).unwrap().live().unwrap().stable_id();
            let router: SocketAddr = "203.0.113.7:40000".parse().unwrap();
            let (mut outside, mut sighted) = (node.seen_outside(), node.sighted());
            node.saw(&key, link, router.to_string());
            assert_eq!(node.seen_by_coordinators(), [router.ip()]);
            outside.borrow_and_update();
            sighted.borrow_and_update();
            node.saw(&key, link, router.to_string());
            assert!(!outside.has_changed().unwrap());
            assert!(
                sighted.has_changed().unwrap(),
                "who says it anew counts, though the address stays"
            );
            let holder = node.members.holder();
            node.peered(node.members.peer(holder, [unaddressed(&key)]));
            sighted.borrow_and_update();
            node.coordinated(node.members.coordinate([]));
            assert!(sighted.has_changed().unwrap());
            assert_eq!(*outside.borrow(), [router.ip()]);
            assert!(
                node.seen_by_coordinators().is_empty(),
                "a key the network does not list as a coordinator is not believed"
            );
        });
    }

    #[test]
    fn a_key_whose_link_is_replaced_as_it_ends_may_still_be_dialed() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let stranger_key = PrivateKey::from_seed(3).public_key();
            let node = started(&context.child("node"), 1, vec![seat(me.clone(), 1)]);
            let port = node.udp().unwrap().port();
            let stranger = started(&context.child("stranger"), 3, vec![]);
            stranger.seated(stranger.members.seat([seat(me.clone(), port)]));
            node.linked(&stranger_key).await;
            let first = node.known(&stranger_key).unwrap().live().unwrap();
            node.unlink(&stranger_key);
            linked_anew(&node, &stranger_key, first).await;
            assert!(node.members.dialable(&stranger_key));
        });
    }

    #[test]
    fn an_introduction_that_asks_for_a_reply_is_answered_afresh_while_the_address_stands() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let member = PrivateKey::from_seed(2).public_key();
            let far = PrivateKey::from_seed(4).public_key();
            let node = started(
                &context,
                1,
                vec![seat(me, 1), seat(member.clone(), 1), seat(far.clone(), 1)],
            );
            let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            node.mine.send_replace(at.clone());
            let carrying = node.peer(&member);
            carrying.ask(&far, &asking(&at, true), true);
            let standing = carrying.said();
            let asked = || Said::Introduced {
                from: far.as_ref().to_vec(),
                addrs: control::written(&at),
                reply: true,
            };
            say(&node, &member, asked());
            let answered = carrying.said();
            assert!(answered != standing, "a request already sent is no answer");
            say(&node, &member, asked());
            let again = carrying.said();
            assert!(again != answered, "each ask is answered");
            carrying.ask(&far, &asking(&at, true), true);
            assert_eq!(
                carrying.said(),
                again,
                "the standing request does not ask the answered key again"
            );
        });
    }

    fn taking_all(recv: relay::Inbound) -> Pipe {
        use futures::SinkExt as _;

        let drained = futures::sink::drain::<Bytes>();
        let send = drained.sink_map_err(|never| -> io::Error { match never {} });
        Pipe {
            send: Box::pin(send),
            recv,
        }
    }

    fn piped(recv: relay::Inbound) -> Arc<Session> {
        Session::over(taking_all(recv), &Home::here().unwrap())
    }

    /// Every pipe it gives says nothing and ends so.
    struct Ending(relay::Ended);

    impl Ending {
        fn pipe(&self) -> Pipe {
            taking_all(Box::pin(stream::iter([Err(self.0.clone())])))
        }
    }

    impl Reach for Ending {
        fn relay(&self, _: &str) -> crate::reach::Reached<Pipe> {
            let pipe = self.pipe();
            Box::pin(async move { Ok(pipe) })
        }

        fn seen(&self, _: &str, _: SocketAddr) -> crate::reach::Reached<IpAddr> {
            Box::pin(std::future::pending())
        }
    }

    #[test]
    fn whatever_waits_over_a_pipe_fails_as_the_pipe_ends_and_says_how_it_ended() {
        runtime::Runner::default().start(|context| async move {
            let closed = relay::Ended::Closed {
                code: Some(1006),
                reason: String::new(),
            };
            let ending = Arc::new(Ending(closed.clone()));
            let me = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let here = reaching(&context.child("here"), 1, vec![], ending.clone());

            let asked = here.key_at("wss://far.example").await.unwrap_err();
            assert_eq!(asked.to_string(), format!("undialed: relay: {closed}"));
            let dialed = here.relay(&far, "https://far.example").await.unwrap_err();
            assert_eq!(dialed.to_string(), format!("relay: {closed}"));
            let held = here.connections.open(1);
            let unasked = here.relayed(ending.pipe(), held, None).await.unwrap_err();
            assert_eq!(unasked.to_string(), format!("relay: {closed}"));

            let there = started(&context.child("there"), 2, vec![seat(me.clone(), 1)]);
            let (near, pipe) = Pipe::pair();
            let (cut, gone) = tokio::sync::oneshot::channel::<()>();
            let near = Pipe {
                send: near.send,
                recv: Box::pin(near.recv.take_until(gone)),
            };
            let session = Session::over(pipe, there.quic.home());
            let quic = there.quic.beside(session).unwrap();
            let dialed_and_cut = async {
                let wordless = quic.dial(&me, relay::THERE).await.unwrap();
                cut.send(()).unwrap();
                wordless
            };
            let coming = here.relayed(near, here.connections.open(1), None);
            let (came, _wordless) = futures::join!(coming, dialed_and_cut);
            let ended = relay::Ended::Finished;
            assert_eq!(
                came.unwrap_err().to_string(),
                format!("relay: {ended}"),
                "a far end that shook hands and was cut off before its first word"
            );
        });
    }
}
