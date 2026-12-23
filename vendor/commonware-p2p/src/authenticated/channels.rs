use super::router::{Messenger, OwnedMessenger};
use crate::{
    Channel, Delivery, Fate, Heard, Link, Message as NetworkMessage, Recipients, Refusal, Token,
    utils::limited::{CheckedSender, LimitedSender},
};
use commonware_actor::{
    Feedback, Unreliable,
    mailbox::{self, UnreliablePolicy},
};
use commonware_cryptography::PublicKey;
use commonware_runtime::{Clock, IoBufs, Metrics, Quota};
use commonware_utils::{
    channel::{mpsc, oneshot},
    sync::Mutex,
};
use futures::future::{FutureExt as _, Shared};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fmt::Debug,
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::SystemTime,
};
use thiserror::Error;

/// Errors that can occur when interacting with the network.
#[derive(Error, Debug)]
pub enum Error {
    #[error("network closed")]
    NetworkClosed,
}

/// What a reader of a stated message tells the link it came on.
pub(crate) enum Back {
    /// One message of the channel left the inbound mailbox.
    Credit(Channel),
    /// The message was not taken.
    Refuse(Channel, Token),
}

/// A stated message's way back to the link it came on.
pub(crate) struct Ticket {
    pub(crate) channel: Channel,
    pub(crate) token: Token,
    pub(crate) back: mpsc::UnboundedSender<Back>,
}

/// A received message; a stated one carries its ticket.
pub(crate) struct Inbound<P: PublicKey>(pub(crate) NetworkMessage<P>, pub(crate) Option<Ticket>);

impl<P: PublicKey> UnreliablePolicy for Inbound<P> {
    type Overflow = VecDeque<Self>;

    fn handle(overflow: &mut Self::Overflow, message: Self) -> bool {
        let stated = message.1.is_some();
        if stated {
            overflow.push_back(message);
        }
        stated
    }
}

/// Resolves once a link's peer is declared to read stated frames.
#[derive(Clone)]
pub(crate) struct Activation(Shared<oneshot::Receiver<()>>);

impl Activation {
    /// Resolves true once the peer is declared, or false once its [`Declared`] is gone.
    pub(crate) async fn wait(&self) -> bool {
        self.0.clone().await.is_ok()
    }
}

impl Debug for Activation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Activation").finish_non_exhaustive()
    }
}

/// The peers that declare they read stated frames. A link grants its peer credit on the stated
/// channels once its peer is declared, so no stated frame goes to a peer whose code cannot read it.
pub struct Declared<P: PublicKey>(Arc<Mutex<Speakers<P>>>);

struct Speakers<P: PublicKey> {
    declared: HashSet<P>,
    waiting: HashMap<P, (oneshot::Sender<()>, Activation)>,
}

impl<P: PublicKey> Declared<P> {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Speakers {
            declared: HashSet::new(),
            waiting: HashMap::new(),
        })))
    }

    /// Names every peer declared now. Each link waiting on a newly named peer grants it credit at
    /// once; a peer left out keeps the links that already grant it credit, and a new link to it
    /// waits until it is named again.
    pub fn declare(&self, peers: impl IntoIterator<Item = P>) {
        let mut guard = self.0.lock();
        let speakers = &mut *guard;
        speakers.declared = peers.into_iter().collect();
        let Speakers { declared, waiting } = speakers;
        let named: Vec<P> = waiting
            .keys()
            .filter(|peer| declared.contains(*peer))
            .cloned()
            .collect();
        for peer in named {
            if let Some((sender, _)) = waiting.remove(&peer) {
                let _ = sender.send(());
            }
        }
    }

    /// Leaves `peer` out until the next [`Self::declare`]: its link ended with none of its own stated
    /// frames heard after this side's, as every link does to a peer whose code of before it declared
    /// was put back.
    pub(crate) fn withdraw(&self, peer: &P) {
        self.0.lock().declared.remove(peer);
    }

    fn activation(&self, peer: &P) -> Activation {
        let mut speakers = self.0.lock();
        if speakers.declared.contains(peer) {
            let (sender, receiver) = oneshot::channel();
            let _ = sender.send(());
            return Activation(receiver.shared());
        }
        let (_, activation) = speakers.waiting.entry(peer.clone()).or_insert_with(|| {
            let (sender, receiver) = oneshot::channel();
            (sender, Activation(receiver.shared()))
        });
        activation.clone()
    }
}

impl<P: PublicKey> Clone for Declared<P> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<P: PublicKey> Debug for Declared<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Declared").finish_non_exhaustive()
    }
}

/// A stated channel's token counter, fate stream and the links that carry it, shared by its
/// senders and the network.
#[derive(Clone, Debug)]
pub(crate) struct Stated<P: PublicKey> {
    channel: Channel,
    burst: u64,
    max_size: u32,
    messenger: Messenger<P>,
    tokens: Arc<AtomicU64>,
    fates: mpsc::UnboundedSender<Fate<P>>,
    opened: Arc<Mutex<HashMap<P, Link>>>,
}

impl<P: PublicKey> Stated<P> {
    /// The channel, and the most stated messages it holds for one link.
    pub(crate) const fn burst(&self) -> (Channel, u64) {
        (self.channel, self.burst)
    }

    pub(crate) fn tell(&self, fate: Fate<P>) {
        let _ = self.fates.send(fate);
    }

    /// The peer granted credit on this channel over `link`.
    pub(crate) fn open(&self, peer: P, link: Link) {
        self.opened.lock().insert(peer, link);
    }

    /// `link` ended; the peer's channel stays open only if a newer link carries it.
    pub(crate) fn close(&self, peer: &P, link: Link) {
        let mut opened = self.opened.lock();
        if opened.get(peer) == Some(&link) {
            opened.remove(peer);
        }
    }

    fn opens(&self, peer: &P) -> bool {
        self.opened.lock().contains_key(peer)
    }
}

/// An interior sender that enforces message size limits and
/// supports sending arbitrary bytes to a set of recipients over
/// a pre-defined [`Channel`].
#[derive(Debug, Clone)]
pub struct UnlimitedSender<P: PublicKey> {
    channel: Channel,
    max_size: u32,
    messenger: Messenger<P>,
}

impl<P: PublicKey> crate::UnlimitedSender for UnlimitedSender<P> {
    type PublicKey = P;

    fn send(
        &mut self,
        recipients: Recipients<Self::PublicKey>,
        message: impl Into<IoBufs> + Send,
        priority: bool,
    ) -> Unreliable<Feedback> {
        let message = message.into();
        assert!(
            message.len() <= self.max_size as usize,
            "message too large: {} > {}",
            message.len(),
            self.max_size
        );

        self.messenger
            .content(recipients, self.channel, message, priority)
    }
}

/// Sends arbitrary bytes over one registered channel.
///
/// The channel's quota is shared across clones and enforced independently for each recipient.
/// All registered channels share one outbound router mailbox. Each channel contributes one quota
/// burst for every configured peer, but does not reserve that capacity exclusively.
pub struct Sender<P: PublicKey, C: Clock> {
    limited_sender: LimitedSender<C, UnlimitedSender<P>, Messenger<P>>,
    stated: Option<Stated<P>>,
}

impl<P: PublicKey, C: Clock> Clone for Sender<P, C> {
    fn clone(&self) -> Self {
        Self {
            limited_sender: self.limited_sender.clone(),
            stated: self.stated.clone(),
        }
    }
}

impl<P: PublicKey, C: Clock> Sender<P, C> {
    pub(super) fn new(
        channel: Channel,
        max_size: u32,
        messenger: Messenger<P>,
        clock: C,
        quota: Quota,
        stated: Option<Stated<P>>,
    ) -> Self {
        let master_sender = UnlimitedSender {
            channel,
            max_size,
            messenger: messenger.clone(),
        };
        let limited_sender = LimitedSender::new(master_sender, quota, clock, messenger);
        Self {
            limited_sender,
            stated,
        }
    }
}

impl<P, C> crate::LimitedSender for Sender<P, C>
where
    P: PublicKey,
    C: Clock,
{
    type PublicKey = P;
    type Checked<'a>
        = CheckedSender<'a, UnlimitedSender<P>>
    where
        Self: 'a;

    fn check(
        &mut self,
        recipients: Recipients<Self::PublicKey>,
    ) -> Result<Self::Checked<'_>, SystemTime> {
        self.limited_sender.check(recipients)
    }

    fn send_stated(
        &mut self,
        peer: Self::PublicKey,
        message: impl Into<IoBufs> + Send,
        _priority: bool,
    ) -> Result<Token, Refusal> {
        let Some(stated) = self.stated.as_ref().filter(|stated| stated.opens(&peer)) else {
            return Err(Refusal::NotStated);
        };
        let message = message.into();
        assert!(
            message.len() <= stated.max_size as usize,
            "message too large: {} > {}",
            message.len(),
            stated.max_size
        );
        let token = stated.tokens.fetch_add(1, Ordering::Relaxed);
        stated
            .messenger
            .stated(peer, stated.channel, token, message)?;
        Ok(token)
    }

    fn states(&self, peer: &Self::PublicKey) -> bool {
        self.stated
            .as_ref()
            .is_some_and(|stated| stated.opens(peer))
    }
}

/// Lossy receiver for one registered channel.
///
/// Every peer connection feeds the same bounded inbound mailbox after independent per-peer rate
/// limiting. If the mailbox is full, the arriving message is dropped and queued messages remain.
/// Its capacity holds one quota burst from every peer allowed by the network configuration.
pub struct Receiver<P: PublicKey> {
    receiver: mailbox::UnreliableReceiver<Inbound<P>>,
    capacity: NonZeroUsize,
    fates: Option<mpsc::UnboundedReceiver<Fate<P>>>,
}

impl<P: PublicKey> Debug for Receiver<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Receiver").finish_non_exhaustive()
    }
}

impl<P: PublicKey> Receiver<P> {
    pub(super) const fn new(
        receiver: mailbox::UnreliableReceiver<Inbound<P>>,
        capacity: NonZeroUsize,
        fates: Option<mpsc::UnboundedReceiver<Fate<P>>>,
    ) -> Self {
        Self {
            receiver,
            capacity,
            fates,
        }
    }
}

async fn take<P: PublicKey>(
    receiver: &mut mailbox::UnreliableReceiver<Inbound<P>>,
) -> Result<(NetworkMessage<P>, Option<Ticket>), Error> {
    let Inbound(message, ticket) = receiver.recv().await.ok_or(Error::NetworkClosed)?;
    if let Some(ticket) = &ticket {
        let _ = ticket.back.send(Back::Credit(ticket.channel));
    }
    Ok((message, ticket))
}

fn heard<P: PublicKey>((message, ticket): (NetworkMessage<P>, Option<Ticket>)) -> Heard<P> {
    let delivery = ticket.map_or_else(Delivery::none, |ticket| {
        Delivery::new(move || {
            let _ = ticket.back.send(Back::Refuse(ticket.channel, ticket.token));
        })
    });
    Heard::Message(message, delivery)
}

impl<P: PublicKey> crate::Receiver for Receiver<P> {
    type Error = Error;
    type PublicKey = P;

    /// Receives a message from the channel.
    ///
    /// This method will block until a message is received or the underlying
    /// network shuts down.
    async fn recv(&mut self) -> Result<NetworkMessage<Self::PublicKey>, Error> {
        // We don't check that the message is too large here because we already enforce
        // that on the network layer.
        let (message, _) = take(&mut self.receiver).await?;
        Ok(message)
    }

    async fn recv_stated(&mut self) -> Result<Heard<Self::PublicKey>, Error> {
        let Some(fates) = &mut self.fates else {
            return take(&mut self.receiver).await.map(heard);
        };
        commonware_macros::select! {
            fate = fates.recv() => fate.map(Heard::Fate).ok_or(Error::NetworkClosed),
            taken = take(&mut self.receiver) => taken.map(heard),
        }
    }

    fn capacity(&self) -> NonZeroUsize {
        self.capacity
    }
}

#[derive(Clone, Debug)]
pub struct Channels<P: PublicKey> {
    messenger: Arc<OwnedMessenger<P>>,
    max_size: u32,
    max_peers: NonZeroUsize,
    outbound_capacity: usize,
    receivers: BTreeMap<Channel, (Quota, mailbox::UnreliableSender<Inbound<P>>)>,
    stated: BTreeMap<Channel, Stated<P>>,
    declared: Declared<P>,
}

impl<P: PublicKey> Channels<P> {
    pub fn new(messenger: Arc<OwnedMessenger<P>>, max_size: u32, max_peers: NonZeroUsize) -> Self {
        Self {
            messenger,
            max_size,
            max_peers,
            outbound_capacity: 0,
            receivers: BTreeMap::new(),
            stated: BTreeMap::new(),
            declared: Declared::new(),
        }
    }

    /// The peers that declare they read stated frames.
    pub fn declared(&self) -> Declared<P> {
        self.declared.clone()
    }

    /// Resolves once `peer` is declared to read stated frames.
    pub(crate) fn activation(&self, peer: &P) -> Activation {
        self.declared.activation(peer)
    }

    /// Adds internal-message headroom to the capacity derived from registered channel quotas.
    ///
    /// Internal and application messages share the entire router mailbox.
    pub(super) const fn outbound_mailbox_size(&self, base: NonZeroUsize) -> NonZeroUsize {
        base.checked_add(self.outbound_capacity)
            .expect("router mailbox capacity overflow")
    }

    /// Connects every registered channel sender to the router mailbox.
    pub(super) fn bind(&self, mailbox: super::router::Mailbox<P>) {
        self.messenger.bind(mailbox);
    }

    pub fn register<C: Clock + Metrics>(
        &mut self,
        channel: Channel,
        rate: Quota,
        context: C,
    ) -> (Sender<P, C>, Receiver<P>) {
        self.register_as(channel, rate, context, false)
    }

    /// Registers a channel whose sends state their [`Fate`] once its links carry it stated.
    pub fn register_stated<C: Clock + Metrics>(
        &mut self,
        channel: Channel,
        rate: Quota,
        context: C,
    ) -> (Sender<P, C>, Receiver<P>) {
        self.register_as(channel, rate, context, true)
    }

    fn register_as<C: Clock + Metrics>(
        &mut self,
        channel: Channel,
        rate: Quota,
        context: C,
        stated: bool,
    ) -> (Sender<P, C>, Receiver<P>) {
        if self.receivers.contains_key(&channel) {
            panic!("duplicate channel registration: {channel}");
        }
        let capacity = self
            .max_peers
            .get()
            .checked_mul(rate.burst_size().get() as usize)
            .and_then(NonZeroUsize::new)
            .expect("channel mailbox capacity overflow");
        self.outbound_capacity = self
            .outbound_capacity
            .checked_add(capacity.get())
            .expect("router mailbox capacity overflow");
        let (sender, receiver) = mailbox::new_unreliable(context.child("mailbox"), capacity);
        assert!(self.receivers.insert(channel, (rate, sender)).is_none());
        let (stated, fates) = if stated {
            let (fates, fate_receiver) = mpsc::unbounded_channel();
            let stated = Stated {
                channel,
                burst: u64::from(rate.burst_size().get()),
                max_size: self.max_size,
                messenger: self.messenger.handle(),
                tokens: Arc::new(AtomicU64::new(0)),
                fates,
                opened: Arc::default(),
            };
            self.stated.insert(channel, stated.clone());
            (Some(stated), Some(fate_receiver))
        } else {
            (None, None)
        };
        (
            Sender::new(
                channel,
                self.max_size,
                self.messenger.handle(),
                context,
                rate,
                stated,
            ),
            Receiver::new(receiver, capacity, fates),
        )
    }

    /// The stated channels, each with its fate stream.
    pub(crate) fn stated(&self) -> &BTreeMap<Channel, Stated<P>> {
        &self.stated
    }

    pub fn collect(self) -> BTreeMap<u64, (Quota, mailbox::UnreliableSender<Inbound<P>>)> {
        self.receivers
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Receiver as _;
    use commonware_cryptography::{
        Signer as _,
        ed25519::{PrivateKey, PublicKey},
    };
    use commonware_runtime::{IoBuf, Runner as _, Supervisor as _, deterministic};
    use commonware_utils::{NZU32, NZUsize};

    #[test]
    fn registered_rate_sizes_inbound_mailbox_for_every_peer() {
        deterministic::Runner::default().start(|context| async move {
            let messenger = Messenger::unbound();
            let mut channels = Channels::new(messenger, 1024, NZUsize!(2));
            let quota = Quota::per_second(NZU32!(2));
            let (_, mut receiver) = channels.register(1, quota, context.child("channel"));
            let inbound = channels.receivers.get(&1).unwrap().1.clone();
            let peer = PrivateKey::from_seed(1).public_key();

            // Two peers can each contribute a two-message quota burst, so the receiver reports a
            // capacity of four. Overflow leaves the four accepted messages queued.
            assert_eq!(receiver.capacity(), NZUsize!(4));
            for _ in 0..4 {
                assert!(
                    inbound
                        .enqueue(Inbound((peer.clone(), IoBuf::from(b"message")), None))
                        .accepted()
                );
            }
            assert_eq!(
                inbound.enqueue(Inbound((peer, IoBuf::from(b"overflow")), None)),
                Unreliable::Rejected
            );

            for _ in 0..4 {
                assert!(receiver.receiver.try_recv().is_ok());
            }
        });
    }

    #[test]
    fn a_full_inbound_keeps_a_stated_message_and_its_reader_returns_credit_or_refuses() {
        use crate::Receiver as _;
        deterministic::Runner::default().start(|context| async move {
            let messenger = Messenger::unbound();
            let mut channels = Channels::new(messenger, 1024, NZUsize!(1));
            let quota = Quota::per_second(NZU32!(1));
            let (_, mut receiver) = channels.register_stated(1, quota, context.child("channel"));
            let inbound = channels.receivers.get(&1).unwrap().1.clone();
            let peer = PrivateKey::from_seed(1).public_key();
            let (back, mut backs) = mpsc::unbounded_channel();
            let ticket = |token| Ticket {
                channel: 1,
                token,
                back: back.clone(),
            };

            assert!(
                inbound
                    .enqueue(Inbound((peer.clone(), IoBuf::from(b"best")), None))
                    .accepted()
            );
            assert_eq!(
                inbound.enqueue(Inbound((peer.clone(), IoBuf::from(b"lost")), None)),
                Unreliable::Rejected
            );
            assert!(
                inbound
                    .enqueue(Inbound(
                        (peer.clone(), IoBuf::from(b"kept")),
                        Some(ticket(7))
                    ))
                    .accepted()
            );

            let (_, best) = receiver.recv().await.unwrap();
            assert_eq!(best, IoBuf::from(b"best"));
            assert!(backs.try_recv().is_err());

            let Heard::Message((_, kept), delivery) = receiver.recv_stated().await.unwrap() else {
                panic!("expected the kept message");
            };
            assert_eq!(kept, IoBuf::from(b"kept"));
            assert!(matches!(backs.try_recv(), Ok(Back::Credit(1))));
            delivery.refuse();
            assert!(matches!(backs.try_recv(), Ok(Back::Refuse(1, 7))));
        });
    }

    #[test]
    fn a_link_grants_credit_only_once_its_peer_is_declared() {
        use futures::FutureExt as _;
        deterministic::Runner::default().start(|_context| async move {
            let messenger = Messenger::<PublicKey>::unbound();
            let channels = Channels::new(messenger, 1024, NZUsize!(2));
            let early = PrivateKey::from_seed(1).public_key();
            let late = PrivateKey::from_seed(2).public_key();
            let declared = channels.declared();

            declared.declare([early.clone()]);
            assert_eq!(
                channels.activation(&early).wait().now_or_never(),
                Some(true)
            );
            let waiting = channels.activation(&late);
            assert_eq!(waiting.wait().now_or_never(), None);

            declared.declare([early.clone(), late.clone()]);
            assert_eq!(waiting.wait().now_or_never(), Some(true));

            declared.declare([]);
            assert_eq!(waiting.wait().now_or_never(), Some(true));
            assert_eq!(channels.activation(&late).wait().now_or_never(), None);
        });
    }

    #[test]
    fn registered_rates_size_shared_outbound_mailbox() {
        deterministic::Runner::default().start(|context| async move {
            let messenger = Messenger::<PublicKey>::unbound();
            let mut channels = Channels::new(messenger, 1024, NZUsize!(2));
            let quota = Quota::per_second(NZU32!(2));
            let _ = channels.register(1, quota, context.child("first"));
            let _ = channels.register(2, quota, context.child("second"));

            // Two units of base headroom plus two channels with four slots each.
            assert_eq!(channels.outbound_mailbox_size(NZUsize!(2)), NZUsize!(10));
        });
    }

    #[test]
    #[should_panic(expected = "router mailbox capacity overflow")]
    fn outbound_mailbox_size_panics_on_overflow() {
        let messenger = Messenger::unbound();
        let mut channels = Channels::<PublicKey>::new(messenger, 1024, NZUsize!(1));
        channels.outbound_capacity = 1;

        channels.outbound_mailbox_size(NonZeroUsize::new(usize::MAX).unwrap());
    }

    #[test]
    #[should_panic(expected = "channel mailbox capacity overflow")]
    fn derived_capacity_panics_on_overflow() {
        let rate = Quota::per_second(NZU32!(2));
        deterministic::Runner::default().start(|context| async move {
            let messenger = Messenger::unbound();
            let mut channels =
                Channels::<PublicKey>::new(messenger, 1024, NonZeroUsize::new(usize::MAX).unwrap());
            let _ = channels.register(0, rate, context);
        });
    }
}
