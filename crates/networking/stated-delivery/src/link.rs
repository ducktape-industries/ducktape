//! A link's stated lane and its two ends: what the router hands it to send, what the peer and this
//! side's readers answer, and the credit the peer may spend. Every stated channel hears that the link is
//! up, and last that it ended, once what still waited in it is refused.
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use commonware_cryptography::PublicKey;
use commonware_runtime::IoBuf;
use commonware_utils::channel::mpsc;
use thiserror::Error;

use crate::ledger::{Event, Ledger, Step, Written};
use crate::{Activation, Channel, Declared, Delivery, Fate, Frame, Link, Refusal, Stated, Token};

#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum Broken {
    #[error("stated message past the credit granted")]
    OverCredit,
    #[error("peer held back credit for more than a burst")]
    HeldBack,
}

pub struct Handed<M> {
    pub channel: Channel,
    pub token: Token,
    pub message: M,
    /// Whether it goes ahead of what was handed without.
    pub priority: bool,
}

/// What a link was handed and has not written yet.
struct Queue<M> {
    handed: mpsc::UnboundedReceiver<Handed<M>>,
    ahead: VecDeque<Handed<M>>,
    rest: VecDeque<Handed<M>>,
}

impl<M> Queue<M> {
    fn new(handed: mpsc::UnboundedReceiver<Handed<M>>) -> Self {
        Queue {
            handed,
            ahead: VecDeque::new(),
            rest: VecDeque::new(),
        }
    }

    async fn next(&mut self) -> Option<Handed<M>> {
        match self.waiting() {
            Some(handed) => Some(handed),
            None => self.handed.recv().await,
        }
    }

    fn waiting(&mut self) -> Option<Handed<M>> {
        while let Ok(handed) = self.handed.try_recv() {
            match handed.priority {
                true => self.ahead.push_back(handed),
                false => self.rest.push_back(handed),
            }
        }
        self.ahead.pop_front().or_else(|| self.rest.pop_front())
    }
}

#[derive(Clone)]
struct Allowance(Arc<BTreeMap<Channel, AtomicU64>>);

impl Allowance {
    fn grant(&self, channel: Channel, amount: u64) {
        if let Some(allowed) = self.0.get(&channel) {
            allowed.fetch_add(amount, Ordering::SeqCst);
        }
    }

    fn take(&self, channel: Channel) -> bool {
        self.0.get(&channel).is_some_and(|allowed| {
            allowed
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                    left.checked_sub(1)
                })
                .is_ok()
        })
    }
}

#[derive(Clone, Default)]
struct Seen {
    wrote: Arc<AtomicBool>,
    heard: Arc<AtomicBool>,
}

impl Seen {
    fn wrote(&self) {
        self.wrote.store(true, Ordering::SeqCst);
    }

    fn heard(&self) {
        self.heard.store(true, Ordering::SeqCst);
    }

    fn unanswered(&self) -> bool {
        self.wrote.load(Ordering::SeqCst) && !self.heard.load(Ordering::SeqCst)
    }
}

pub struct Ending<P: PublicKey> {
    seen: Seen,
    declared: Declared<P>,
    peer: P,
}

impl<P: PublicKey> Ending<P> {
    pub fn ended(self) {
        if self.seen.unanswered() {
            self.declared.withdraw(&self.peer);
        }
    }
}

pub struct Lane<P: PublicKey, M> {
    queue: Queue<M>,
    events: mpsc::UnboundedReceiver<Event>,
    activation: Option<Activation>,
    stated: BTreeMap<Channel, Stated<P>>,
    allowance: Allowance,
    seen: Seen,
    declared: Declared<P>,
    ledger: Ledger<P, M>,
    peer: P,
    link: Link,
}

impl<P: PublicKey, M> Lane<P, M> {
    pub(crate) fn new(
        peer: P,
        link: Link,
        declared: Declared<P>,
        stated: BTreeMap<Channel, Stated<P>>,
        handed: mpsc::UnboundedReceiver<Handed<M>>,
    ) -> (Self, Hearing) {
        for stated in stated.values() {
            stated.linked(peer.clone(), link);
        }
        let allowed = stated.keys().map(|channel| (*channel, AtomicU64::new(0)));
        let allowance = Allowance(Arc::new(allowed.collect()));
        let ledger = Ledger::new(peer.clone(), link, stated.values().map(Stated::burst));
        let (heard, events) = mpsc::unbounded_channel();
        let seen = Seen::default();
        let hearing = Hearing {
            events: heard,
            allowance: allowance.clone(),
            seen: seen.clone(),
        };
        let lane = Lane {
            queue: Queue::new(handed),
            events,
            activation: Some(declared.activation(&peer)),
            stated,
            allowance,
            seen,
            declared,
            ledger,
            peer,
            link,
        };
        (lane, hearing)
    }

    pub fn ending(&self) -> Ending<P> {
        Ending {
            seen: self.seen.clone(),
            declared: self.declared.clone(),
            peer: self.peer.clone(),
        }
    }

    /// What to write next: a message this side was handed, and what the peer is owed after all that was
    /// heard by now, so that neither keeps the other waiting.
    pub async fn turned(&mut self) -> Option<Result<Vec<Written<M>>, Broken>> {
        let mut steps = Vec::new();
        commonware_macros::select! {
            declared = activated(&self.activation) => {
                self.activation = None;
                if declared {
                    self.seen.wrote();
                    self.ledger.on(Event::Activated, &mut steps);
                }
            },
            handed = self.queue.next() => {
                self.ledger.send(handed?, &mut steps);
            },
            event = heard(&mut self.events) => {
                self.ledger.on(event, &mut steps);
            },
        }
        while let Ok(event) = self.events.try_recv() {
            self.ledger.on(event, &mut steps);
        }
        self.ledger.settle(&mut steps);
        Some(self.perform(steps))
    }

    fn perform(&self, steps: Vec<Step<P, M>>) -> Result<Vec<Written<M>>, Broken> {
        let mut written = Vec::new();
        for step in steps {
            match step {
                Step::Write(write) => {
                    if let Written::Frame(Frame::Credit { channel, amount }) = &write {
                        self.allowance.grant(*channel, *amount);
                    }
                    written.push(write);
                }
                Step::Tell { channel, fate } => {
                    if let Some(stated) = self.stated.get(&channel) {
                        stated.tell(fate);
                    }
                }
                Step::Open(channel) => {
                    if let Some(stated) = self.stated.get(&channel) {
                        stated.open(&self.peer, self.link);
                    }
                }
                Step::End => return Err(Broken::HeldBack),
            }
        }
        Ok(written)
    }
}

impl<P: PublicKey, M> Drop for Lane<P, M> {
    fn drop(&mut self) {
        self.queue.handed.close();
        while let Some(Handed { channel, token, .. }) = self.queue.waiting() {
            if let Some(stated) = self.stated.get(&channel) {
                stated.tell(Fate::Refused {
                    peer: self.peer.clone(),
                    token,
                    why: Refusal::NoLink,
                });
            }
        }
        for stated in self.stated.values() {
            stated.close(&self.peer, self.link);
            stated.tell(Fate::Ended {
                peer: self.peer.clone(),
                link: self.link,
            });
        }
    }
}

pub struct Hearing {
    events: mpsc::UnboundedSender<Event>,
    allowance: Allowance,
    seen: Seen,
}

pub struct Received {
    pub channel: Channel,
    pub message: IoBuf,
    pub ticket: Ticket,
}

impl Hearing {
    pub fn hear(&self, frame: Frame) -> Result<Option<Received>, Broken> {
        let event = match frame {
            Frame::CreditBefore { .. } => return Ok(None),
            Frame::Stated {
                channel,
                token,
                message,
            } => {
                self.seen.heard();
                if !self.allowance.take(channel) {
                    return Err(Broken::OverCredit);
                }
                let room = Room {
                    channel,
                    events: self.events.clone(),
                };
                let ticket = Ticket { token, room };
                return Ok(Some(Received {
                    channel,
                    message,
                    ticket,
                }));
            }
            Frame::Credit { channel, amount } => Event::PeerCredit { channel, amount },
            Frame::Refused { channel, token } => Event::PeerRefused { channel, token },
        };
        self.seen.heard();
        let _ = self.events.send(event);
        Ok(None)
    }
}

/// The room one message takes here. The peer is credited for it once nothing holds it.
pub(crate) struct Room {
    channel: Channel,
    events: mpsc::UnboundedSender<Event>,
}

impl Drop for Room {
    fn drop(&mut self) {
        let _ = self.events.send(Event::Done(self.channel));
    }
}

pub struct Ticket {
    token: Token,
    room: Room,
}

impl Ticket {
    pub fn taken(self) -> Delivery {
        let Ticket { token, room } = self;
        let (channel, events) = (room.channel, room.events.clone());
        Delivery::holding(room, move || {
            let _ = events.send(Event::Untaken { channel, token });
        })
    }
}

async fn activated(activation: &Option<Activation>) -> bool {
    match activation {
        Some(activation) => activation.wait().await,
        None => std::future::pending().await,
    }
}

async fn heard(events: &mut mpsc::UnboundedReceiver<Event>) -> Event {
    match events.recv().await {
        Some(event) => event,
        None => std::future::pending().await,
    }
}
