//! How a proposed block reaches the other members. The epoch's validators were handed almost all it
//! carries before it was made, so each of them that reads lists is sent the list of its frames, puts
//! the block together from what has arrived here, and asks the sender for the rest. Everybody else is
//! sent the block whole: one that reads no lists by the block's maker, and the followers by the
//! validators, who share them out among themselves. A validator hands on what consensus names as a
//! round's proposal, once a round, and nothing on its sender's word. Only a whole block whose bytes
//! hash to its id is ever handed to the marshal.
mod cache;
mod lists;
mod message;

use std::collections::BTreeMap;

use chain_frame::block::{Block, Digest};
use clock::Context;
use commonware_codec::{Decode as _, Encode as _, EncodeSize as _};
use commonware_consensus::marshal::core::Buffer;
use commonware_consensus::marshal::standard::Standard;
use commonware_consensus::types::Round;
use commonware_cryptography::ed25519::PublicKey;
use commonware_cryptography::{Digested, Digestible as _};
use commonware_macros::select_loop;
use commonware_p2p::utils::codec::WrappedBackgroundReceiver;
use commonware_p2p::{Blocker, Heard, Provider, Receiver, Recipients, Sender};
use commonware_parallel::Sequential;
use commonware_runtime::Handle;
use commonware_utils::channel::oneshot;
use commonware_utils::ordered::Set;
use tokio::sync::mpsc;

use crate::arrived::Arrived;
use crate::roster::Roster;
use cache::Cache;
use lists::{Lists, Step};
use message::{Answer, Ask, List, Message};

/// How many of the newest blocks are held of each member, how many of its lists are put together, and
/// of how many of the newest rounds it is known what consensus named.
const ROOM: usize = 16;

pub(crate) struct Lanes<S, R> {
    pub(crate) whole: (S, R),
    pub(crate) lists: (S, R),
}

pub(crate) struct Config<P, B> {
    pub(crate) me: PublicKey,
    pub(crate) provider: P,
    pub(crate) blocker: B,
    pub(crate) roster: Roster,
    pub(crate) arrived: Arrived,
}

/// What consensus names as a round's proposal.
#[derive(Clone, Debug)]
pub(crate) struct Proposed {
    pub(crate) round: Round,
    pub(crate) leader: PublicKey,
    pub(crate) id: Digest,
}

enum Request {
    Proposed(Proposed),
    Send {
        round: Round,
        block: Digested<Block>,
        recipients: Box<Recipients<PublicKey>>,
    },
    Find {
        id: Digest,
        found: oneshot::Sender<Option<Digested<Block>>>,
    },
    Wait {
        id: Digest,
        held: oneshot::Sender<Digested<Block>>,
    },
}

#[derive(Clone)]
pub(crate) struct Mailbox(mpsc::UnboundedSender<Request>);

impl Mailbox {
    pub(crate) fn proposed(&self, proposed: Proposed) {
        let _ = self.0.send(Request::Proposed(proposed));
    }
}

impl Buffer<Standard<Block>> for Mailbox {
    type PublicKey = PublicKey;

    async fn find_by_digest(&self, id: Digest) -> Option<Digested<Block>> {
        let (found, answer) = oneshot::channel();
        let _ = self.0.send(Request::Find { id, found });
        answer.await.ok().flatten()
    }

    async fn find_by_commitment(&self, id: Digest) -> Option<Digested<Block>> {
        self.find_by_digest(id).await
    }

    fn subscribe_by_digest(&self, id: Digest) -> Option<oneshot::Receiver<Digested<Block>>> {
        let (held, waiting) = oneshot::channel();
        let _ = self.0.send(Request::Wait { id, held });
        Some(waiting)
    }

    fn subscribe_by_commitment(&self, id: Digest) -> Option<oneshot::Receiver<Digested<Block>>> {
        self.subscribe_by_digest(id)
    }

    fn send(&self, round: Round, block: Digested<Block>, recipients: Recipients<PublicKey>) {
        let _ = self.0.send(Request::Send {
            round,
            block,
            recipients: Box::new(recipients),
        });
    }
}

pub(crate) fn start<E, S, R, P, B>(
    context: E,
    config: Config<P, B>,
    lanes: Lanes<S, R>,
) -> (Handle<()>, Mailbox)
where
    E: Context,
    S: Sender<PublicKey = PublicKey>,
    R: Receiver<PublicKey = PublicKey>,
    P: Provider<PublicKey = PublicKey>,
    B: Blocker<PublicKey = PublicKey>,
{
    let (mailbox, requests) = mpsc::unbounded_channel();
    let Lanes {
        whole: (whole, blocks),
        lists: (listed, heard),
    } = lanes;
    let proposals = Proposals {
        me: config.me,
        roster: config.roster,
        whole,
        listed,
        cache: Cache::new(ROOM),
        lists: Lists::new(config.arrived.clone(), ROOM),
        arrived: config.arrived,
        named: BTreeMap::new(),
        waiting: BTreeMap::new(),
    };
    let (provider, blocker) = (config.provider, config.blocker);
    let running = context
        .spawn(move |context| proposals.run(context, requests, provider, blocker, blocks, heard));
    (running, Mailbox(mailbox))
}

struct Proposals<S> {
    me: PublicKey,
    roster: Roster,
    whole: S,
    listed: S,
    cache: Cache,
    lists: Lists,
    arrived: Arrived,
    /// What consensus named in each round, or nothing once this node handed it on.
    named: BTreeMap<Round, Option<Proposed>>,
    waiting: BTreeMap<Digest, Vec<oneshot::Sender<Digested<Block>>>>,
}

impl<S: Sender<PublicKey = PublicKey>> Proposals<S> {
    async fn run<E, R, P, B>(
        mut self,
        context: E,
        mut requests: mpsc::UnboundedReceiver<Request>,
        mut provider: P,
        blocker: B,
        blocks: R,
        mut heard: R,
    ) where
        E: Context,
        R: Receiver<PublicKey = PublicKey>,
        P: Provider<PublicKey = PublicKey>,
        B: Blocker<PublicKey = PublicKey>,
    {
        let mut arriving = self.arrived.told();
        let ingress = context.child("ingress");
        let (decoding, mut decoded) = WrappedBackgroundReceiver::<_, _, _, _, Block, _>::new(
            ingress,
            blocks,
            (),
            blocker,
            Sequential,
        );
        decoding.start();
        let mut members = provider.subscribe().await;
        select_loop! {
            context,
            on_start => {
                self.waiting.retain(|_, waiting| {
                    waiting.retain(|held| !held.is_closed());
                    !waiting.is_empty()
                });
            },
            on_stopped => {},
            Some(update) = members.recv() else break => {
                self.lists.track(&update.all.primary);
                self.cache.track(update.all.primary);
            },
            Some(request) = requests.recv() else break => self.requested(request),
            Some((name, frame)) = arriving.recv() else break => {
                let steps = self.lists.arrived(name, &frame);
                self.perform(steps);
            },
            Ok(heard) = heard.recv_stated() else break => self.heard(heard),
            Some((from, block)) = decoded.recv() else break => {
                let block = Digested::compute(block, &Sequential).await;
                self.holds(&from, &block, None);
            },
        }
    }

    fn requested(&mut self, request: Request) {
        match request {
            Request::Proposed(proposed) => self.proposed(proposed),
            Request::Send {
                round,
                block,
                recipients,
            } => self.send(round, &block, *recipients),
            Request::Find { id, found } => {
                let _ = found.send(self.cache.get(&id).cloned());
            }
            Request::Wait { id, held } => match self.cache.get(&id).cloned() {
                Some(block) => {
                    let _ = held.send(block);
                }
                None => self.waiting.entry(id).or_default().push(held),
            },
        }
    }

    fn heard(&mut self, heard: Heard<PublicKey>) {
        let (from, message) = match heard {
            Heard::Fate(fate) => {
                let steps = self.lists.told(&fate);
                return self.perform(steps);
            }
            Heard::Message((from, message), _) => (from, message),
        };
        if !self.roster.seats(&from) {
            return tracing::debug!(
                target: "ducktape::consensus",
                event = "block_message_refused",
                %from,
                reason = "no_validator",
                "a member with no seat said something of a block, which is between validators"
            );
        }
        match Message::decode_cfg(message, &()) {
            Ok(Message::List(list)) => self.listed(from, list),
            Ok(Message::Ask(ask)) => self.answer(from, &ask),
            Ok(Message::Answer(answer)) => {
                for frame in answer.frames {
                    self.arrived.keep(frame);
                }
                self.lists.answered(&from, &answer.id);
            }
            Err(error) => tracing::debug!(
                target: "ducktape::consensus",
                event = "block_message_unread",
                %from,
                %error,
                "a member said something of a block that this build does not read"
            ),
        }
    }

    /// Keeps `block` as one of `from`'s newest, with the round it was listed in where it was, and hands
    /// it to whoever waits for it.
    fn holds(&mut self, from: &PublicKey, block: &Digested<Block>, listed: Option<Round>) {
        for held in self.waiting.remove(&block.digest()).into_iter().flatten() {
            let _ = held.send(block.clone());
        }
        self.cache.insert(from, block, listed);
    }

    fn send(&mut self, round: Round, block: &Digested<Block>, recipients: Recipients<PublicKey>) {
        let me = self.me.clone();
        if !matches!(recipients, Recipients::All) {
            self.holds(&me, block, None);
            return self.send_whole(block, recipients);
        }
        let listed = self.send_list(round, block);
        self.holds(&me, block, (!listed.is_empty()).then_some(round));
        let recipients = match listed.is_empty() {
            true => recipients,
            false => Recipients::Some(self.unlisted(round, &listed)),
        };
        self.send_whole(block, recipients);
        self.keep(round, None);
    }

    /// Sends the list of `block` to the epoch's validators that read lists, and answers who they are:
    /// nobody where the block is no longer than its list.
    fn send_list(&mut self, round: Round, block: &Digested<Block>) -> Vec<PublicKey> {
        let seats = self.roster.seated(round.epoch().get()).unwrap_or_default();
        let mut readers: Vec<PublicKey> = (seats.iter())
            .filter(|seat| **seat != self.me)
            .filter(|seat| self.listed.states(seat))
            .cloned()
            .collect();
        if readers.is_empty() {
            return readers;
        }
        let list = List::of(round, block.digest(), block.inner());
        let list = Message::List(list).encode();
        if list.len() >= block.inner().encode_size() {
            return Vec::new();
        }
        readers.retain(|reader| {
            let sent = self.listed.send_stated(reader.clone(), list.clone(), false);
            sent.is_ok()
        });
        readers
    }

    /// Whom the maker of a block sends it whole: every validator it sent no list, and the followers
    /// those would have handed it to.
    fn unlisted(&self, round: Round, listed: &[PublicKey]) -> Vec<PublicKey> {
        let seats = self.roster.seated(round.epoch().get()).unwrap_or_default();
        let sent_none = |seat: &PublicKey| !listed.contains(seat);
        let validators = seats
            .iter()
            .filter(|seat| **seat != self.me && sent_none(seat));
        let followers = hands_on(round, &seats, self.cache.members(), sent_none);
        validators.cloned().chain(followers).collect()
    }

    fn send_whole(&mut self, block: &Digested<Block>, recipients: Recipients<PublicKey>) {
        let nobody = matches!(&recipients, Recipients::Some(some) if some.is_empty());
        if !nobody {
            self.whole.send(recipients, block.inner().encode(), false);
        }
    }

    fn listed(&mut self, from: PublicKey, list: List) {
        if let Some(block) = self.cache.get(&list.id).cloned() {
            return self.built(&from, list.round, &block);
        }
        let steps = self.lists.listed(from, list);
        self.perform(steps);
    }

    fn perform(&mut self, steps: Vec<Step>) {
        for step in steps {
            match step {
                Step::Ask { list, of, ask } => {
                    let ask = Message::Ask(ask).encode();
                    match self.listed.send_stated(of, ask, false) {
                        Ok(token) => self.lists.sent(list, token),
                        Err(_) => self.lists.unsent(list),
                    }
                }
                Step::Built { from, round, block } => self.built(&from, round, &block),
            }
        }
    }

    fn built(&mut self, from: &PublicKey, round: Round, block: &Digested<Block>) {
        self.holds(from, block, Some(round));
        self.hand_on(round);
    }

    /// The newest word on a round holds, since a certificate may name another block than its leader
    /// proposed here.
    fn proposed(&mut self, proposed: Proposed) {
        let round = proposed.round;
        let handed_on = matches!(self.named.get(&round), Some(None));
        if handed_on {
            return;
        }
        self.keep(round, Some(proposed));
        self.hand_on(round);
    }

    fn keep(&mut self, round: Round, named: Option<Proposed>) {
        self.named.insert(round, named);
        if self.named.len() > ROOM {
            self.named.pop_first();
        }
    }

    /// Hands the block of `round` whole to the followers that are this node's, once. It does so when
    /// consensus has named the block and its leader has listed it here, since a leader leaves a
    /// validator's followers to it by sending it the list.
    fn hand_on(&mut self, round: Round) {
        let Some(Some(proposed)) = self.named.get(&round) else {
            return;
        };
        let listed = self.cache.listed(&proposed.leader, &proposed.id);
        let Some((_, block)) = listed.filter(|(listed_in, _)| *listed_in == round) else {
            return;
        };
        let block = block.clone();
        self.keep(round, None);
        let seats = self.roster.seated(round.epoch().get()).unwrap_or_default();
        let mine = |seat: &PublicKey| *seat == self.me;
        let followers = hands_on(round, &seats, self.cache.members(), mine);
        self.send_whole(&block, Recipients::Some(followers));
    }

    /// Answers for a block this node listed, and for no other it holds.
    fn answer(&mut self, from: PublicKey, ask: &Ask) {
        let listed = self.cache.listed(&self.me, &ask.id);
        let frames = listed.map(|(_, block)| ask.of(block.inner()));
        let answer = Message::Answer(Answer {
            id: ask.id,
            frames: frames.unwrap_or_default(),
        });
        let _ = self.listed.send_stated(from, answer.encode(), false);
    }
}

/// The followers that `whose` seats hand the block of `round` to. Every member reckons the same turns:
/// the seats take the followers one after another, and each view begins at the next seat, so in time
/// each has handed on as much as any other.
fn hands_on(
    round: Round,
    seats: &Set<PublicKey>,
    members: &Set<PublicKey>,
    whose: impl Fn(&PublicKey) -> bool,
) -> Vec<PublicKey> {
    let first = round.view().get() % (seats.len().max(1) as u64);
    let turns = seats.iter().cycle().skip(first as usize);
    let followers = members
        .iter()
        .filter(|member| seats.position(member).is_none());
    followers
        .zip(turns)
        .filter(|(_, seat)| whose(seat))
        .map(|(follower, _)| follower.clone())
        .collect()
}

#[cfg(test)]
mod tests;
