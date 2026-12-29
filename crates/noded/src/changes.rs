// The `/v1/changes`, `/v1/heads`, `/v1/watch` and `/v1/session` fan-out: one task owns every socket's
// subscribers. Changes and heads sockets come queued; a session is owed the newest head alone; a watch
// pulls the blocks since its last, merged. All on one socket share its `Writing`, which this task judges.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Poll, ready};

use abi::ProgramId;
use connections::{Held, Kept};
use consensus::Network;
use futures::Stream;
use futures::channel::{mpsc as queue, oneshot as cut};
use state::Writes;
use tokio::sync::{mpsc, oneshot, watch};

use crate::Context;
use crate::showing::{Heard, Rebuilt, Reconciled, Showing};
use crate::view::{Reading, Speculative, View};
use crate::wire::{Change, Head};

pub(crate) enum Follows {
    Program { program: ProgramId, keys: bool },
    Heads,
}

pub(crate) struct Subscriber<E: Context> {
    socket: u64,
    delivery: Delivery<E>,
    writing: Arc<Writing>,
    cut: cut::Sender<()>,
}

/// The message a socket is still being written, by the first block that came while it was.
#[derive(Default)]
pub(crate) struct Writing(AtomicU64);

const IDLE: u64 = 0;
const BEGUN: u64 = 1;
const CAME: u64 = 2;

impl Writing {
    pub(crate) fn begin(&self) {
        self.0.store(BEGUN, Ordering::Relaxed);
    }

    /// Writes a queue's word of the block at `height`, as far behind as that queue is.
    pub(crate) fn begin_queued(&self, height: u64) {
        self.0
            .store(came(height.saturating_add(1)), Ordering::Relaxed);
    }

    pub(crate) fn end(&self) {
        self.0.store(IDLE, Ordering::Relaxed);
    }

    /// The first block that came while the message still written at `height` was.
    fn since(&self, height: u64) -> Option<u64> {
        let first = came(height);
        let seen = self
            .0
            .compare_exchange(BEGUN, first, Ordering::Relaxed, Ordering::Relaxed);
        seen.map_or_else(|earlier| earlier.checked_sub(CAME), |_| Some(height))
    }
}

fn came(height: u64) -> u64 {
    height.saturating_add(CAME)
}

enum Delivery<E: Context> {
    Queued { follows: Follows, outbox: Outbox },
    Newest(watch::Sender<Option<Head>>),
    Pulled(Pulled<E>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Watched {
    Confirmed,
    /// The flushed layer: the confirmed state and the predicted frames that flush.
    Flushed,
}

struct Pulled<E: Context> {
    program: ProgramId,
    keys: bool,
    watched: Watched,
    connection: Option<Held>,
    merged: Option<Box<Merged<E>>>,
    asked: Option<oneshot::Sender<Merged<E>>>,
}

/// Where a subscriber's words wait for it, its connection's until they are taken.
struct Outbox {
    sender: queue::UnboundedSender<Untaken>,
    connection: Option<Held>,
}

struct Untaken {
    word: Published,
    _kept: Option<Kept>,
}

pub(crate) struct Inbox(queue::UnboundedReceiver<Untaken>);

impl Outbox {
    fn say(&self, word: Published) -> bool {
        let bytes = word.bytes();
        let kept = self.connection.as_ref().map(|held| held.keeps(bytes));
        let untaken = Untaken { word, _kept: kept };
        self.sender.unbounded_send(untaken).is_ok()
    }
}

impl Stream for Inbox {
    type Item = Published;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Option<Published>> {
        let untaken = ready!(Pin::new(&mut self.0).poll_next(cx));
        Poll::Ready(untaken.map(|untaken| untaken.word))
    }
}

impl Published {
    fn bytes(&self) -> u64 {
        let said: u64 = match self {
            Published::Change(change) => change.writes.iter().map(entry_bytes).sum(),
            Published::Head(_) | Published::Ping(_) => 0,
        };
        size_of::<Untaken>() as u64 + said
    }
}

type Entry = (Vec<u8>, Option<Vec<u8>>);

fn entry_bytes((key, value): &Entry) -> u64 {
    let value = value.as_ref().map_or(0, Vec::len);
    (size_of::<Entry>() + key.len() + value) as u64
}

pub(crate) struct Subscription {
    pub(crate) changes: Inbox,
    pub(crate) writing: Arc<Writing>,
    pub(crate) cut: cut::Receiver<()>,
}

/// The newest head of the node, whatever its reader missed.
pub(crate) struct Newest {
    pub(crate) head: watch::Receiver<Option<Head>>,
    pub(crate) cut: cut::Receiver<()>,
}

pub(crate) struct Pull<E: Context> {
    socket: u64,
    changes: Changes<E>,
    pub(crate) watched: Watched,
    pub(crate) writing: Arc<Writing>,
    pub(crate) cut: cut::Receiver<()>,
}

struct Seated {
    socket: u64,
    writing: Arc<Writing>,
    cut: cut::Receiver<()>,
}

pub(crate) enum Published {
    Change(Change),
    Head(Head),
    Ping(u64),
}

pub(crate) struct Wrote<E: Context> {
    pub(crate) head: Head,
    pub(crate) root: abi::Root,
    pub(crate) writes: Arc<Writes>,
    pub(crate) changed: Arc<host::Written>,
    pub(crate) places: Arc<host::Places>,
    pub(crate) view: Option<Arc<View<E>>>,
}

pub(crate) struct Merged<E: Context> {
    pub(crate) height: u64,
    pub(crate) told: Told,
    pub(crate) step: u64,
    pub(crate) reading: Option<Reading<E>>,
    pub(crate) writes: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    pub(crate) written: host::Written,
    pub(crate) landed_as_told: host::Written,
    pub(crate) closes: bool,
    /// What all of it takes, its connection's until it is told.
    pub(crate) bytes: u64,
    pub(crate) kept: Option<Kept>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Told {
    Block { root: abi::Root },
    Flushed,
}

pub(crate) enum Shown<E: Context> {
    Frame {
        base: u64,
        writes: host::Flushed,
        view: Arc<Speculative<E>>,
    },
    Rebased {
        base: u64,
        flushed: state::Overlay,
        view: Arc<Speculative<E>>,
    },
}

pub(crate) struct Take<E: Context> {
    socket: u64,
    reply: oneshot::Sender<Merged<E>>,
}

pub(crate) enum Event<E: Context> {
    Subscribe(Subscriber<E>),
    Wrote(Wrote<E>),
    Take(Take<E>),
    HangUp(oneshot::Sender<()>),
    Unasked,
    Opened(Head, Option<Arc<View<E>>>),
    Cut(Option<Head>, Option<Arc<View<E>>>, oneshot::Sender<()>),
    Shown(Shown<E>),
}

enum Flow {
    Fanning,
    HangingUp(oneshot::Sender<()>),
    Closed,
}

pub(crate) struct Changes<E: Context> {
    inbox: mpsc::UnboundedSender<Event<E>>,
    sockets: Arc<AtomicU64>,
    /// Whoever asks for them, and has this node keep what it does not take.
    connection: Option<Held>,
}

impl<E: Context> Clone for Changes<E> {
    fn clone(&self) -> Self {
        Changes {
            inbox: self.inbox.clone(),
            sockets: self.sockets.clone(),
            connection: self.connection.clone(),
        }
    }
}

pub(crate) struct Fanout<E: Context> {
    inbox: mpsc::UnboundedReceiver<Event<E>>,
    network: Network,
    head: Option<Head>,
    confirmed: Option<Arc<View<E>>>,
    subscribers: BTreeMap<u64, Subscriber<E>>,
    showing: Showing<Arc<Speculative<E>>>,
    places: Arc<host::Places>,
}

impl<E: Context> Changes<E> {
    pub(crate) fn new(network: Network) -> (Changes<E>, Fanout<E>) {
        let (inbox, events) = mpsc::unbounded_channel();
        let fanout = Fanout {
            inbox: events,
            network,
            head: None,
            confirmed: None,
            subscribers: BTreeMap::new(),
            showing: Showing::default(),
            places: Arc::default(),
        };
        let changes = Changes {
            inbox,
            sockets: Arc::new(AtomicU64::new(0)),
            connection: None,
        };
        (changes, fanout)
    }

    /// The same changes, asked for over `connection`.
    pub(crate) fn over(&self, connection: Option<&Held>) -> Changes<E> {
        Changes {
            connection: connection.cloned(),
            ..self.clone()
        }
    }

    pub(crate) fn opened(&self, head: Head, confirmed: Option<Arc<View<E>>>) {
        let _ = self.inbox.send(Event::Opened(head, confirmed));
    }

    pub(crate) fn subscribe(&self, follows: Follows) -> Subscription {
        let (sender, changes) = queue::unbounded();
        let connection = self.connection.clone();
        let outbox = Outbox { sender, connection };
        let seated = self.seat(Arc::default(), Delivery::Queued { follows, outbox });
        Subscription {
            changes: Inbox(changes),
            writing: seated.writing,
            cut: seated.cut,
        }
    }

    pub(crate) fn newest_on(&self, writing: Arc<Writing>) -> Newest {
        let (sender, head) = watch::channel(None);
        let seated = self.seat(writing, Delivery::Newest(sender));
        Newest {
            head,
            cut: seated.cut,
        }
    }

    pub(crate) fn pull_on(
        &self,
        writing: Arc<Writing>,
        program: ProgramId,
        keys: bool,
        watched: Watched,
    ) -> Pull<E> {
        let pulled = Pulled {
            program,
            keys,
            watched,
            connection: self.connection.clone(),
            merged: None,
            asked: None,
        };
        let seated = self.seat(writing, Delivery::Pulled(pulled));
        Pull {
            socket: seated.socket,
            changes: self.clone(),
            watched,
            writing: seated.writing,
            cut: seated.cut,
        }
    }

    pub(crate) fn shown(&self, shown: Shown<E>) {
        let _ = self.inbox.send(Event::Shown(shown));
    }

    #[cfg(test)]
    pub(crate) fn unheard() -> Changes<E> {
        let (inbox, _) = mpsc::unbounded_channel();
        Changes {
            inbox,
            sockets: Arc::default(),
            connection: None,
        }
    }

    fn seat(&self, writing: Arc<Writing>, delivery: Delivery<E>) -> Seated {
        let socket = self.sockets.fetch_add(1, Ordering::Relaxed);
        let (cut, dropped) = cut::channel();
        let subscriber = Subscriber {
            socket,
            delivery,
            writing: writing.clone(),
            cut,
        };
        if let Err(unsent) = self.inbox.send(Event::Subscribe(subscriber)) {
            refuse(unsent.0);
        }
        Seated {
            socket,
            writing,
            cut: dropped,
        }
    }

    pub(crate) fn wrote(&self, wrote: Wrote<E>) {
        let _ = self.inbox.send(Event::Wrote(wrote));
    }

    pub(crate) async fn hang_up(&self) {
        let (reply, hung_up) = oneshot::channel();
        if self.inbox.send(Event::HangUp(reply)).is_ok() {
            let _ = hung_up.await;
        }
    }

    pub(crate) async fn cut(&self, head: Option<Head>, confirmed: Option<Arc<View<E>>>) {
        let (reply, cut) = oneshot::channel();
        if self.inbox.send(Event::Cut(head, confirmed, reply)).is_ok() {
            let _ = cut.await;
        }
    }
}

impl<E: Context> Pull<E> {
    pub(crate) fn next(&self) -> oneshot::Receiver<Merged<E>> {
        let (reply, merged) = oneshot::channel();
        let take = Take {
            socket: self.socket,
            reply,
        };
        let _ = self.changes.inbox.send(Event::Take(take));
        merged
    }
}

fn refuse<E: Context>(event: Event<E>) {
    let Event::Subscribe(subscriber) = event else {
        return;
    };
    let _ = subscriber.cut.send(());
}

pub(crate) async fn fan<E: Context>(mut fanout: Fanout<E>) {
    loop {
        let event = fanout.inbox.recv().await.unwrap_or(Event::Unasked);
        let flow = match event {
            Event::Subscribe(subscriber) => subscribed(&mut fanout, subscriber),
            Event::Wrote(wrote) => written(&mut fanout, wrote),
            Event::Take(take) => taken(&mut fanout, take),
            Event::HangUp(reply) => Flow::HangingUp(reply),
            Event::Unasked => Flow::Closed,
            Event::Opened(head, confirmed) => opened(&mut fanout, head, confirmed),
            Event::Cut(head, confirmed, reply) => cut_every(&mut fanout, head, confirmed, reply),
            Event::Shown(shown) => showed(&mut fanout, shown),
        };
        match flow {
            Flow::Fanning => {}
            Flow::HangingUp(reply) => return hang_up(fanout, reply),
            Flow::Closed => return,
        }
    }
}

fn subscribed<E: Context>(fanout: &mut Fanout<E>, mut subscriber: Subscriber<E>) -> Flow {
    let kept = match &mut subscriber.delivery {
        Delivery::Queued {
            follows: Follows::Heads,
            outbox,
        } => opens_on_head(outbox, fanout.head),
        Delivery::Queued {
            follows: Follows::Program { .. },
            ..
        } => true,
        Delivery::Newest(newest) => fanout
            .head
            .is_none_or(|head| newest.send(Some(head)).is_ok()),
        Delivery::Pulled(pulled) => pulled.seat(fanout.confirmed.as_ref()),
    };
    if kept {
        fanout.subscribers.insert(subscriber.socket, subscriber);
    }
    Flow::Fanning
}

fn opens_on_head(outbox: &Outbox, head: Option<Head>) -> bool {
    let Some(head) = head else {
        return true;
    };
    outbox.say(Published::Head(head))
}

fn cut_every<E: Context>(
    fanout: &mut Fanout<E>,
    head: Option<Head>,
    confirmed: Option<Arc<View<E>>>,
    reply: oneshot::Sender<()>,
) -> Flow {
    fanout.head = head;
    fanout.confirmed = confirmed;
    for subscriber in std::mem::take(&mut fanout.subscribers).into_values() {
        let _ = subscriber.cut.send(());
    }
    let _ = reply.send(());
    Flow::Fanning
}

fn opened<E: Context>(fanout: &mut Fanout<E>, head: Head, confirmed: Option<Arc<View<E>>>) -> Flow {
    let newer_known = fanout.head.is_some();
    if newer_known {
        return Flow::Fanning;
    }
    fanout.head = Some(head);
    fanout.confirmed = confirmed;
    Flow::Fanning
}

fn written<E: Context>(fanout: &mut Fanout<E>, wrote: Wrote<E>) -> Flow {
    let height = wrote.head.height;
    fanout.head = Some(wrote.head);
    fanout.confirmed = wrote.view.clone();
    let closes = fanout.network.closes_an_epoch(height);
    let last = height
        .checked_sub(fanout.network.epoch_length)
        .filter(|_| closes);
    fanout.subscribers.retain(|_, subscriber| {
        let since = subscriber.writing.since(height);
        let stalled = last.is_some_and(|last| since.is_some_and(|since| since <= last));
        let gone = subscriber.cut.is_canceled();
        if stalled || gone {
            return false;
        }
        match &mut subscriber.delivery {
            Delivery::Queued { follows, outbox } => queued(outbox, follows, &wrote, closes),
            Delivery::Newest(newest) => newest.send(Some(wrote.head)).is_ok(),
            Delivery::Pulled(pulled) => pulled.add(&wrote, closes),
        }
    });
    fanout.places = wrote.places.clone();
    let heard = Heard {
        height,
        root: wrote.root,
        closes,
        writes: wrote.writes,
        changed: wrote.changed,
    };
    if let Some(reconciled) = fanout.showing.block(heard) {
        tell(fanout, &reconciled);
    }
    Flow::Fanning
}

fn showed<E: Context>(fanout: &mut Fanout<E>, shown: Shown<E>) -> Flow {
    let reconciled = match shown {
        Shown::Frame { base, writes, view } => Some(fanout.showing.frame(base, &writes, view)),
        Shown::Rebased {
            base,
            flushed,
            view,
        } => fanout.showing.rebuilt(Rebuilt {
            base,
            flushed,
            view,
        }),
    };
    if let Some(reconciled) = reconciled {
        tell(fanout, &reconciled);
    }
    Flow::Fanning
}

fn tell<E: Context>(fanout: &mut Fanout<E>, reconciled: &Reconciled<Arc<Speculative<E>>>) {
    let places = fanout.places.clone();
    fanout.subscribers.retain(|_, subscriber| {
        let gone = subscriber.cut.is_canceled();
        if gone {
            return false;
        }
        match &mut subscriber.delivery {
            Delivery::Queued { .. } | Delivery::Newest(_) => true,
            Delivery::Pulled(pulled) => pulled.tell(reconciled, &places),
        }
    });
}

fn queued<E: Context>(outbox: &Outbox, follows: &Follows, wrote: &Wrote<E>, closes: bool) -> bool {
    let ping = || outbox.say(Published::Ping(wrote.head.height));
    match word(follows, wrote) {
        None => ping(),
        Some(said) => outbox.say(said) && (!closes || ping()),
    }
}

fn word<E: Context>(follows: &Follows, wrote: &Wrote<E>) -> Option<Published> {
    match follows {
        Follows::Heads => Some(Published::Head(wrote.head)),
        Follows::Program { program, keys } => {
            let place = wrote.places.of(program)?;
            let writes = wrote.writes.programs.get(place)?;
            Some(Published::Change(Change {
                height: wrote.head.height,
                root: wrote.root,
                writes: writes
                    .iter()
                    .map(|(key, written)| (key.clone(), shown(*keys, written)))
                    .collect(),
            }))
        }
    }
}

fn shown(keys: bool, value: &Option<Vec<u8>>) -> Option<Vec<u8>> {
    match keys {
        true => None,
        false => value.clone(),
    }
}

impl<E: Context> Pulled<E> {
    fn seat(&mut self, confirmed: Option<&Arc<View<E>>>) -> bool {
        let watches_confirmed = self.watched == Watched::Confirmed;
        let Some(view) = confirmed.filter(|_| watches_confirmed) else {
            return true;
        };
        self.merged = Some(Box::new(Merged::seated(view, self.keeping())));
        true
    }

    fn add(&mut self, wrote: &Wrote<E>, closes: bool) -> bool {
        let flushed = self.watched == Watched::Flushed;
        if flushed {
            return true;
        }
        let mut merged = self
            .merged
            .take()
            .unwrap_or_else(|| Box::new(Merged::at(wrote, self.keeping())));
        merged.add(&self.program, self.keys, wrote, closes);
        self.hold(merged)
    }

    fn tell(
        &mut self,
        reconciled: &Reconciled<Arc<Speculative<E>>>,
        places: &host::Places,
    ) -> bool {
        let confirmed = self.watched == Watched::Confirmed;
        if confirmed {
            return true;
        }
        let mut merged = self
            .merged
            .take()
            .unwrap_or_else(|| Box::new(Merged::over(reconciled, self.keeping())));
        merged.tell(&self.program, reconciled, places);
        self.hold(merged)
    }

    fn keeping(&self) -> Option<Kept> {
        self.connection.as_ref().map(|held| held.keeps(0))
    }

    fn hold(&mut self, mut merged: Box<Merged<E>>) -> bool {
        merged.counted();
        let Some(asked) = self.asked.take() else {
            self.merged = Some(merged);
            return true;
        };
        asked.send(*merged).is_ok()
    }

    fn take(&mut self, reply: oneshot::Sender<Merged<E>>) {
        let Some(merged) = self.merged.take() else {
            self.asked = Some(reply);
            return;
        };
        let _ = reply.send(*merged);
    }
}

impl<E: Context> Merged<E> {
    fn seated(view: &Arc<View<E>>, kept: Option<Kept>) -> Merged<E> {
        let height = view.tip().height;
        Merged {
            height,
            told: Told::Block { root: view.root() },
            step: height,
            reading: Some(Reading::Confirmed(view.clone())),
            writes: BTreeMap::new(),
            written: host::Written::new(),
            landed_as_told: host::Written::new(),
            closes: false,
            bytes: 0,
            kept,
        }
    }

    fn at(wrote: &Wrote<E>, kept: Option<Kept>) -> Merged<E> {
        Merged {
            height: wrote.head.height,
            told: Told::Block { root: wrote.root },
            step: wrote.head.height,
            reading: None,
            writes: BTreeMap::new(),
            written: host::Written::new(),
            landed_as_told: host::Written::new(),
            closes: false,
            bytes: 0,
            kept,
        }
    }

    fn over(reconciled: &Reconciled<Arc<Speculative<E>>>, kept: Option<Kept>) -> Merged<E> {
        Merged {
            height: reconciled.base,
            told: Told::Flushed,
            step: reconciled.view.step(),
            reading: None,
            writes: BTreeMap::new(),
            written: host::Written::new(),
            landed_as_told: host::Written::new(),
            closes: false,
            bytes: 0,
            kept,
        }
    }

    fn tell(
        &mut self,
        program: &str,
        reconciled: &Reconciled<Arc<Speculative<E>>>,
        places: &host::Places,
    ) {
        self.step = reconciled.view.step();
        self.reading = Some(Reading::Preconfirmed(reconciled.view.clone()));
        if let Some(block) = reconciled.block {
            self.height = block.height;
            self.told = Told::Block { root: block.root };
            self.closes |= block.closes;
        }
        for (moved, keys) in &reconciled.moved {
            self.bytes += bytes_newly_noted(&mut self.written, moved, keys.iter());
        }
        for (landed, keys) in &reconciled.landed_as_told {
            self.bytes += bytes_newly_noted(&mut self.landed_as_told, landed, keys.iter());
        }
        let place = places.of(program);
        let Some(keys) = place.and_then(|place| reconciled.moved.get(place)) else {
            return;
        };
        for key in keys {
            self.wrote(key, None);
        }
    }

    fn add(&mut self, program: &str, keys: bool, wrote: &Wrote<E>, closes: bool) {
        self.height = wrote.head.height;
        self.told = Told::Block { root: wrote.root };
        self.step = wrote.head.height;
        self.reading = wrote.view.clone().map(Reading::Confirmed);
        self.closes |= closes;
        for (written, keys) in wrote.changed.iter() {
            self.bytes += bytes_newly_noted(&mut self.written, written, keys.iter());
        }
        let place = wrote.places.of(program);
        let Some(slots) = place.and_then(|place| wrote.writes.programs.get(place)) else {
            return;
        };
        for (key, slot) in slots {
            self.wrote(key, shown(keys, slot));
        }
    }

    fn wrote(&mut self, key: &[u8], value: Option<Vec<u8>>) {
        let entry = (key.to_vec(), value);
        let more = entry_bytes(&entry);
        let (key, value) = entry;
        let len = key.len() as u64;
        let before = self.writes.insert(key, value);
        let less = before.map_or(0, |before| entry_bytes(&(Vec::new(), before)) + len);
        self.bytes = self.bytes + more - less;
    }

    fn counted(&mut self) {
        if let Some(kept) = &mut self.kept {
            kept.set(self.bytes);
        }
    }
}

fn bytes_newly_noted<'k>(
    written: &mut host::Written,
    program: &ProgramId,
    keys: impl Iterator<Item = &'k Vec<u8>>,
) -> u64 {
    let held = written.entry(program.clone()).or_default();
    keys.filter(|key| held.insert((*key).clone()))
        .map(|key| (size_of::<Vec<u8>>() + key.len()) as u64)
        .sum()
}

fn taken<E: Context>(fanout: &mut Fanout<E>, take: Take<E>) -> Flow {
    let subscriber = fanout.subscribers.get_mut(&take.socket);
    let Some(Subscriber {
        delivery: Delivery::Pulled(pulled),
        ..
    }) = subscriber
    else {
        return Flow::Fanning;
    };
    pulled.take(take.reply);
    Flow::Fanning
}

fn hang_up<E: Context>(mut fanout: Fanout<E>, reply: oneshot::Sender<()>) {
    for subscriber in fanout.subscribers.into_values() {
        let _ = subscriber.cut.send(());
    }
    fanout.inbox.close();
    while let Ok(event) = fanout.inbox.try_recv() {
        refuse(event);
    }
    let _ = reply.send(());
}

#[cfg(test)]
mod tests;
