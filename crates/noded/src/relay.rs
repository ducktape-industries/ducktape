// The frame relay: the pool hands the epoch's validators every frame a client gave this node, each
// from where its link stands. What members hand over here is checked, each member's in a line of its
// own, and goes to this node's own pool. docs/reference.md, "Use a network", tells the whole of it.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::pin::pin;
use std::sync::Arc;

use abi::Refusal;
use bytes::Bytes;
use commonware_cryptography::ed25519::PublicKey;
use commonware_p2p::authenticated::lookup::Receiver;
use commonware_p2p::{
    Delivery, Fate, Heard, LimitedSender, Link, Receiver as _, Recipients, Sender as _, Token,
};
use commonware_utils::{Faults as _, N3f1};
use futures::stream::{self, Stream};
use futures::{FutureExt as _, StreamExt as _};
use host::{Submission, SubmissionId};
use node::pool::{Held, Place, Pool};
use node::{Checked, Taken};
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::mesh::{RELAYED, Relaying};
use crate::turns::Party;
use crate::{Context, Daemon, Error};

/// What a member said on its link of the room it has for frames.
#[derive(Clone, Copy)]
enum Room {
    /// Nothing yet. The link carries frames plain, nothing tells what becomes of them, and all that are
    /// still held go again with the first room.
    Unsaid,
    /// It takes so many more, and tells what it read.
    For(u64),
}

/// What one validator is handed over the link it has, each frame by the number the pool gave it.
struct Line {
    link: Link,
    room: Room,
    /// The number of the next frame a client gives that is not lined up here.
    next: u64,
    waiting: BTreeMap<Place, u64>,
    handed: HashMap<Token, Handed>,
    /// What went on the link and its reader has not read, in the order it reads them.
    unread: VecDeque<Token>,
    /// What its pool had no room for.
    refused: Vec<u64>,
    names: Names,
}

struct Handed {
    given: u64,
    read: bool,
}

/// What a validator is told of the frames it has read here.
#[derive(Default)]
struct Names {
    room: u64,
    /// The frames that too few of the others have read.
    early: HashSet<u64>,
    /// Those a quorum has, to be named with the next message there is room for.
    due: Vec<u64>,
}

impl Line {
    fn over(link: Link) -> Line {
        Line {
            link,
            room: Room::Unsaid,
            next: 0,
            waiting: BTreeMap::new(),
            handed: HashMap::new(),
            unread: VecDeque::new(),
            refused: Vec::new(),
            names: Names::default(),
        }
    }

    fn tells(&self) -> bool {
        matches!(self.room, Room::For(_))
    }

    fn give_room(&mut self, amount: u64) {
        let room = match self.room {
            Room::Unsaid => {
                self.next = 0;
                0
            }
            Room::For(room) => room,
        };
        self.room = Room::For(room.saturating_add(amount));
    }

    fn wait(&mut self, held: &Held<Party>) {
        if let Some((place, given)) = held.place().zip(held.given()) {
            self.waiting.insert(place, given);
        }
    }

    /// Takes what there is room to hand: all that wait as clients gave them, or where they are more
    /// than that, the first in the pool's turns.
    fn next<'a>(&mut self, pool: &'a Pool<Party>) -> Vec<(u64, &'a Held<Party>)> {
        let Room::For(room) = &mut self.room else {
            return Vec::new();
        };
        let most = usize::try_from(*room).unwrap_or(usize::MAX);
        let mut next = Vec::new();
        while next.len() < most {
            let Some((_, given)) = self.waiting.pop_first() else {
                break;
            };
            next.extend(pool.given(given).map(|held| (given, held)));
        }
        *room -= next.len() as u64;
        if self.waiting.is_empty() {
            next.sort_unstable_by_key(|(given, _)| *given);
        }
        next
    }

    /// The frames its reader has read now that it gives room for `amount` more, which it does once for
    /// each it read.
    fn read_with(&mut self, amount: u64) -> Vec<u64> {
        let read = usize::try_from(amount).unwrap_or(usize::MAX);
        let read = read.min(self.unread.len());
        let mut given = Vec::new();
        for token in self.unread.drain(..read) {
            if let Some(handed) = self.handed.get_mut(&token) {
                handed.read = true;
                given.push(handed.given);
            }
        }
        given
    }

    fn all_read(&self) -> impl Iterator<Item = u64> + '_ {
        let read = self.handed.values().filter(|handed| handed.read);
        read.map(|handed| handed.given)
    }
}

pub struct Relay<S> {
    me: PublicKey,
    frames: S,
    names: S,
    /// The validators beside this node, and how many of them a quorum needs.
    validators: Vec<PublicKey>,
    others_of_a_quorum: usize,
    lines: HashMap<PublicKey, Line>,
    /// How many of `validators` have read each frame clients gave here.
    readers: HashMap<u64, usize>,
    /// The block the pool stood at when frames were last handed out.
    applied: u64,
    /// The frames a member handed over here and has not named, by that member.
    unnamed: HashMap<SubmissionId, PublicKey>,
}

impl<S: LimitedSender<PublicKey = PublicKey>> Relay<S> {
    pub fn new(me: PublicKey, frames: S, names: S, validators: &[PublicKey]) -> Relay<S> {
        let mut relay = Relay {
            me,
            frames,
            names,
            validators: Vec::new(),
            others_of_a_quorum: 0,
            lines: HashMap::new(),
            readers: HashMap::new(),
            applied: 0,
            unnamed: HashMap::new(),
        };
        relay.seat(validators);
        relay
    }

    pub fn me(&self) -> &PublicKey {
        &self.me
    }

    pub fn seat(&mut self, validators: &[PublicKey]) {
        let others = validators.iter().filter(|key| **key != self.me);
        self.validators = others.cloned().collect();
        let quorum = N3f1::quorum(validators.len().max(1)) as usize;
        let this_node = usize::from(validators.contains(&self.me));
        self.others_of_a_quorum = quorum - this_node;
        self.readers.clear();
        let seated = self.validators.iter();
        for given in seated
            .filter_map(|key| self.lines.get(key))
            .flat_map(Line::all_read)
        {
            *self.readers.entry(given).or_default() += 1;
        }
        self.name_what_is_held();
    }

    /// How many others have to have a frame for a quorum to have it, as far as their links tell: a
    /// validator whose link tells nothing keeps no frame waiting.
    fn enough(&self) -> usize {
        let tells = |key: &&PublicKey| self.lines.get(*key).is_some_and(Line::tells);
        let telling = self.validators.iter().filter(tells).count();
        self.others_of_a_quorum.min(telling)
    }

    /// Which frames a quorum holds. Of one a client gave here the validators' links tell, and of one a
    /// member handed over, that member. One that names nothing, as a build from before it could, is
    /// taken to have handed its frames to all, and so is one whose link ended before it named them:
    /// nobody else would.
    pub fn others_hold(&self) -> impl Fn(&Held<Party>) -> bool + '_ {
        let enough = self.enough();
        let has_enough = move |given: u64| {
            let readers = self.readers.get(&given);
            readers.is_some_and(|readers| *readers >= enough)
        };
        move |held| {
            let is_held = match held.given() {
                Some(given) => has_enough(given),
                None => !self.unnamed.contains_key(&held.id),
            };
            enough == 0 || is_held
        }
    }

    /// The pool took a frame `giver` handed over, which it did not hold.
    pub fn took(&mut self, id: SubmissionId, giver: PublicKey) {
        if self.names.states(&giver) {
            self.unnamed.insert(id, giver);
        }
    }

    /// A member says that a quorum holds these frames.
    pub fn named(&mut self, names: &[u8]) {
        let (names, _) = names.as_chunks::<{ size_of::<SubmissionId>() }>();
        for id in names {
            self.unnamed.remove(id);
        }
    }

    pub fn hear(&mut self, fate: Fate<PublicKey>) {
        match fate {
            Fate::Credited { peer, link, amount } => self.credited(&peer, link, amount),
            Fate::Ended { peer, link } => self.ended(&peer, link),
            Fate::Refused { peer, token, .. } => self.refused(&peer, token),
            Fate::Queued { peer, token, link } => self.queued(&peer, token, link),
            Fate::Linked { peer, link } => self.linked(&peer, link),
        }
    }

    /// What became of the names. Those a link did not bring are nobody's loss: a member whose link
    /// ended waits for none.
    pub fn hear_of_names(&mut self, fate: Fate<PublicKey>) {
        match fate {
            Fate::Credited { peer, link, amount } => {
                if let Some(line) = self.line_over(&peer, link) {
                    line.names.room = line.names.room.saturating_add(amount);
                }
            }
            Fate::Ended { peer, link } => self.ended(&peer, link),
            Fate::Linked { .. } | Fate::Refused { .. } | Fate::Queued { .. } => {}
        }
    }

    fn linked(&mut self, peer: &PublicKey, link: Link) {
        self.line_over(peer, link);
    }

    fn line_over(&mut self, peer: &PublicKey, link: Link) -> Option<&mut Line> {
        let newest = self.lines.get(peer).map(|line| line.link);
        if newest.is_some_and(|newest| link < newest) {
            return None;
        }
        if newest != Some(link) {
            self.forget(peer);
        }
        let line = self.lines.entry(peer.clone());
        Some(line.or_insert_with(|| Line::over(link)))
    }

    /// A frame handed before this node heard of a link's start may have gone on it too, so what was
    /// read is told by what went on the link and not by what was handed since.
    fn credited(&mut self, peer: &PublicKey, link: Link, amount: u64) {
        let Some(line) = self.line_over(peer, link) else {
            return;
        };
        line.give_room(amount);
        let read = line.read_with(amount);
        line.names.early.extend(&read);
        if !self.validators.contains(peer) {
            return;
        }
        let enough = self.enough();
        for given in read {
            let readers = self.readers.entry(given).or_default();
            *readers += 1;
            if *readers >= enough {
                self.name(given);
            }
        }
    }

    /// Has each that read this frame told that a quorum holds it, once.
    fn name(&mut self, given: u64) {
        for line in self.lines.values_mut() {
            if line.names.early.remove(&given) {
                line.names.due.push(given);
            }
        }
    }

    /// Fewer readers may be enough once a link tells nothing any more or other validators sit.
    fn name_what_is_held(&mut self) {
        let enough = self.enough();
        let held = self
            .readers
            .iter()
            .filter(|(_, readers)| **readers >= enough);
        let held: Vec<u64> = held.map(|(given, _)| *given).collect();
        for given in held {
            self.name(given);
        }
    }

    fn queued(&mut self, peer: &PublicKey, token: Token, link: Link) {
        let line = self.lines.get_mut(peer);
        if let Some(line) = line.filter(|line| line.link == link) {
            line.unread.push_back(token);
        }
    }

    fn ended(&mut self, peer: &PublicKey, link: Link) {
        let current = self.lines.get(peer).is_some_and(|line| line.link == link);
        if current {
            self.forget(peer);
        }
    }

    fn forget(&mut self, peer: &PublicKey) {
        let Some(line) = self.lines.remove(peer) else {
            return;
        };
        self.unnamed.retain(|_, giver| giver != peer);
        self.lost(peer, line.all_read());
        self.name_what_is_held();
    }

    fn refused(&mut self, peer: &PublicKey, token: Token) {
        let Some(line) = self.lines.get_mut(peer) else {
            return;
        };
        let Some(handed) = line.handed.remove(&token) else {
            return;
        };
        line.refused.push(handed.given);
        line.names.early.remove(&handed.given);
        if handed.read {
            self.lost(peer, [handed.given]);
        }
    }

    /// `peer` has these frames no more, though it read them.
    fn lost(&mut self, peer: &PublicKey, frames: impl IntoIterator<Item = u64>) {
        if !self.validators.contains(peer) {
            return;
        }
        for given in frames {
            if let Some(readers) = self.readers.get_mut(&given) {
                *readers -= 1;
            }
        }
    }

    /// Hands each validator what it has room for of what `pool` holds over the block at `applied`.
    pub fn send(&mut self, pool: &Pool<Party>, applied: u64) {
        if applied > self.applied {
            self.applied = applied;
            self.offer_again(pool);
        }
        for validator in self.validators.clone() {
            self.hand(&validator, pool);
        }
        self.send_names(pool);
    }

    pub fn send_to(&mut self, peer: &PublicKey, pool: &Pool<Party>) {
        if self.validators.contains(peer) {
            self.hand(peer, pool);
        }
        self.send_names(pool);
    }

    /// Only a block makes room in a validator's pool, and what it carried is offered to nobody.
    fn offer_again(&mut self, pool: &Pool<Party>) {
        let is_held = |given: u64| pool.given(given).is_some();
        for line in self.lines.values_mut() {
            line.waiting.retain(|_, given| is_held(*given));
            line.handed.retain(|_, handed| is_held(handed.given));
            line.names.early.retain(|given| is_held(*given));
            line.names.due.retain(|given| is_held(*given));
            for given in std::mem::take(&mut line.refused) {
                if let Some(held) = pool.given(given) {
                    line.wait(held);
                }
            }
        }
        self.readers.retain(|given, _| is_held(*given));
        self.unnamed.retain(|id, _| pool.get(id).is_some());
    }

    fn hand(&mut self, validator: &PublicKey, pool: &Pool<Party>) {
        let Some(line) = self.lines.get(validator) else {
            return;
        };
        match line.room {
            Room::Unsaid => self.send_plain(validator, pool),
            Room::For(_) => self.send_stated(validator, pool),
        }
    }

    fn send_plain(&mut self, validator: &PublicKey, pool: &Pool<Party>) {
        let Some(line) = self.lines.get_mut(validator) else {
            return;
        };
        for (given, held) in pool.given_by_clients(line.next) {
            let to = Recipients::One(validator.clone());
            let taken_for = self.frames.send(to, held.shared(), false);
            if taken_for.is_empty() {
                return;
            }
            line.next = given + 1;
        }
    }

    fn send_stated(&mut self, validator: &PublicKey, pool: &Pool<Party>) {
        let Some(line) = self.lines.get_mut(validator) else {
            return;
        };
        for (given, held) in pool.given_by_clients(line.next) {
            line.wait(held);
            line.next = given + 1;
        }
        for (given, held) in line.next(pool) {
            let handed = (self.frames).send_stated(validator.clone(), held.shared(), false);
            let Ok(token) = handed else {
                self.forget(validator);
                return;
            };
            let handed = Handed { given, read: false };
            line.handed.insert(token, handed);
        }
    }

    /// Names all there is to name in one message, ahead of the frames that wait for the link.
    fn send_names(&mut self, pool: &Pool<Party>) {
        for (validator, Line { names, .. }) in &mut self.lines {
            if names.room == 0 || names.due.is_empty() {
                continue;
            }
            let held = names.due.drain(..).filter_map(|given| pool.given(given));
            let message: Bytes = held.flat_map(|held| held.id).collect();
            let named = self.names.send_stated(validator.clone(), message, true);
            if named.is_ok() {
                names.room -= 1;
            }
        }
    }
}

/// A frame a member relayed here.
struct Relayed {
    peer: PublicKey,
    frame: Bytes,
    delivery: Delivery,
}

/// Reads what members relay where votes are read, and has it checked on `asks`, the threads that
/// yield to a vote. A frame is kept from the moment it is read, so a block that carries it finds it
/// while its signature still waits to be checked. The pool lets go of a message of names once it has
/// looked for each, so a member's wait with that member however many it sends.
pub async fn serve<E: Context>(
    daemon: Arc<Daemon<E>>,
    receivers: Relaying<Receiver<PublicKey>>,
    asks: Handle,
) {
    let Relaying {
        mut frames,
        mut names,
    } = receivers;
    let mut lines = Lines::new(RELAYED.burst_size().get() as usize);
    loop {
        tokio::select! {
            heard = frames.recv_stated() => match heard {
                Ok(Heard::Fate(fate)) => daemon.pool.relayed(fate),
                Ok(Heard::Message((peer, message), delivery)) => {
                    let relayed = Relayed {
                        peer,
                        frame: daemon.arrived.keep(Bytes::from(message)),
                        delivery,
                    };
                    lines.join(relayed, |read| {
                        asks.spawn(line(daemon.clone(), read));
                    });
                }
                Err(_) => return,
            },
            heard = names.recv_stated() => match heard {
                Ok(Heard::Fate(fate)) => daemon.pool.heard_of_names(fate),
                Ok(Heard::Message((_, message), delivery)) => {
                    daemon.pool.named(Bytes::from(message), delivery);
                }
                Err(_) => return,
            },
        }
    }
}

/// The frames that wait to be checked, those of each member this node heard in a line of its own.
struct Lines {
    room: usize,
    of: HashMap<PublicKey, mpsc::Sender<Relayed>>,
}

impl Lines {
    fn new(room: usize) -> Lines {
        Lines {
            room,
            of: HashMap::new(),
        }
    }

    /// Puts `relayed` last in its member's line, which `opened` works from the first one on. A
    /// member has room for as many as the line, but one that links again has it anew while frames
    /// of its last link still wait: those past the line are refused, and it hands them again.
    fn join(&mut self, relayed: Relayed, opened: impl FnOnce(mpsc::Receiver<Relayed>)) {
        let line = (self.of.entry(relayed.peer.clone())).or_insert_with(|| {
            let (line, read) = mpsc::channel(self.room);
            opened(read);
            line
        });
        if let Err(unread) = line.try_send(relayed) {
            unread.into_inner().delivery.refuse();
        }
    }
}

async fn line<E: Context>(daemon: Arc<Daemon<E>>, read: mpsc::Receiver<Relayed>) {
    let admitting = daemon.clone();
    let admit = move |frame| {
        let daemon = admitting.clone();
        async move { daemon.admit(frame).await }
    };
    let mut checked = pin!(checked(read, daemon.turns.at_once(), admit));
    while let Some((relayed, admitted)) = checked.next().await {
        take(&daemon, relayed, admitted).await;
    }
}

/// Checks `at_once` frames beside each other and answers them in the order they came, which is the
/// order each signer means them in.
fn checked<Checking: Future>(
    mut read: mpsc::Receiver<Relayed>,
    at_once: usize,
    check: impl Fn(Bytes) -> Checking,
) -> impl Stream<Item = (Relayed, Checking::Output)> {
    stream::poll_fn(move |context| read.poll_recv(context))
        .map(move |relayed| {
            let checking = check(relayed.frame.clone());
            checking.map(|admitted| (relayed, admitted))
        })
        .buffered(at_once)
}

async fn take<E: Context>(
    daemon: &Daemon<E>,
    relayed: Relayed,
    admitted: crate::Result<std::result::Result<Checked, Refusal>>,
) {
    let Relayed { peer, delivery, .. } = relayed;
    let hears_who_read_it = delivery.is_stated();
    let role = match daemon.view() {
        Ok(view) => view.source().roles().get(abi::role::BLOBS).cloned(),
        Err(error) => {
            tracing::debug!(target: "ducktape::relay", %peer, %error, "dropped a relayed frame");
            return;
        }
    };
    let taken = match admitted {
        Ok(Ok(checked)) => take_for_its_signer(daemon, checked.clone(), &peer, hears_who_read_it)
            .await
            .map(|taken| taken.map(|taken| (taken, checked))),
        Ok(Err(refusal)) => Ok(Err(refusal)),
        Err(error) => Err(error),
    };
    match taken {
        Ok(Ok((Taken::New(_) | Taken::Unanchored, checked))) => {
            tracing::debug!(target: "ducktape::relay", %peer, "took a relayed frame");
            sent(daemon, role.as_deref(), checked.submission(), &peer);
        }
        Ok(Ok((Taken::Held(_), _))) => tracing::debug!(
            target: "ducktape::relay",
            %peer,
            "already held a relayed frame"
        ),
        Ok(Err(refusal)) => tracing::debug!(
            target: "ducktape::relay",
            %peer,
            reason = refusal.reason,
            "refused a relayed frame"
        ),
        Err(Error::Full) => {
            tracing::debug!(target: "ducktape::relay", %peer, "had no room for a relayed frame");
            delivery.refuse();
        }
        Err(error) => tracing::warn!(
            target: "ducktape::relay",
            %peer,
            %error,
            reason = "node_failed",
            "the node could not take a relayed frame"
        ),
    }
}

async fn take_for_its_signer<E: Context>(
    daemon: &Daemon<E>,
    checked: Checked,
    peer: &PublicKey,
    hears_who_read_it: bool,
) -> crate::Result<std::result::Result<Taken, Refusal>> {
    let signer = checked.submission().signer.clone();
    let from = daemon.turns.party_of(signer).await?;
    (daemon.pool)
        .handed_over(checked, from, peer.clone(), hears_who_read_it)
        .await
}

fn sent<E: Context>(
    daemon: &Daemon<E>,
    role: Option<&str>,
    submission: &Submission,
    peer: &PublicKey,
) {
    let to_the_blobs_program = role == Some(submission.target.as_str());
    if !to_the_blobs_program {
        return;
    }
    let Ok(blob::contract::Op::Put { blobs }) = abi::decode(&submission.payload) else {
        return;
    };
    let carried_until = submission.anchor.height.saturating_add(host::ANCHOR_WINDOW);
    daemon
        .blobs
        .sent(blobs.into_iter().map(|entry| entry.id), peer, carried_until);
}

#[cfg(test)]
mod tests;
