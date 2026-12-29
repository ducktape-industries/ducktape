//! Live tracks between nodes over halo's live lane. Every member hears which tracks this node's
//! clients publish; a node with a subscriber of its own asks the publisher's node for the track
//! once, and the track's groups and datagrams come back on the lane and fan out there as a local
//! track would. One writer task per peer owns the one control stream to it, so a member that
//! cannot be reached slows no one else, and words what it says as that peer reads it; a group is
//! a stream of its own.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

use bytes::Bytes;
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use commonware_runtime::telemetry::metrics::Counter;
use halo::{Class, Datagrams, Ends, Halo, Inbound, Medium, Paced, Streams};
use live_wire::{
    Alias, DatagramHeader, FORWARD_BYTES, Forward, GROUP_COMPLETE, GroupHeader, Heard, LANE,
    LaneMeta, MAX_STREAM_OBJECT, Speaker, TAKEN,
};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio::task::{AbortHandle, JoinSet};

use super::groups::{self, GroupOut, Groups, Handed};
use super::said::{Told, Wording, Words};
use super::session::{Latest, Read, framed, read_carried};
use super::table::Event;
use super::{Config, Relay};

/// A retried thing logs its first attempt, then every tenth.
const ATTEMPTS_PER_LINE: u32 = 10;

fn worth_a_line(attempts: u32) -> bool {
    attempts == 1 || attempts.is_multiple_of(ATTEMPTS_PER_LINE)
}

/// What a step hands the lane for one peer. A control message rides the one control stream to
/// the peer, in order; a group item goes on the group's own stream through the peer's `Groups`,
/// whose queue overflowing cuts that group alone; a datagram takes the peer's latest-wins slot
/// for its alias.
#[derive(Debug, PartialEq, Eq)]
pub enum ToPeer {
    Control(Forward),
    /// A control message worded as the peer reads it.
    Said(Words),
    /// The peer opened a fresh control stream to us: resync, and know the peer for a live relay
    /// that answers, whose stream is worth reopening when it is lost.
    Fresh(Wording),
    Object {
        header: GroupHeader,
        object: u32,
        body: Bytes,
    },
    /// A whole cached group, as one unit, so a large replay is one queue item and not N that
    /// drop the group short.
    Group {
        header: GroupHeader,
        objects: Arc<Vec<Bytes>>,
        end: Option<bool>,
    },
    GroupEnd {
        alias: Alias,
        group: u64,
        complete: bool,
    },
    Datagram {
        header: DatagramHeader,
        payload: Bytes,
    },
}

/// What a peer's writer takes from its queue: a control message; a resync, the control stream
/// opened with nothing else to send (the member was seated, or its old writer was dropped); or
/// the peer's fresh stream to answer.
enum Queued {
    Said(Words),
    Resync,
    Fresh(Wording),
}

impl Queued {
    /// Whether a control item taken by a peer's queue ends a reset episode: anything but the
    /// reset's own `Resync`.
    fn ends_reset(&self) -> bool {
        match self {
            Queued::Resync => false,
            Queued::Said(_) | Queued::Fresh(_) => true,
        }
    }
}

/// One peer's writer as the relay holds it: its control queue, its open group streams, its
/// datagram slot, and the handle that aborts its task. The group writers are aborted with it,
/// and the transport resets every stream they left unfinished.
struct Writer {
    control: mpsc::Sender<Queued>,
    groups: Groups,
    latest: Arc<Latest>,
    writing: JoinSet<()>,
    aborting: AbortHandle,
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.aborting.abort();
    }
}

impl Writer {
    /// A track ended for this peer leaves nothing of its groups open or held. `request` is the
    /// peer's alias of the track; our own unsubscribe names our request of the peer's track,
    /// nothing of this writer's.
    fn forgotten(&mut self, forward: &Forward) {
        match forward {
            Forward::Ended { request, .. } => self.groups.forget(*request as Alias),
            Forward::Announce { .. }
            | Forward::Subscribe { .. }
            | Forward::Unsubscribe { .. }
            | Forward::Forwarded { .. }
            | Forward::Refused { .. }
            | Forward::Count { .. }
            | Forward::Resynced
            | Forward::AnnounceFor { .. }
            | Forward::SubscribeFor { .. }
            | Forward::UnsubscribeFor { .. }
            | Forward::Unheard { .. } => {}
        }
    }
}

pub struct Plane<M: Medium> {
    streams: Arc<Streams<M>>,
    datagrams: Arc<Datagrams<M>>,
}

impl<M: Medium> Clone for Plane<M> {
    fn clone(&self) -> Plane<M> {
        Plane {
            streams: self.streams.clone(),
            datagrams: self.datagrams.clone(),
        }
    }
}

impl<M: Medium> Plane<M> {
    pub fn open(halo: &Halo<M>, config: &Config) -> Result<Plane<M>, halo::Taken> {
        let plane = halo.plane();
        let streams = Arc::new(plane.streams_however_many_wait(LANE)?);
        let datagrams = Arc::new(plane.datagrams(LANE, config.lane_per_sender.get())?);
        Ok(Plane { streams, datagrams })
    }

    /// A stream carrying a guest session to the first validator that answers one, with its first
    /// frame. Each is asked in every wording in turn: one that does not know the first lets it go
    /// unanswered.
    pub async fn carry<const N: usize>(
        &self,
        asks: Vec<(PublicKey, [LaneMeta; N])>,
    ) -> Option<(Paced<M::Stream>, Bytes)> {
        for (key, wordings) in asks {
            for meta in wordings {
                let opened = self
                    .streams
                    .open(&key, Class::Client, &abi::encode(&meta))
                    .await;
                let Ok(mut stream) = opened else {
                    break;
                };
                if let Read::Frame(first) = read_carried(&mut stream).await {
                    return Some((stream, first));
                }
            }
        }
        None
    }
}

/// The node keys among a link's `validators`.
pub fn members(validators: &[Vec<u8>]) -> impl Iterator<Item = PublicKey> {
    let read = |key: &Vec<u8>| PublicKey::decode(Copying(key.as_slice())).ok();
    validators.iter().filter_map(read)
}

pub struct Lanes<E: crate::Context, M: Medium> {
    relay: Weak<Relay<E, M>>,
    halo: Arc<Halo<M>>,
    me: PublicKey,
    streams: Arc<Streams<M>>,
    datagrams: Arc<Datagrams<M>>,
    writers: JoinSet<()>,
    dropped: Counter,
    config: Config,
    peers: HashMap<PublicKey, Writer>,
    /// How often each peer's writer was dropped for a full control queue in the episode that
    /// is on (it ends when the peer's queue next takes an item beyond the reset's own resync),
    /// for the log's pace.
    resets: HashMap<PublicKey, u32>,
    unlinking: HashSet<PublicKey>,
    waiters: JoinSet<()>,
}

impl<E: crate::Context, M: Medium> Lanes<E, M> {
    pub fn new(
        relay: Weak<Relay<E, M>>,
        halo: Arc<Halo<M>>,
        me: PublicKey,
        plane: Plane<M>,
        dropped: Counter,
        config: Config,
    ) -> Self {
        Lanes {
            relay,
            halo,
            me,
            streams: plane.streams,
            datagrams: plane.datagrams,
            writers: JoinSet::new(),
            dropped,
            config,
            peers: HashMap::new(),
            resets: HashMap::new(),
            unlinking: HashSet::new(),
            waiters: JoinSet::new(),
        }
    }

    /// An announce to every member.
    pub fn announce(&mut self, words: Words) {
        for member in self.halo.members().others(&self.me) {
            self.hand(member.key, ToPeer::Said(words.clone()));
        }
    }

    pub fn hand(&mut self, to: PublicKey, item: ToPeer) {
        // A lane that is not served has no peers to carry anything to; its group fan-out would
        // otherwise spawn writers that only fail to open.
        if !self.streams.served() {
            return;
        }
        let seated = self.halo.members().seated(&to);
        if !seated {
            return;
        }
        match item {
            ToPeer::Control(forward) => self.queue(to, Queued::Said(Words::alike(forward))),
            ToPeer::Said(words) => self.queue(to, Queued::Said(words)),
            ToPeer::Fresh(wording) => self.queue(to, Queued::Fresh(wording)),
            ToPeer::Object {
                header,
                object,
                body,
            } => self.grouped(to, |groups, spawn| {
                groups.object(header, object, body, spawn)
            }),
            ToPeer::Group {
                header,
                objects,
                end,
            } => self.grouped(to, |groups, spawn| {
                groups.batch(header, objects, end, spawn)
            }),
            ToPeer::GroupEnd {
                alias,
                group,
                complete,
            } => {
                if let Some(writer) = self.writer(to) {
                    writer.groups.end(alias, group, complete);
                }
            }
            ToPeer::Datagram { header, payload } => {
                let superseded = self
                    .writer(to)
                    .is_some_and(|writer| writer.latest.put(header, payload));
                if superseded {
                    self.dropped.inc();
                }
            }
        }
    }

    /// Served: the writers of members not seated any more go, and the members seated are what
    /// is left to resync. Unserved: every writer goes, and there is no member at all, so a
    /// paused or closed lane is silence, not a stall.
    pub fn seated(&mut self) -> Option<Vec<PublicKey>> {
        if !self.streams.served() {
            self.peers.clear();
            self.resets.clear();
            return None;
        }
        let others = self.halo.members().others(&self.me);
        let seated: Vec<PublicKey> = others.into_iter().map(|other| other.key).collect();
        self.peers.retain(|member, _| seated.contains(member));
        self.resets.retain(|member, _| seated.contains(member));
        Some(seated)
    }

    /// The peer's writer, opened on its first item. A successor writer starts with the peer
    /// unanswered: whichever side still holds an answered stream reopens on its loss, and its
    /// fresh stream arms the other side again.
    fn writer(&mut self, to: PublicKey) -> Option<&mut Writer> {
        if !self.peers.contains_key(&to) {
            let (control, queued) = mpsc::channel(self.config.peer_queue.get());
            let latest = Arc::new(Latest::default());
            let link = PeerLink {
                relay: self.relay.clone(),
                halo: self.halo.clone(),
                streams: self.streams.clone(),
                datagrams: self.datagrams.clone(),
                to: to.clone(),
                link: Link::Closed,
                wording: Wording::Proven,
                reader: Reader::Unheard,
                attempts: 0,
            };
            while self.writers.try_join_next().is_some() {}
            let aborting = self
                .writers
                .spawn(peer_writing(link, queued, latest.clone()));
            self.peers.insert(
                to.clone(),
                Writer {
                    control,
                    groups: Groups::new(self.config.group_queue.get()),
                    latest,
                    writing: JoinSet::new(),
                    aborting,
                },
            );
        }
        self.peers.get_mut(&to)
    }

    pub fn resync(&mut self, member: PublicKey) {
        self.queue(member, Queued::Resync);
    }

    pub fn halo(&self) -> Arc<Halo<M>> {
        self.halo.clone()
    }

    pub fn watch_unlinked(&mut self, peer: PublicKey) {
        if self.halo.members().seated(&peer) {
            return;
        }
        let fresh = self.unlinking.insert(peer.clone());
        if !fresh {
            return;
        }
        while self.waiters.try_join_next().is_some() {}
        let (halo, relay) = (self.halo.clone(), self.relay.clone());
        self.waiters.spawn(async move {
            halo.unlinked(&peer).await;
            if let Some(relay) = relay.upgrade() {
                relay.send(Event::PeerGone { from: peer });
            }
        });
    }

    pub fn stays(&mut self, peer: &PublicKey, seated: bool) -> bool {
        if seated {
            return true;
        }
        let linked = self.halo.holds_link(peer);
        if linked {
            self.watch_unlinked(peer.clone());
        }
        linked
    }

    #[cfg(test)]
    pub fn park_unlinked(&mut self, gate: super::tests::UnlinkGate, peer: PublicKey) {
        let relay = self.relay.clone();
        self.waiters.spawn(async move {
            if let Some(relay) = relay.upgrade() {
                gate.send(&relay, peer).await;
            }
        });
    }

    pub fn unwatched(&mut self, peer: &PublicKey) {
        self.unlinking.remove(peer);
    }

    #[cfg(test)]
    pub fn writers(&self) -> Vec<PublicKey> {
        self.peers.keys().cloned().collect()
    }

    fn queue(&mut self, to: PublicKey, queued: Queued) {
        let Some(writer) = self.writer(to.clone()) else {
            return;
        };
        if let Queued::Said(words) = &queued {
            words
                .plain
                .iter()
                .for_each(|forward| writer.forgotten(forward));
        }
        let ends_reset = queued.ends_reset();
        match writer.control.try_send(queued) {
            Ok(()) => {
                if ends_reset {
                    self.resets.remove(&to);
                }
                return;
            }
            // The writer's task is gone, as each one is once the runtime stops: nobody fell
            // behind, and a fresh writer may be gone as soon. The next item opens another, which
            // tells the peer our state whole.
            Err(TrySendError::Closed(_)) => {
                self.peers.remove(&to);
                return;
            }
            Err(TrySendError::Full(_)) => {}
        }
        // A control item dropped is something the peer cannot be told later: its writer goes,
        // and a fresh one opens a control stream and resyncs, so the peer relearns our state
        // whole instead of keeping a hole in it.
        self.dropped.inc();
        let resets = self.resets.entry(to.clone()).or_insert(0);
        *resets += 1;
        if worth_a_line(*resets) {
            tracing::warn!(target: "ducktape::live", event = "live_peer_reset", reason = "control_behind", %to, attempts = *resets, "a member fell behind the relay's control and is resynced");
        }
        self.peers.remove(&to);
        self.queue(to, Queued::Resync);
    }

    /// A group item to the peer's group writers, counted when it drops the group short.
    fn grouped(
        &mut self,
        to: PublicKey,
        out: impl FnOnce(&mut Groups, &mut dyn FnMut(GroupHeader, mpsc::Receiver<GroupOut>)) -> Handed,
    ) {
        let (streams, dropped) = (self.streams.clone(), self.dropped.clone());
        let Some(writer) = self.writer(to.clone()) else {
            return;
        };
        while writer.writing.try_join_next().is_some() {}
        let writing = &mut writer.writing;
        let mut spawn = |header, queue| {
            writing.spawn(group_writing(streams.clone(), to.clone(), header, queue));
        };
        if let Handed::Dropped = out(&mut writer.groups, &mut spawn) {
            dropped.inc();
        }
    }
}

/// Reads the lane's streams and datagrams, and reconciles the writers whenever the membership
/// or the lane's served state moves.
pub async fn serving<E: crate::Context, M: Medium>(relay: Weak<Relay<E, M>>) {
    let Some(strong) = relay.upgrade() else {
        return;
    };
    let (halo, streams, datagrams) = (
        strong.halo.clone(),
        strong.plane.streams.clone(),
        strong.plane.datagrams.clone(),
    );
    drop(strong);
    let reconciling = async {
        let mut membership = halo.membership_changed();
        let mut served = streams.served_changed();
        loop {
            let Some(strong) = relay.upgrade() else {
                return;
            };
            strong.send(Event::Reconcile);
            drop(strong);
            tokio::select! {
                Ok(()) = membership.changed() => {}
                Ok(()) = served.changed() => {}
                else => return,
            }
        }
    };
    tokio::join!(
        accepting(relay.clone(), streams.clone()),
        receiving(relay.clone(), datagrams),
        reconciling,
    );
}

/// One peer's writer task: the control stream to it.
struct PeerLink<E: crate::Context, M: Medium> {
    relay: Weak<Relay<E, M>>,
    halo: Arc<Halo<M>>,
    streams: Arc<Streams<M>>,
    datagrams: Arc<Datagrams<M>>,
    to: PublicKey,
    link: Link<M::Stream>,
    /// How the control stream is worded, and so opened: proven until a reader lets go of one it
    /// did not take, and again on every link that comes back, whose peer may run another build.
    wording: Wording,
    reader: Reader,
    attempts: u32,
}

/// The control stream to a peer, as the writer holds it.
enum Link<S> {
    /// None open: the next item, resync, or fresh stream of the peer's opens one.
    Closed,
    /// The last open found no connection to the member: when halo links it again, the stream
    /// is reopened and the peer resynced, so what was lost in between reaches it. An open that
    /// failed any other way (the hello into a dying connection) leaves the link `Closed`, and
    /// waits for the next item or the peer's own fresh stream.
    Unlinked,
    Open(Paced<S>),
}

/// What the writer knows of the relay that reads its control stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Reader {
    /// Nothing: a peer whose table has live off takes the stream and drops it.
    Unheard,
    /// It opened a control stream to us since the last one it let go: it is a live relay, and
    /// what we wrote as it let this one go is worth saying again.
    Answered,
    /// It reads proven words: it took this stream of them, or opened one to us since.
    Reads,
}

/// How a control stream was lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lost {
    /// Its reader let go of it.
    LetGo,
    /// The connection under it ended, which says nothing of its reader.
    Unlinked,
}

impl Lost {
    fn of(error: &std::io::Error) -> Lost {
        match error.kind() {
            std::io::ErrorKind::NotConnected => Lost::Unlinked,
            _ => Lost::LetGo,
        }
    }
}

/// What the writer does about a stream it lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Then {
    Reopen,
    Rest,
}

/// The wording and the reader a writer goes on with after a stream lost, and whether it opens
/// the next one now. One lost with its connection is opened again, since what was written into a
/// dying one is lost. Proven words let go untaken are said plainly. A plain stream let go is
/// opened again once for a relay that answered us; for one that never did, live is off there and
/// it would take and drop the stream forever.
fn after(lost: Lost, wording: Wording, reader: Reader) -> (Wording, Reader, Then) {
    match (lost, wording, reader) {
        (Lost::Unlinked, _, _) | (Lost::LetGo, Wording::Proven, Reader::Reads) => {
            (Wording::Proven, Reader::Unheard, Then::Reopen)
        }
        (Lost::LetGo, Wording::Proven, Reader::Unheard | Reader::Answered) => {
            (Wording::Plain, reader, Then::Reopen)
        }
        (Lost::LetGo, Wording::Plain, Reader::Answered | Reader::Reads) => {
            (Wording::Plain, Reader::Unheard, Then::Reopen)
        }
        (Lost::LetGo, Wording::Plain, Reader::Unheard) => {
            (Wording::Proven, Reader::Unheard, Then::Rest)
        }
    }
}

/// A control stream is reopened by an event: an item to write, a resync for a member seated or
/// for the peer's fresh stream, the link coming back after a partition, or the loss of a stream
/// ([`after`]).
async fn peer_writing<E: crate::Context, M: Medium>(
    mut link: PeerLink<E, M>,
    mut queued: mpsc::Receiver<Queued>,
    latest: Arc<Latest>,
) {
    loop {
        let (halo, to) = (link.halo.clone(), link.to.clone());
        tokio::select! {
            // Control and the stream's own fate first, datagrams last: an announce, an answer
            // or a reopen is never behind them, however many there are.
            biased;
            item = queued.recv() => match item {
                Some(item) => link.send(item).await,
                None => return,
            },
            lost = link.control_lost() => match link.lost(lost) {
                Then::Reopen => {
                    let _ = link.ensure_control().await;
                }
                Then::Rest => {}
            },
            () = halo.linked(&to), if matches!(link.link, Link::Unlinked) => {
                link.link = Link::Closed;
                let _ = link.ensure_control().await;
            }
            () = latest.ready() => link.datagrams(latest.take()).await,
        }
    }
}

impl<E: crate::Context, M: Medium> PeerLink<E, M> {
    async fn send(&mut self, item: Queued) {
        match item {
            Queued::Said(words) => self.say(&words).await,
            Queued::Resync => {
                let _ = self.ensure_control().await;
            }
            Queued::Fresh(theirs) => self.answered(theirs).await,
        }
    }

    /// The peer opened a control stream to us. One of proven words is by a build that reads them,
    /// so a peer spoken to plainly until now is told everything again with its proofs.
    async fn answered(&mut self, theirs: Wording) {
        let reads_more = theirs == Wording::Proven && self.wording == Wording::Plain;
        if reads_more {
            self.wording = Wording::Proven;
            self.link = Link::Closed;
        }
        let reader = match theirs {
            Wording::Proven => Reader::Reads,
            Wording::Plain => Reader::Answered,
        };
        if self.ensure_control().await.is_some() {
            self.reader = self.reader.max(reader);
        }
    }

    async fn datagrams(&mut self, datagrams: Vec<(DatagramHeader, Bytes)>) {
        for (header, payload) in datagrams {
            let frame = [abi::encode(&header), payload.to_vec()].concat();
            let _ = self.datagrams.send(&self.to, &frame).await;
        }
    }

    /// One thing told to the peer, over the one control stream kept open to it. A stream found
    /// lost on the write is reopened and resynced, and the words are in that resync or written
    /// after it; unless the reopen fails, and then the peer hears them in the resync of the next
    /// open.
    async fn say(&mut self, words: &Words) {
        while let Some(led) = self.ensure_control().await {
            let unsaid: Vec<Forward> = words
                .read(self.wording)
                .iter()
                .filter(|forward| !led.contains(forward))
                .cloned()
                .collect();
            match self.write(&unsaid).await {
                Ok(()) | Err(Then::Rest) => return,
                Err(Then::Reopen) => {}
            }
        }
    }

    /// Makes sure the control stream is open and the peer has our resync: a freshly opened
    /// stream leads with our every announce and ask, then a `Resynced` marker so the peer ends
    /// whatever we no longer hold. What it led with; nothing for one open already, and `None`
    /// when there is none.
    async fn ensure_control(&mut self) -> Option<Vec<Forward>> {
        loop {
            if let Link::Open(_) = self.link {
                return Some(Vec::new());
            }
            self.open().await?;
            let relay = self.relay.upgrade()?;
            let asked = relay.asking(|reply| Event::Resync {
                peer: self.to.clone(),
                wording: self.wording,
                reply,
            });
            drop(relay);
            let mut resync = asked.await.ok()?;
            resync.push(Forward::Resynced);
            match self.write(&resync).await {
                Ok(()) => return Some(resync),
                Err(Then::Reopen) => {}
                Err(Then::Rest) => return None,
            }
        }
    }

    async fn open(&mut self) -> Option<()> {
        let meta = match self.wording {
            Wording::Proven => LaneMeta::Proven,
            Wording::Plain => LaneMeta::Control,
        };
        let opened = self
            .streams
            .open(&self.to, Class::Client, &abi::encode(&meta))
            .await;
        let error = match opened {
            Ok(stream) => {
                self.link = Link::Open(stream);
                self.attempts = 0;
                return Some(());
            }
            Err(error) => error,
        };
        // Unreachable names a member halo has no connection to, or a key that is no member:
        // only the member is waited for, so a stale item for an unseated peer does not wake on
        // a link that resolves at once.
        let member = self.halo.members().seated(&self.to);
        self.link = match (&error, member) {
            (halo::Error::Unreachable(_), true) => Link::Unlinked,
            (halo::Error::Unreachable(_), false)
            | (
                halo::Error::NoLane(_)
                | halo::Error::NoDatagrams(_)
                | halo::Error::Oversized(_)
                | halo::Error::Overlong(_)
                | halo::Error::Refused { .. }
                | halo::Error::Untold { .. }
                | halo::Error::Io(_),
                _,
            ) => Link::Closed,
        };
        (self.wording, self.reader) = (Wording::Proven, Reader::Unheard);
        self.attempts += 1;
        if worth_a_line(self.attempts) {
            tracing::debug!(target: "ducktape::live", to = %self.to, %error, attempts = self.attempts, reason = "lane_unopened", "the live lane could not reach a member");
        }
        None
    }

    /// Resolves only when the control stream is lost; pends forever while there is none, so a
    /// `select!` falls through to the writer's queue. A reader that takes the stream writes back
    /// `TAKEN`, and one that has no name for it anything else.
    async fn control_lost(&mut self) -> Lost {
        loop {
            let Link::Open(stream) = &mut self.link else {
                return std::future::pending().await;
            };
            match stream.read_u8().await {
                Ok(TAKEN) => self.reader = Reader::Reads,
                Ok(_) => return Lost::LetGo,
                Err(error) => return Lost::of(&error),
            }
        }
    }

    fn lost(&mut self, lost: Lost) -> Then {
        self.link = Link::Closed;
        let (wording, reader, then) = after(lost, self.wording, self.reader);
        (self.wording, self.reader) = (wording, reader);
        then
    }

    async fn write(&mut self, forwards: &[Forward]) -> std::result::Result<(), Then> {
        for forward in forwards {
            let Link::Open(stream) = &mut self.link else {
                return Err(Then::Rest);
            };
            if let Err(error) = framed(stream, &abi::encode(forward)).await {
                return Err(self.lost(Lost::of(&error)));
            }
        }
        Ok(())
    }
}

/// One group to a peer, as one lane stream: the header, the objects, then `GROUP_COMPLETE` and
/// FIN when the group completes. A group abandoned or dropped short is reset.
async fn group_writing<M: Medium>(
    streams: Arc<Streams<M>>,
    to: PublicKey,
    header: GroupHeader,
    mut queue: mpsc::Receiver<GroupOut>,
) {
    let Ok(mut stream) = streams
        .open(&to, Class::Client, &abi::encode(&LaneMeta::Group))
        .await
    else {
        return;
    };
    if groups::written(&mut stream, &header, &mut queue).await {
        let _ = stream.write_u32_le(GROUP_COMPLETE).await;
        let _ = stream.shutdown().await;
    } else {
        stream.reset();
    }
}

async fn accepting<E: crate::Context, M: Medium>(
    relay: Weak<Relay<E, M>>,
    streams: Arc<Streams<M>>,
) {
    let mut readers = JoinSet::new();
    while let Some(inbound) = streams.accept().await {
        let Some(heard) = LaneMeta::heard(&inbound.meta) else {
            continue;
        };
        if relay.strong_count() == 0 {
            return;
        }
        while readers.try_join_next().is_some() {}
        let meta = match heard {
            Heard::Known(meta) => meta,
            Heard::Later { kind, .. } => {
                readers.spawn(unheard(inbound.stream, kind));
                continue;
            }
        };
        match meta {
            LaneMeta::Control => {
                readers.spawn(control_reading(relay.clone(), inbound, Wording::Plain))
            }
            LaneMeta::Proven => {
                readers.spawn(control_reading(relay.clone(), inbound, Wording::Proven))
            }
            LaneMeta::Group => readers.spawn(group_reading(relay.clone(), inbound)),
            LaneMeta::Carried {
                network,
                account,
                signature,
            } => {
                let speaker = Speaker::Guest {
                    network,
                    account,
                    carrier: inbound.from.as_ref().to_vec(),
                    signature,
                };
                readers.spawn(super::guest(
                    relay.clone(),
                    inbound,
                    network,
                    account,
                    Some(speaker),
                ))
            }
            LaneMeta::Guest { network, account } => {
                readers.spawn(super::guest(relay.clone(), inbound, network, account, None))
            }
        };
    }
}

async fn unheard<S: AsyncWrite + Unpin>(mut stream: S, kind: u8) {
    let word = abi::encode(&Forward::Unheard { request: 0, kind });
    let _ = framed(&mut stream, &word).await;
    let _ = stream.shutdown().await;
}

/// The next message, of a kind this build knows or of a later one, whose tag and request are read
/// however long the rest is. One that cannot be read is passed over.
async fn read_forward<S: AsyncRead + Ends + Unpin>(stream: &mut S) -> Option<Heard<Forward>> {
    loop {
        let len = stream.read_u32_le().await.ok()?;
        let read = len.min(FORWARD_BYTES);
        let _arriving = stream.held().keeps(read.into());
        let mut bytes = vec![0u8; read as usize];
        stream.read_exact(&mut bytes).await.ok()?;
        let mut over = stream.take((len - read).into());
        tokio::io::copy(&mut over, &mut tokio::io::sink())
            .await
            .ok()?;
        if let Some(heard) = Forward::heard(&bytes) {
            return Some(heard);
        }
    }
}

/// Resolves once `from`, no member as its control stream was taken, is seated.
async fn seated_since<M: Medium>(halo: &Halo<M>, from: &PublicKey) {
    let mut membership = halo.membership_changed();
    let taken_from_a_member = halo.members().seated(from);
    if taken_from_a_member {
        return std::future::pending().await;
    }
    while !halo.members().seated(from) {
        if membership.changed().await.is_err() {
            return std::future::pending().await;
        }
    }
}

/// A peer's control stream: its announces, its asks for our tracks, and its answers to ours.
/// What it wants back is an answer a step emits, carried over our control stream to it. Two nodes
/// seat each other a moment apart, and what only a member is heard in was dropped until then: the
/// reader lets go of the stream as its peer is seated, and the peer says all of it on the next.
async fn control_reading<E: crate::Context, M: Medium>(
    relay: Weak<Relay<E, M>>,
    inbound: Inbound<M::Stream>,
    wording: Wording,
) {
    let from = inbound.from;
    let mut stream = inbound.stream;
    let Some(strong) = relay.upgrade() else {
        return;
    };
    strong.send(Event::PeerFresh {
        from: from.clone(),
        wording,
    });
    let halo = strong.halo.clone();
    drop(strong);
    if wording == Wording::Proven {
        let _ = stream.write_u8(TAKEN).await;
    }
    let seated = seated_since(&halo, &from);
    tokio::pin!(seated);
    loop {
        let heard = tokio::select! {
            biased;
            () = &mut seated => return,
            heard = read_forward(&mut stream) => heard,
        };
        let (Some(heard), Some(relay)) = (heard, relay.upgrade()) else {
            return;
        };
        let forward = match heard {
            Heard::Known(forward) => forward,
            Heard::Later { kind, request } => {
                let later = Event::PeerUnheard {
                    from: from.clone(),
                    request,
                    kind,
                };
                relay.heard(later).await;
                continue;
            }
        };
        let member = halo.members().seated(&from);
        match Told::of(forward) {
            Told::Uncarried => {}
            Told::Word(said) => relay.hears(&from, said, member).await,
            Told::Other(forward) => {
                let heard = Event::Heard {
                    from: from.clone(),
                    forward,
                    member,
                };
                relay.heard(heard).await;
            }
        }
    }
}

/// One group a peer forwards to us: its objects fan out here as a local publisher's would. The
/// group is complete when `GROUP_COMPLETE` ends it; an end without it is a group cut short. The
/// objects are numbered here in the order read: a second stream for a group that ended, as a
/// replay opens for an ask heard anew, is read as that group again from 0.
async fn group_reading<E: crate::Context, M: Medium>(
    relay: Weak<Relay<E, M>>,
    inbound: Inbound<M::Stream>,
) {
    let from = inbound.from;
    let mut stream = inbound.stream;
    let mut header = [0u8; GroupHeader::LEN];
    if stream.read_exact(&mut header).await.is_err() {
        return;
    }
    let Ok(theirs) = abi::decode::<GroupHeader>(&header) else {
        return;
    };
    let Some(strong) = relay.upgrade() else {
        return;
    };
    let asked = strong.asking(|reply| Event::RemoteGroup {
        from: from.clone(),
        alias: theirs.alias,
        reply,
    });
    drop(strong);
    let Ok(true) = asked.await else {
        return;
    };
    let header = theirs;
    let alias = header.alias;
    let mut object = 0u32;
    // The group completes only on `GROUP_COMPLETE`; a short read, a reset or an oversize object
    // ends it short, as the sibling QUIC reader reads its own end.
    let complete = loop {
        let Ok(len) = stream.read_u32_le().await else {
            break false;
        };
        if len == GROUP_COMPLETE {
            break true;
        }
        let len = len as usize;
        let fits = len <= MAX_STREAM_OBJECT;
        if !fits {
            break false;
        }
        let mut body = vec![0u8; len];
        if stream.read_exact(&mut body).await.is_err() {
            break false;
        }
        let Some(relay) = relay.upgrade() else {
            return;
        };
        let read = Event::Object {
            from: None,
            header,
            object,
            body: body.into(),
        };
        relay.heard(read).await;
        object += 1;
    };
    let Some(relay) = relay.upgrade() else {
        return;
    };
    let ended = Event::GroupEnded {
        from: None,
        alias,
        group: header.group,
        complete,
    };
    relay.heard(ended).await;
}

async fn receiving<E: crate::Context, M: Medium>(
    relay: Weak<Relay<E, M>>,
    datagrams: Arc<Datagrams<M>>,
) {
    loop {
        let (from, bytes) = datagrams.recv().await;
        let mut bytes = Bytes::from(bytes);
        let fits = bytes.len() >= 16;
        if !fits {
            continue;
        }
        let header = bytes.split_to(16);
        let Ok(theirs) = abi::decode::<DatagramHeader>(&header) else {
            continue;
        };
        let Some(relay) = relay.upgrade() else {
            return;
        };
        let datagram = Event::RemoteDatagram {
            from,
            header: theirs,
            payload: bytes,
        };
        relay.heard(datagram).await;
    }
}
