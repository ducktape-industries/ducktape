//! A link's stated lane: what the router hands the link to send stated, and what the link does
//! about each of its ledger's steps.

use super::ledger::{Event, Frame, HeldBack, Step};
use crate::{
    Channel, Fate, Link, Refusal,
    authenticated::{
        channels::{Activation, Back, Stated, Ticket},
        connection::{Control, Outbox},
        data::EncodedData,
        lookup::types,
        relay::{Stated as Handed, StatedLane},
    },
};
use commonware_cryptography::PublicKey;
use commonware_runtime::iobuf::EncodeExt as _;
use commonware_utils::channel::mpsc;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

/// How many more stated messages the peer may send on each stated channel.
#[derive(Clone)]
pub(super) struct Allowance(Arc<BTreeMap<Channel, AtomicU64>>);

impl Allowance {
    fn new(channels: impl Iterator<Item = Channel>) -> Self {
        Self(Arc::new(
            channels
                .map(|channel| (channel, AtomicU64::new(0)))
                .collect(),
        ))
    }

    fn grant(&self, channel: Channel, amount: u64) {
        if let Some(allowed) = self.0.get(&channel) {
            allowed.fetch_add(amount, Ordering::SeqCst);
        }
    }

    /// Takes one message of the credit granted on `channel`, or answers false when none is left.
    pub(super) fn take(&self, channel: Channel) -> bool {
        self.0.get(&channel).is_some_and(|allowed| {
            allowed
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                    left.checked_sub(1)
                })
                .is_ok()
        })
    }
}

/// The stated frames a link has seen: whether this side wrote any, and whether the peer did.
#[derive(Clone, Default)]
pub(super) struct Seen {
    wrote: Arc<AtomicBool>,
    heard: Arc<AtomicBool>,
}

impl Seen {
    pub(super) fn wrote(&self) {
        self.wrote.store(true, Ordering::SeqCst);
    }

    pub(super) fn heard(&self) {
        self.heard.store(true, Ordering::SeqCst);
    }

    pub(super) fn unanswered(&self) -> bool {
        self.wrote.load(Ordering::SeqCst) && !self.heard.load(Ordering::SeqCst)
    }
}

/// The link's stated lane: when the link ends, what still waits in it is refused and every
/// stated channel hears that the link ended, after everything it was told was queued on it.
pub(super) struct Lane<P: PublicKey> {
    handed: StatedLane<EncodedData>,
    stated: BTreeMap<Channel, Stated<P>>,
    allowance: Allowance,
    peer: P,
    link: Link,
}

impl<P: PublicKey> Lane<P> {
    pub(super) fn new(
        handed: StatedLane<EncodedData>,
        stated: BTreeMap<Channel, Stated<P>>,
        peer: P,
        link: Link,
    ) -> Self {
        let allowance = Allowance::new(stated.keys().copied());
        Self {
            handed,
            stated,
            allowance,
            peer,
            link,
        }
    }

    pub(super) fn allowance(&self) -> Allowance {
        self.allowance.clone()
    }

    /// Each stated channel with its quota burst.
    pub(super) fn bursts(&self) -> impl Iterator<Item = (Channel, u64)> + '_ {
        self.stated.values().map(Stated::burst)
    }

    /// Awaits the next message the router hands the link, or `None` once the router is gone.
    pub(super) async fn recv(&mut self) -> Option<Event> {
        let Handed { token, data } = self.handed.recv().await?;
        Some(Event::Stated { token, data })
    }

    /// Performs a ledger's steps: frames go to the outbox (a credit raises what the peer may send
    /// before it is written), fates to their channels, opened lanes to their channels; a peer
    /// that holds back more than a burst ends the link.
    pub(super) fn perform<T: Control>(
        &self,
        steps: &mut Vec<Step<P>>,
        outbox: &mut Outbox<P, T>,
    ) -> Result<(), HeldBack> {
        for step in steps.drain(..) {
            match step {
                Step::Write(Frame::Data(data)) => outbox.write(data),
                Step::Write(Frame::Credit { channel, amount }) => {
                    self.allowance.grant(channel, amount);
                    outbox.append(types::Message::Credit { channel, amount }.encode_iobufs());
                }
                Step::Write(Frame::Refused { channel, token }) => {
                    outbox.append(types::Message::Refused { channel, token }.encode_iobufs());
                }
                Step::Tell { channel, fate } => {
                    if let Some(stated) = self.stated.get(&channel) {
                        stated.tell(fate);
                    }
                }
                Step::Open { channel, link } => {
                    if let Some(stated) = self.stated.get(&channel) {
                        stated.open(self.peer.clone(), link);
                    }
                }
                Step::End => return Err(HeldBack),
            }
        }
        Ok(())
    }
}

impl<P: PublicKey> Drop for Lane<P> {
    fn drop(&mut self) {
        self.handed.close();
        while let Ok(Handed { token, data }) = self.handed.try_recv() {
            if let Some(stated) = self.stated.get(&data.channel) {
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

/// What the peer's stated messages' readers answer, and what the peer says of this side's.
pub(super) struct Returns {
    backs: mpsc::UnboundedReceiver<Back>,
    heard: mpsc::UnboundedReceiver<Event>,
}

/// The receiving half's way to its link's ledger.
pub(super) struct Hearing {
    back: mpsc::UnboundedSender<Back>,
    heard: mpsc::UnboundedSender<Event>,
}

pub(super) fn returns() -> (Hearing, Returns) {
    let (back, backs) = mpsc::unbounded_channel();
    let (heard_sender, heard) = mpsc::unbounded_channel();
    (
        Hearing {
            back,
            heard: heard_sender,
        },
        Returns { backs, heard },
    )
}

impl Hearing {
    pub(super) fn tell(&self, event: Event) {
        let _ = self.heard.send(event);
    }

    pub(super) fn ticket(&self, channel: Channel, token: u64) -> Ticket {
        Ticket {
            channel,
            token,
            back: self.back.clone(),
        }
    }
}

impl Returns {
    /// Awaits the next event, pending forever once both halves are gone.
    pub(super) async fn recv(&mut self) -> Event {
        commonware_macros::select! {
            back = from(&mut self.backs) => returned(back),
            event = from(&mut self.heard) => event,
        }
    }

    /// The next event already here.
    pub(super) fn try_recv(&mut self) -> Option<Event> {
        match self.backs.try_recv() {
            Ok(back) => Some(returned(back)),
            Err(_) => self.heard.try_recv().ok(),
        }
    }
}

const fn returned(back: Back) -> Event {
    match back {
        Back::Credit(channel) => Event::Returned(channel),
        Back::Refuse(channel, token) => Event::Refuse { channel, token },
    }
}

async fn from<T>(receiver: &mut mpsc::UnboundedReceiver<T>) -> T {
    match receiver.recv().await {
        Some(item) => item,
        None => std::future::pending().await,
    }
}

/// Resolves as `activation` does, pending forever once it has resolved.
pub(super) async fn activated(activation: &Option<Activation>) -> bool {
    match activation {
        Some(activation) => activation.wait().await,
        None => std::future::pending().await,
    }
}
