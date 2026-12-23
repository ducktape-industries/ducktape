// The frame relay: the pool hands the epoch's validators every frame a client gave this node, each
// validator from where its link stands: a link that starts takes them all, and one whose reader
// made room takes the next. Frames members relay here go to this node's own pool.

use std::collections::HashMap;
use std::sync::Arc;

use bytes::Bytes;

use commonware_cryptography::ed25519::PublicKey;
use commonware_p2p::authenticated::lookup::Receiver;
use commonware_p2p::{Fate, Heard, LimitedSender, Link, Receiver as _, Recipients, Sender as _};
use host::Submission;
use node::pool::Pool;
use node::{Preconfirm, Source, Taken};

use crate::{Context, Daemon};

struct Line {
    link: Link,
    room: u64,
    next: u64,
}

pub struct Relay<S> {
    me: PublicKey,
    sender: S,
    validators: Vec<PublicKey>,
    lines: HashMap<PublicKey, Line>,
    next_unstated: u64,
}

impl<S: LimitedSender<PublicKey = PublicKey>> Relay<S> {
    pub fn new(me: PublicKey, sender: S, validators: &[PublicKey]) -> Relay<S> {
        let mut relay = Relay {
            me,
            sender,
            validators: Vec::new(),
            lines: HashMap::new(),
            next_unstated: 0,
        };
        relay.seat(validators);
        relay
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
            Fate::Queued { .. } | Fate::Refused { .. } => {}
        }
    }

    fn credited(&mut self, peer: PublicKey, link: Link, amount: u64) {
        let line = self.lines.entry(peer).or_insert(Line {
            link,
            room: 0,
            next: 0,
        });
        if link < line.link {
            return;
        }
        if link > line.link {
            *line = Line {
                link,
                room: 0,
                next: 0,
            };
        }
        line.room = line.room.saturating_add(amount);
    }

    fn ended(&mut self, peer: &PublicKey, link: Link) {
        let current = self.lines.get(peer).is_some_and(|line| line.link == link);
        if current {
            self.lines.remove(peer);
        }
    }

    pub fn send(&mut self, pool: &Pool) {
        self.send_unstated(pool);
        for validator in self.validators.clone() {
            self.send_stated(validator, pool);
        }
    }

    fn send_stated(&mut self, validator: PublicKey, pool: &Pool) {
        let Some(line) = self.lines.get_mut(&validator) else {
            return;
        };
        for (arrival, frame) in pool.given_by_clients(line.next) {
            if line.room == 0 {
                return;
            }
            let handed = self
                .sender
                .send_stated(validator.clone(), frame, false)
                .is_ok();
            if !handed {
                self.lines.remove(&validator);
                return;
            }
            line.room -= 1;
            line.next = arrival + 1;
        }
    }

    fn send_unstated(&mut self, pool: &Pool) {
        let unstated: Vec<PublicKey> = self
            .validators
            .iter()
            .filter(|key| !self.lines.contains_key(*key))
            .cloned()
            .collect();
        for (arrival, frame) in pool.given_by_clients(self.next_unstated) {
            self.next_unstated = arrival + 1;
            if unstated.is_empty() {
                continue;
            }
            self.sender
                .send(Recipients::Some(unstated.clone()), frame, false);
        }
    }
}

pub async fn serve<E: Context>(daemon: Arc<Daemon<E>>, mut receiver: Receiver<PublicKey>) {
    while let Ok(heard) = receiver.recv_stated().await {
        match heard {
            Heard::Fate(fate) => daemon.pool.relayed(fate),
            Heard::Message((peer, message), _) => {
                take(&daemon, peer, Bytes::from(message)).await;
            }
        }
    }
}

async fn take<E: Context>(daemon: &Daemon<E>, peer: PublicKey, frame: Bytes) {
    let role = match daemon.view() {
        Ok(view) => view.source().roles().get(abi::role::BLOBS).cloned(),
        Err(error) => {
            tracing::debug!(target: "ducktape::relay", %peer, %error, "dropped a relayed frame");
            return;
        }
    };
    let taken = match daemon.admit(frame).await {
        Ok(Ok(checked)) => daemon
            .take(checked.clone(), Source::Peer, Preconfirm::Off)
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
        Err(error) => tracing::warn!(
            target: "ducktape::relay",
            %peer,
            %error,
            reason = "node_failed",
            "the node could not take a relayed frame"
        ),
    }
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
