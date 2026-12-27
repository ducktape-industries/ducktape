// The frame relay: the pool hands the epoch's validators every frame a client gave this node, each
// validator from where its link stands: a link that starts takes them all, and one whose reader
// made room takes the next, in the turns their senders take in the pool where it has not room for
// all. One a validator's pool had no room for is handed again once a block has made some. Frames
// members relay here are kept as they are read, for a block that lists them, and go to this node's
// own pool once they are checked, each for whoever signed it. Each member's wait in a line of their
// own, and it is given room for the next once one is done, so a crowd of them keeps only its own
// member waiting.

use std::collections::{BTreeMap, HashMap};
use std::pin::pin;
use std::sync::Arc;

use abi::Refusal;
use bytes::Bytes;
use commonware_cryptography::ed25519::PublicKey;
use commonware_p2p::authenticated::lookup::Receiver;
use commonware_p2p::{
    Delivery, Fate, Heard, LimitedSender, Link, Receiver as _, Recipients, Sender as _, Token,
};
use futures::stream::{self, Stream};
use futures::{FutureExt as _, StreamExt as _};
use host::{Submission, SubmissionId};
use node::pool::{Held, Pool};
use node::{Checked, Preconfirm, Source, Taken};
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::mesh::RELAYED;
use crate::turns::Party;
use crate::{Context, Daemon, Error};

/// What one validator is handed over the link it has.
struct Line {
    link: Link,
    room: u64,
    /// The number of the next frame a client gives that is not lined up here.
    next: u64,
    waiting: BTreeMap<u64, SubmissionId>,
    handed: HashMap<Token, (u64, SubmissionId)>,
    refused: BTreeMap<u64, SubmissionId>,
}

impl Line {
    fn over(link: Link) -> Line {
        Line {
            link,
            room: 0,
            next: 0,
            waiting: BTreeMap::new(),
            handed: HashMap::new(),
            refused: BTreeMap::new(),
        }
    }

    /// Takes what there is room to hand: all that wait as clients gave them, or where they are more
    /// than that, the first in the pool's turns.
    fn next<'a>(&mut self, pool: &'a Pool<Party>) -> Vec<(u64, &'a Held<Party>)> {
        let room = usize::try_from(self.room).unwrap_or(usize::MAX);
        if room == 0 {
            return Vec::new();
        }
        let mut going: Vec<_> = (self.waiting.iter())
            .filter_map(|(given, id)| Some((*given, pool.get(id)?)))
            .collect();
        if going.len() > room {
            going.sort_by_key(|(_, held)| held.place());
            going.truncate(room);
        }
        for (given, _) in &going {
            self.waiting.remove(given);
        }
        going
    }
}

pub struct Relay<S> {
    me: PublicKey,
    sender: S,
    validators: Vec<PublicKey>,
    lines: HashMap<PublicKey, Line>,
    next_unstated: u64,
    /// The block the pool stood at when frames were last handed out.
    applied: u64,
}

impl<S: LimitedSender<PublicKey = PublicKey>> Relay<S> {
    pub fn new(me: PublicKey, sender: S, validators: &[PublicKey]) -> Relay<S> {
        let mut relay = Relay {
            me,
            sender,
            validators: Vec::new(),
            lines: HashMap::new(),
            next_unstated: 0,
            applied: 0,
        };
        relay.seat(validators);
        relay
    }

    pub fn me(&self) -> &PublicKey {
        &self.me
    }

    pub fn seat(&mut self, validators: &[PublicKey]) {
        self.validators = validators
            .iter()
            .filter(|key| **key != self.me)
            .cloned()
            .collect();
        self.next_unstated = 0;
    }

    pub fn hear(&mut self, fate: Fate<PublicKey>) {
        match fate {
            Fate::Credited { peer, link, amount } => self.credited(peer, link, amount),
            Fate::Ended { peer, link } => self.ended(&peer, link),
            Fate::Refused { peer, token, .. } => self.refused(&peer, token),
            Fate::Queued { .. } => {}
        }
    }

    fn credited(&mut self, peer: PublicKey, link: Link, amount: u64) {
        let line = self.lines.entry(peer).or_insert_with(|| Line::over(link));
        if link < line.link {
            return;
        }
        if link > line.link {
            *line = Line::over(link);
        }
        line.room = line.room.saturating_add(amount);
    }

    fn ended(&mut self, peer: &PublicKey, link: Link) {
        let current = self.lines.get(peer).is_some_and(|line| line.link == link);
        if current {
            self.lines.remove(peer);
        }
    }

    fn refused(&mut self, peer: &PublicKey, token: Token) {
        let Some(line) = self.lines.get_mut(peer) else {
            return;
        };
        if let Some((given, id)) = line.handed.remove(&token) {
            line.refused.insert(given, id);
        }
    }

    /// Hands each validator what it has room for of what `pool` holds over the block at `applied`.
    pub fn send(&mut self, pool: &Pool<Party>, applied: u64) {
        if applied > self.applied {
            self.applied = applied;
            self.offer_again(pool);
        }
        self.send_unstated(pool);
        for validator in self.validators.clone() {
            self.send_stated(validator, pool);
        }
    }

    /// Only a block makes room in a validator's pool, and what it carried is offered to nobody.
    fn offer_again(&mut self, pool: &Pool<Party>) {
        for line in self.lines.values_mut() {
            line.waiting.append(&mut line.refused);
            line.waiting.retain(|_, id| pool.get(id).is_some());
            line.handed.retain(|_, (_, id)| pool.get(id).is_some());
        }
    }

    fn send_stated(&mut self, validator: PublicKey, pool: &Pool<Party>) {
        let Some(line) = self.lines.get_mut(&validator) else {
            return;
        };
        for (given, held) in pool.given_by_clients(line.next) {
            line.waiting.insert(given, held.id);
            line.next = given + 1;
        }
        for (given, held) in line.next(pool) {
            let handed = (self.sender).send_stated(validator.clone(), held.shared(), false);
            let Ok(token) = handed else {
                self.lines.remove(&validator);
                return;
            };
            line.handed.insert(token, (given, held.id));
            line.room -= 1;
        }
    }

    fn send_unstated(&mut self, pool: &Pool<Party>) {
        let unstated: Vec<PublicKey> = self
            .validators
            .iter()
            .filter(|key| !self.lines.contains_key(*key))
            .cloned()
            .collect();
        for (given, held) in pool.given_by_clients(self.next_unstated) {
            self.next_unstated = given + 1;
            if unstated.is_empty() {
                continue;
            }
            self.sender
                .send(Recipients::Some(unstated.clone()), held.shared(), false);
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
/// while its signature still waits to be checked.
pub async fn serve<E: Context>(
    daemon: Arc<Daemon<E>>,
    mut receiver: Receiver<PublicKey>,
    asks: Handle,
) {
    let mut lines = Lines::new(RELAYED.burst_size().get() as usize);
    while let Ok(heard) = receiver.recv_stated().await {
        let (peer, message, delivery) = match heard {
            Heard::Fate(fate) => {
                daemon.pool.relayed(fate);
                continue;
            }
            Heard::Message((peer, message), delivery) => (peer, message, delivery),
        };
        let relayed = Relayed {
            peer,
            frame: daemon.arrived.keep(Bytes::from(message)),
            delivery,
        };
        lines.join(relayed, |read| {
            asks.spawn(line(daemon.clone(), read));
        });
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
    let role = match daemon.view() {
        Ok(view) => view.source().roles().get(abi::role::BLOBS).cloned(),
        Err(error) => {
            tracing::debug!(target: "ducktape::relay", %peer, %error, "dropped a relayed frame");
            return;
        }
    };
    let taken = match admitted {
        Ok(Ok(checked)) => take_for_its_signer(daemon, checked.clone())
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
) -> crate::Result<std::result::Result<Taken, Refusal>> {
    let signer = checked.submission().signer.clone();
    let from = daemon.turns.party_of(signer).await?;
    daemon
        .take(checked, from, Source::Peer, Preconfirm::Off)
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
