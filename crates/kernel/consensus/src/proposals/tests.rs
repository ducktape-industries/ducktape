//! One member's end against a scripted mesh: the test is every other member. What a member sends is
//! read in the order it sent it, so what comes next shows that nothing else was sent before it.
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use abi::chain::Tip;
use bytes::Bytes;
use chain_frame::block::Settled;
use commonware_actor::{Feedback, Unreliable};
use commonware_codec::DecodeExt as _;
use commonware_consensus::simplex::types::Context as Proposing;
use commonware_consensus::types::{Epoch, View};
use commonware_consensus::{Automaton, CertifiableAutomaton, Handoff};
use commonware_cryptography::{Signer as _, ed25519};
use commonware_p2p::simulated::{self, Control, Manager};
use commonware_p2p::{CheckedSender, Delivery, Fate, LimitedSender, Refusal, Token};
use commonware_runtime::{IoBuf, IoBufs, Quota, Runner as _, Supervisor as _, deterministic};
use commonware_utils::{NZU32, NZUsize};
use tokio::sync::mpsc;

use super::*;
use crate::SimMesh;
use crate::elector::{Continuing, Makers};
use crate::naming::Naming;

type Ctx = deterministic::Context;

const FOLLOWERS: [u64; 3] = [21, 22, 23];

fn member(seed: u64) -> PublicKey {
    ed25519::PrivateKey::from_seed(seed).public_key()
}

fn members(seeds: &[u64]) -> BTreeSet<PublicKey> {
    seeds.iter().map(|seed| member(*seed)).collect()
}

fn round(view: u64) -> Round {
    Round::new(Epoch::new(0), View::new(view))
}

fn frame(byte: u8) -> Vec<u8> {
    vec![byte; 200]
}

fn block(bytes: &[u8]) -> Digested<Block> {
    let parent = Tip {
        height: 4,
        id: [3; 32],
    };
    let frames = bytes.iter().map(|byte| frame(*byte)).collect();
    let mut block = Block::next(parent, 60, frames);
    block.settle(Settled {
        height: 3,
        root: [8; 32],
    });
    let id = block.digest();
    Digested::precomputed(block, id)
}

#[derive(Debug)]
struct Sent {
    to: Recipients<PublicKey>,
    token: Option<Token>,
    bytes: Bytes,
}

#[derive(Clone)]
struct Lane {
    sent: mpsc::UnboundedSender<Sent>,
    /// Who gave credit on this lane.
    reads: Arc<Mutex<BTreeSet<PublicKey>>>,
    tokens: Arc<AtomicU64>,
}

struct Unpaced<'a>(&'a Lane, Recipients<PublicKey>);

impl CheckedSender for Unpaced<'_> {
    type PublicKey = PublicKey;

    fn recipients(&self) -> Vec<PublicKey> {
        Vec::new()
    }

    fn send(self, message: impl Into<IoBufs> + Send, _: bool) -> Unreliable<Feedback> {
        let _ = self.0.sent.send(Sent {
            to: self.1,
            token: None,
            bytes: message.into().coalesce().into(),
        });
        Unreliable::Outcome(Feedback::Ok)
    }
}

impl LimitedSender for Lane {
    type PublicKey = PublicKey;
    type Checked<'a> = Unpaced<'a>;

    fn check(&mut self, to: Recipients<PublicKey>) -> Result<Unpaced<'_>, SystemTime> {
        Ok(Unpaced(self, to))
    }

    fn send_stated(
        &mut self,
        peer: PublicKey,
        message: impl Into<IoBufs> + Send,
        priority: bool,
    ) -> Result<Token, Refusal> {
        assert!(
            priority,
            "clients' operations wait for what is said of a block"
        );
        if !self.states(&peer) {
            return Err(Refusal::NotStated);
        }
        let token = self.tokens.fetch_add(1, Ordering::SeqCst);
        let _ = self.sent.send(Sent {
            to: Recipients::One(peer),
            token: Some(token),
            bytes: message.into().coalesce().into(),
        });
        Ok(token)
    }

    fn states(&self, peer: &PublicKey) -> bool {
        self.reads.lock().unwrap().contains(peer)
    }
}

#[derive(Debug)]
struct Ear(mpsc::UnboundedReceiver<Heard<PublicKey>>);

impl Receiver for Ear {
    type Error = Infallible;
    type PublicKey = PublicKey;

    async fn recv(&mut self) -> Result<(PublicKey, IoBuf), Infallible> {
        loop {
            if let Heard::Message(message, _) = self.recv_stated().await? {
                return Ok(message);
            }
        }
    }

    async fn recv_stated(&mut self) -> Result<Heard<PublicKey>, Infallible> {
        match self.0.recv().await {
            Some(heard) => Ok(heard),
            None => std::future::pending().await,
        }
    }

    fn capacity(&self) -> NonZeroUsize {
        NZUsize!(64)
    }
}

struct End {
    sent: mpsc::UnboundedReceiver<Sent>,
    says: mpsc::UnboundedSender<Heard<PublicKey>>,
    reads: Arc<Mutex<BTreeSet<PublicKey>>>,
}

fn lane() -> ((Lane, Ear), End) {
    let (sender, sent) = mpsc::unbounded_channel();
    let (says, heard) = mpsc::unbounded_channel();
    let reads = Arc::<Mutex<BTreeSet<PublicKey>>>::default();
    let lane = Lane {
        sent: sender,
        reads: reads.clone(),
        tokens: Arc::default(),
    };
    ((lane, Ear(heard)), End { sent, says, reads })
}

impl End {
    async fn whole(&mut self) -> (BTreeSet<PublicKey>, Block) {
        let Sent { to, token, bytes } = self.sent.recv().await.unwrap();
        let Recipients::Some(to) = to else {
            panic!("{to:?} where each reader is named");
        };
        assert_eq!(token, None);
        (to.into_iter().collect(), Block::decode(bytes).unwrap())
    }

    async fn said(&mut self) -> (PublicKey, Token, Message) {
        let Sent { to, token, bytes } = self.sent.recv().await.unwrap();
        let Recipients::One(to) = to else {
            panic!("{to:?} where one member is told");
        };
        (to, token.unwrap(), Message::decode(bytes).unwrap())
    }

    fn says(&self, from: u64, message: &Message) {
        let message = (member(from), IoBuf::from(message.encode()));
        let _ = self.says.send(Heard::Message(message, Delivery::none()));
    }

    fn brings(&self, from: u64, block: &Digested<Block>) {
        let whole = (member(from), IoBuf::from(block.inner().encode()));
        let _ = self.says.send(Heard::Message(whole, Delivery::none()));
    }

    fn told(&self, fate: Fate<PublicKey>) {
        let _ = self.says.send(Heard::Fate(fate));
    }
}

/// The application of an engine nobody asks anything of but what the test asks itself.
#[derive(Clone)]
struct Application;

impl Automaton for Application {
    type Context = Proposing<Digest, PublicKey>;
    type Digest = Digest;

    async fn propose(&mut self, _: Self::Context) -> oneshot::Receiver<Digest> {
        oneshot::channel().1
    }

    async fn verify(&mut self, _: Self::Context, _: Digest) -> oneshot::Receiver<bool> {
        oneshot::channel().1
    }
}

impl CertifiableAutomaton for Application {
    async fn prepare(&mut self, _: Self::Context) -> oneshot::Receiver<Handoff<Digest>> {
        oneshot::channel().1
    }

    async fn certify(&mut self, _: Round, _: Digest) -> oneshot::Receiver<bool> {
        oneshot::channel().1
    }
}

/// The member under test, one of a network of these validators and [`FOLLOWERS`].
struct Tested {
    buffer: Mailbox,
    whole: End,
    lists: End,
    arrived: Arrived,
    makers: Makers,
    /// What the engine of the member's epoch asks its application by.
    engine: Naming<Application>,
    _running: Handle<()>,
}

async fn tested(context: &Ctx, me: u64, validators: &'static [u64]) -> Tested {
    let everyone = validators
        .iter()
        .chain(&FOLLOWERS)
        .map(|seed| member(*seed));
    let (network, oracle) = simulated::Network::new_with_peers(
        context.child("network"),
        simulated::Config {
            max_size: 1 << 20,
            disconnect_on_block: true,
            max_peers_per_set: NZUsize!(16),
            tracked_peer_sets: NZUsize!(1),
        },
        everyone.collect::<Vec<_>>(),
    )
    .await;
    network.start();
    let mesh = SimMesh::new(oracle, member(me), Quota::per_second(NZU32!(1024)));
    let (provider, blocker): (Manager<_, _>, Control<_, _>) = (mesh.provider(), mesh.blocker());
    let arrived = Arrived::default();
    let seats = Set::from_iter_dedup(members(validators));
    let roster = Roster::new(b"net".to_vec(), None, |_| None);
    roster.seat(0, seats.clone());
    let config = Config {
        me: member(me),
        provider,
        blocker,
        roster,
        arrived: arrived.clone(),
    };
    let ((whole, whole_end), (lists, lists_end)) = (lane(), lane());
    let (running, buffer) = start(context.child("tested"), config, Lanes { whole, lists });
    let makers = Makers::among(seats, Continuing::new(0, None));
    Tested {
        engine: Naming::new(Application, makers.clone(), buffer.clone()),
        makers,
        buffer,
        whole: whole_end,
        lists: lists_end,
        arrived,
        _running: running,
    }
}

impl Tested {
    fn read_lists(&self, seeds: &[u64]) {
        *self.lists.reads.lock().unwrap() = members(seeds);
    }

    /// The next view after `view` that this validator leads.
    fn led_by(&self, leader: u64, view: u64) -> u64 {
        let leads = |view: &u64| self.makers.of(round(*view)) == Some(&member(leader));
        (view + 1..).find(leads).unwrap()
    }

    /// The member's voter hears a view's leader propose the block.
    async fn verifies(&mut self, view: u64, block: &Digested<Block>) {
        let context = Proposing {
            round: round(view),
            leader: self.makers.of(round(view)).unwrap().clone(),
            parent: (View::new(view - 1), Digest::from([3; 32])),
        };
        self.engine.verify(context, block.digest()).await;
    }

    /// The member's voter hears that a view's validators voted for the block.
    async fn certifies(&mut self, view: u64, block: &Digested<Block>) {
        self.engine.certify(round(view), block.digest()).await;
    }

    /// What the member hands on of a view to the followers that are its own, where it is the last of
    /// two validators.
    async fn hands_on(&mut self, view: u64, block: &Digested<Block>) {
        let [_, mine] = shares(view, &[1, 2]).try_into().unwrap();
        assert!(!mine.is_empty());
        let handed = self.whole.whole().await;
        assert_eq!(handed, (mine, block.inner().clone()));
    }

    fn proposes(&self, view: u64, block: &Digested<Block>) {
        self.buffer
            .send(round(view), block.clone(), Recipients::All);
    }

    fn arrives(&self, bytes: &[u8]) -> Vec<Bytes> {
        let frames = bytes.iter().map(|byte| Bytes::from(frame(*byte)));
        frames.map(|frame| self.arrived.keep(frame)).collect()
    }

    /// Whether the block goes to every member whole.
    async fn sends_everyone(&mut self, round: Round, block: &Digested<Block>) -> bool {
        self.buffer.send(round, block.clone(), Recipients::All);
        let sent = self.whole.sent.recv().await.unwrap();
        assert_eq!(Block::decode(sent.bytes).unwrap(), *block.inner());
        matches!(sent.to, Recipients::All)
    }

    /// A whole block of this byte comes, which is read after all that was said of lists before it.
    async fn hears_all(&self, byte: u8) {
        let mark = block(&[byte]);
        self.whole.brings(1, &mark);
        self.waits_for(&mark).await;
    }

    async fn waits_for(&self, block: &Digested<Block>) -> Digested<Block> {
        let held = self.buffer.subscribe_by_digest(block.digest()).unwrap();
        held.await.unwrap()
    }
}

fn listed(view: u64, block: &Digested<Block>) -> Message {
    Message::List(List::of(round(view), block.digest(), block.inner()))
}

fn run<Testing: Future<Output = ()>>(test: impl FnOnce(Ctx) -> Testing) {
    deterministic::Runner::default().start(test);
}

/// Which followers each of these validators hands the block of `view` to.
fn shares(view: u64, validators: &[u64]) -> Vec<BTreeSet<PublicKey>> {
    let seats = Set::from_iter_dedup(members(validators));
    let everyone = members(validators).into_iter().chain(members(&FOLLOWERS));
    let everyone = Set::from_iter_dedup(everyone);
    let share = |seed: &u64| {
        let mine = member(*seed);
        hands_on(round(view), &seats, &everyone, |seat| *seat == mine)
    };
    validators
        .iter()
        .map(|seed| share(seed).into_iter().collect())
        .collect()
}

#[test]
fn the_followers_are_shared_out_among_the_validators_and_the_shares_go_round() {
    let validators = [1, 2, 3, 4];
    let mut handed: Vec<usize> = vec![0; validators.len()];
    for view in 0..4 {
        let shares = shares(view, &validators);
        let all: BTreeSet<_> = shares.iter().flatten().cloned().collect();
        assert_eq!(all, members(&FOLLOWERS));
        let copies: usize = shares.iter().map(BTreeSet::len).sum();
        assert_eq!(copies, FOLLOWERS.len(), "nobody is handed it twice");
        for (handed, share) in handed.iter_mut().zip(&shares) {
            *handed += share.len();
        }
    }
    assert_eq!(handed, [3, 3, 3, 3]);
}

#[test]
fn a_block_goes_as_its_list_to_who_reads_lists_and_whole_to_the_rest() {
    run(|context| async move {
        const VALIDATORS: &[u64] = &[1, 2, 3];
        let mut maker = tested(&context, 1, VALIDATORS).await;
        let block = block(&[1, 2, 3]);
        maker.read_lists(&[2]);
        maker.proposes(5, &block);
        let (to, _, message) = maker.lists.said().await;
        assert_eq!((to, message), (member(2), listed(5, &block)));
        let [mine, _, theirs] = shares(5, VALIDATORS).try_into().unwrap();
        let mut whole: BTreeSet<PublicKey> = mine.union(&theirs).cloned().collect();
        whole.insert(member(3));
        let sent = maker.whole.whole().await;
        assert_eq!(sent, (whole, block.inner().clone()));

        maker.read_lists(&[2, 3]);
        maker.proposes(6, &block);
        let readers = [maker.lists.said().await.0, maker.lists.said().await.0];
        assert_eq!(BTreeSet::from(readers), members(&[2, 3]));
        let mine = &shares(6, VALIDATORS)[0];
        assert_eq!(maker.whole.whole().await.0, *mine);
    });
}

#[test]
fn a_block_goes_whole_to_everyone_where_nobody_reads_lists_or_the_list_is_no_shorter() {
    run(|context| async move {
        let mut maker = tested(&context, 1, &[1, 2]).await;
        assert!(maker.sends_everyone(round(1), &block(&[1])).await);
        maker.read_lists(&[2]);
        assert!(maker.sends_everyone(round(2), &block(&[])).await);
        let with_no_roster = Round::new(Epoch::new(1), View::new(3));
        let block = block(&[1, 2]);
        assert!(maker.sends_everyone(with_no_roster, &block).await);
        assert!(maker.lists.sent.try_recv().is_err());
    });
}

#[test]
fn a_validator_that_was_handed_every_frame_has_the_block_with_its_list_and_asks_nothing() {
    run(|context| async move {
        let mut validator = tested(&context, 2, &[1, 2]).await;
        validator.read_lists(&[1]);
        let block = block(&[1, 2]);
        let _kept = validator.arrives(&[1, 2]);
        validator.lists.says(1, &listed(3, &block));
        assert_eq!(validator.waits_for(&block).await.inner(), block.inner());
        assert!(validator.lists.sent.try_recv().is_err());
    });
}

#[test]
fn a_block_is_handed_on_once_when_consensus_names_it_and_its_leader_has_listed_it() {
    run(|context| async move {
        let mut validator = tested(&context, 2, &[1, 2]).await;
        let blocks = [block(&[1]), block(&[2]), block(&[3])];
        let _kept = validator.arrives(&[1, 2, 3]);
        let heard_first = validator.led_by(1, 0);
        validator.lists.says(1, &listed(heard_first, &blocks[0]));
        validator.hears_all(101).await;
        validator.verifies(heard_first, &blocks[0]).await;
        validator.hands_on(heard_first, &blocks[0]).await;
        validator.certifies(heard_first, &blocks[0]).await;
        validator.lists.says(1, &listed(heard_first, &blocks[0]));

        let named_first = validator.led_by(1, heard_first);
        validator.verifies(named_first, &blocks[1]).await;
        validator.certifies(named_first, &blocks[1]).await;
        validator.lists.says(1, &listed(named_first, &blocks[1]));
        validator.hands_on(named_first, &blocks[1]).await;

        let certified = validator.led_by(1, named_first);
        validator.lists.says(1, &listed(certified, &blocks[2]));
        validator.certifies(certified, &blocks[2]).await;
        validator.hands_on(certified, &blocks[2]).await;
    });
}

#[test]
fn a_block_nobody_proposed_is_handed_to_nobody_whoever_lists_it_and_however_often() {
    run(|context| async move {
        let mut validator = tested(&context, 3, &[1, 2, 3]).await;
        validator.read_lists(&[1, 2]);
        let (proposed, made_up) = (block(&[1, 2]), block(&[2, 1]));
        let _kept = validator.arrives(&[1, 2]);
        let view = validator.led_by(1, 0);
        let next = validator.led_by(1, view);
        validator.whole.brings(1, &proposed);
        validator.waits_for(&proposed).await;
        for from in [2, FOLLOWERS[0]] {
            for view in [view, next] {
                validator.lists.says(from, &listed(view, &proposed));
                validator.lists.says(from, &listed(view, &made_up));
            }
        }
        validator.lists.says(1, &listed(next, &made_up));
        validator.verifies(view, &proposed).await;
        validator.certifies(view, &proposed).await;
        validator.hears_all(101).await;
        validator.buffer.find_by_digest(made_up.digest()).await;
        assert!(validator.whole.sent.try_recv().is_err());
    });
}

#[test]
fn what_a_member_with_no_seat_says_of_a_block_is_passed_over() {
    run(|context| async move {
        let mut maker = tested(&context, 1, &[1, 2]).await;
        let follower = FOLLOWERS[0];
        maker.read_lists(&[2, follower]);
        let _kept = maker.arrives(&[1, 2]);
        let theirs = block(&[1, 2]);
        maker.lists.says(follower, &listed(4, &theirs));
        maker.hears_all(101).await;
        let held = maker.buffer.find_by_digest(theirs.digest()).await;
        assert!(held.is_none());
        let mine = block(&[3]);
        maker.proposes(5, &mine);
        maker.lists.said().await;
        let ask = Message::Ask(Ask {
            id: mine.digest(),
            places: vec![0],
        });
        maker.lists.says(follower, &ask);
        maker.lists.says(2, &ask);
        assert_eq!(maker.lists.said().await.0, member(2));
    });
}

#[test]
fn a_maker_answers_for_a_block_it_listed_and_for_no_other_it_holds() {
    run(|context| async move {
        let mut maker = tested(&context, 1, &[1, 2]).await;
        maker.read_lists(&[2]);
        let theirs = block(&[1]);
        maker.whole.brings(2, &theirs);
        maker.waits_for(&theirs).await;
        let asked = Ask {
            id: theirs.digest(),
            places: vec![0],
        };
        maker.lists.says(2, &Message::Ask(asked));
        let none = Message::Answer(Answer {
            id: theirs.digest(),
            frames: Vec::new(),
        });
        assert_eq!(maker.lists.said().await.2, none);
    });
}

#[test]
fn a_missing_frame_is_asked_of_the_maker_and_its_answer_makes_the_block() {
    run(|context| async move {
        let mut maker = tested(&context, 1, &[1, 2]).await;
        let mut validator = tested(&context.child("other"), 2, &[1, 2]).await;
        maker.read_lists(&[2]);
        validator.read_lists(&[1]);
        let block = block(&[1, 2, 3]);
        let _kept = validator.arrives(&[1, 3]);
        maker.proposes(4, &block);
        let (_, _, list) = maker.lists.said().await;
        validator.lists.says(1, &list);
        let (to, _, ask) = validator.lists.said().await;
        let places = Message::Ask(Ask {
            id: block.digest(),
            places: vec![1],
        });
        assert_eq!((to, &ask), (member(1), &places));
        maker.lists.says(2, &ask);
        let (to, _, answer) = maker.lists.said().await;
        assert_eq!(to, member(2));
        validator.lists.says(1, &answer);
        assert_eq!(validator.waits_for(&block).await.inner(), block.inner());
    });
}

#[test]
fn a_frame_that_comes_late_from_the_member_that_took_it_makes_the_block_too() {
    run(|context| async move {
        let mut validator = tested(&context, 2, &[1, 2]).await;
        validator.read_lists(&[1]);
        let block = block(&[1, 2]);
        let mut kept = validator.arrives(&[1]);
        validator.lists.says(1, &listed(4, &block));
        validator.lists.said().await;
        kept.extend(validator.arrives(&[2]));
        assert_eq!(validator.waits_for(&block).await.inner(), block.inner());
    });
}

#[test]
fn a_maker_that_holds_the_block_no_more_says_so_and_the_wait_stays_open_for_the_whole() {
    run(|context| async move {
        let mut maker = tested(&context, 1, &[1, 2]).await;
        let mut validator = tested(&context.child("other"), 2, &[1, 2]).await;
        maker.read_lists(&[2]);
        validator.read_lists(&[1]);
        let block = block(&[1, 2]);
        validator.lists.says(1, &listed(4, &block));
        let (_, _, ask) = validator.lists.said().await;
        maker.lists.says(2, &ask);
        let (_, _, answer) = maker.lists.said().await;
        let none = Message::Answer(Answer {
            id: block.digest(),
            frames: Vec::new(),
        });
        assert_eq!(answer, none);
        validator.lists.says(1, &answer);
        validator.hears_all(103).await;
        let held = validator.buffer.find_by_digest(block.digest()).await;
        assert!(held.is_none());
        validator.whole.brings(1, &block);
        assert_eq!(validator.waits_for(&block).await.inner(), block.inner());
    });
}

#[test]
fn what_a_maker_did_not_read_or_answer_it_is_asked_once_it_gives_credit_on_its_next_link() {
    run(|context| async move {
        let maker = member(1);
        let credited = |link| Fate::Credited {
            peer: maker.clone(),
            link,
            amount: 1,
        };
        let mut validator = tested(&context, 2, &[1, 2]).await;
        validator.lists.says(1, &listed(4, &block(&[1, 2])));
        validator.hears_all(101).await;
        validator.read_lists(&[1]);
        validator.lists.told(credited(0));
        let (_, token, first) = validator.lists.said().await;
        validator.read_lists(&[]);
        validator.lists.told(Fate::Queued {
            peer: maker.clone(),
            token,
            link: 0,
        });
        validator.lists.told(Fate::Ended {
            peer: maker.clone(),
            link: 0,
        });
        validator.hears_all(102).await;
        validator.read_lists(&[1]);
        validator.lists.told(credited(1));
        assert_eq!(validator.lists.said().await.2, first);
    });
}
