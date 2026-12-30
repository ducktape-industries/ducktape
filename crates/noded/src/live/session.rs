//! One client's connection, over QUIC or a websocket, as the relay sees it: a stream of
//! inbound events read by tasks that know the transport, and an outlet the relay writes to that
//! a task per connection turns into control messages, group streams and datagrams.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use axum::extract::ws::{CloseFrame, Message, close_code};
use bytes::Bytes;
use connections::http::{Socket, Upgrade};
use connections::{Held, Kept};
use futures::{Sink, SinkExt as _, Stream, StreamExt as _};
use halo::{Class, Pacer};
use live_wire::{
    Alias, Control, DatagramHeader, Ending, GroupHeader, Heard, IDLE, KEEP_ALIVE,
    MAX_STREAM_OBJECT, Priority, RequestId, WS_MESSAGE, WsFrame,
};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::futures::Notified;
use tokio::sync::mpsc::error::SendError;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::turns::{Asker, Turns};

use super::Config;
use super::backlog::{Backlog, Taken};
use super::groups::{self, GroupOut, Groups};

/// The control stream outranks every group stream of the connection.
const CONTROL_PRIORITY: i32 = 256;

/// A carried session's groups reach its client at one priority: the hosting node, which knows
/// each track's, orders them on the way, and its frames come in that order.
const CARRIED_PRIORITY: Priority = 0;

#[derive(Debug)]
pub enum Inbound {
    Control(Control),
    Object {
        header: GroupHeader,
        object: u32,
        body: Bytes,
    },
    GroupEnd {
        alias: Alias,
        group: u64,
        complete: bool,
    },
    /// An object over its cap: the group is abandoned, the publisher refused, the session kept.
    Oversize {
        alias: Alias,
        group: u64,
    },
    Datagram {
        header: DatagramHeader,
        payload: Bytes,
    },
    /// A message of a kind added after this build, and the request it is about, 0 for none.
    Later(RequestId),
    /// Bytes that are not the wire: the session is closed as malformed.
    Garbled,
    Closed,
}

impl Inbound {
    /// What its connection is counted for while it waits.
    fn bytes(&self) -> usize {
        match self {
            Inbound::Control(control) => control.most_encoded_bytes(),
            Inbound::Object { body, .. } => body.len(),
            Inbound::Datagram { payload, .. } => payload.len(),
            Inbound::GroupEnd { .. }
            | Inbound::Oversize { .. }
            | Inbound::Later(_)
            | Inbound::Garbled
            | Inbound::Closed => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Out {
    Control(Control),
    Object {
        header: GroupHeader,
        object: u32,
        body: Bytes,
        /// The track's priority, which the egress sets its group stream to: the one source of
        /// a track's priority.
        priority: Priority,
    },
    /// A whole cached group replayed to a late joiner, as one unit: the writer writes every
    /// object on one group stream, so a large replay is not N bounded sends that overflow and
    /// reset the group or close the session. `end` is `Some(complete)` when the cached group is
    /// closed; `None` when it is still being written and live objects follow on the same stream.
    Group {
        header: GroupHeader,
        priority: Priority,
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

/// Datagram-mode objects waiting for a connection or a peer: the newest per track, older ones
/// dropped, which is a datagram's semantics done in software.
#[derive(Default)]
pub struct Latest {
    slots: ArcSwap<HashMap<Alias, (DatagramHeader, Bytes)>>,
    ready: Notify,
}

impl Latest {
    /// Whether an older datagram for the track was dropped for this one.
    pub fn put(&self, header: DatagramHeader, payload: Bytes) -> bool {
        let before = self.slots.rcu(|slots| {
            let mut slots = HashMap::clone(slots);
            slots.insert(header.alias, (header, payload.clone()));
            slots
        });
        self.ready.notify_one();
        before.contains_key(&header.alias)
    }

    pub fn take(&self) -> Vec<(DatagramHeader, Bytes)> {
        let slots = self.slots.swap(Arc::default());
        slots.values().cloned().collect()
    }

    /// Resolves once a datagram was put since it was last awaited (a permit is kept, so one
    /// put before the wait is not lost).
    pub fn ready(&self) -> Notified<'_> {
        self.ready.notified()
    }
}

/// The relay's handle on one connection's egress.
#[derive(Clone)]
pub struct Outlet {
    ordered: mpsc::Sender<Out>,
    latest: Arc<Latest>,
    closing: watch::Sender<Option<&'static str>>,
}

impl std::fmt::Debug for Outlet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Outlet").finish()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Sent {
    Queued,
    /// A datagram took the slot of an older one for the same track.
    Superseded,
    /// The ordered queue is full: the connection is closed as behind.
    Behind,
}

impl Outlet {
    pub fn send(&self, out: Out) -> Sent {
        if self.closed().is_some() {
            return Sent::Behind;
        }
        if let Out::Datagram { header, payload } = out {
            return match self.latest.put(header, payload) {
                true => Sent::Superseded,
                false => Sent::Queued,
            };
        }
        match self.ordered.try_send(out) {
            Ok(()) => Sent::Queued,
            Err(_) => {
                self.close("behind");
                Sent::Behind
            }
        }
    }

    pub fn close(&self, reason: &'static str) {
        close_once(&self.closing, reason);
    }

    pub fn closed(&self) -> Option<&'static str> {
        *self.closing.borrow()
    }
}

/// What a connection's writer task takes from the outlet next.
pub(super) enum Drained {
    Out(Out),
    Datagrams(Vec<(DatagramHeader, Bytes)>),
    Close,
}

struct Egress {
    ordered: mpsc::Receiver<Out>,
    latest: Arc<Latest>,
    closing: watch::Receiver<Option<&'static str>>,
    closer: watch::Sender<Option<&'static str>>,
}

fn close_once(closing: &watch::Sender<Option<&'static str>>, reason: &'static str) {
    closing.send_if_modified(|closing| {
        let first = closing.is_none();
        if first {
            *closing = Some(reason);
        }
        first
    });
}

impl Egress {
    fn fall_behind(&self) {
        close_once(&self.closer, "behind");
    }

    fn heed(&self, taken: Taken) {
        match taken {
            Taken::Kept => {}
            Taken::Behind => self.fall_behind(),
        }
    }

    /// The close is read before the queue: whoever closes may do it at any moment here, and what it sent
    /// just before is then in the queue still.
    fn ready_now(&mut self) -> Option<Drained> {
        let closing = self.closing.borrow().is_some();
        match self.ordered.try_recv() {
            Ok(out) => return Some(Drained::Out(out)),
            Err(mpsc::error::TryRecvError::Disconnected) => return Some(Drained::Close),
            Err(mpsc::error::TryRecvError::Empty) => {}
        }
        let pending = self.latest.take();
        if !pending.is_empty() {
            return Some(Drained::Datagrams(pending));
        }
        closing.then_some(Drained::Close)
    }

    /// What was queued before a close is still sent: a `GoAway` reaches the client.
    async fn next(&mut self) -> Drained {
        loop {
            if let Ok(out) = self.ordered.try_recv() {
                return Drained::Out(out);
            }
            let ready = self.latest.ready();
            let pending = self.latest.take();
            if !pending.is_empty() {
                return Drained::Datagrams(pending);
            }
            tokio::select! {
                out = self.ordered.recv() => {
                    return match out {
                        Some(out) => Drained::Out(out),
                        None => Drained::Close,
                    };
                }
                _ = self.closing.wait_for(|closing| closing.is_some()) => {
                    // A close follows what was sent before it; that goes out first.
                    if let Ok(out) = self.ordered.try_recv() {
                        return Drained::Out(out);
                    }
                    return Drained::Close;
                }
                () = ready => {}
            }
        }
    }
}

/// An outlet no connection drains, for a step that is tested without one.
#[cfg(test)]
pub fn unconnected() -> Outlet {
    outlet(&Config::default()).0
}

fn outlet(config: &Config) -> (Outlet, Egress) {
    let (ordered, receiving) = mpsc::channel(config.session_outbound.get());
    let latest = Arc::new(Latest::default());
    let (closing, closed) = watch::channel(None);
    let outlet = Outlet {
        ordered,
        latest: latest.clone(),
        closing: closing.clone(),
    };
    let egress = Egress {
        ordered: receiving,
        latest,
        closing: closed,
        closer: closing,
    };
    (outlet, egress)
}

/// A connection as the session loop reads and writes it, whatever carries it. Dropping it
/// closes the connection: the writer gets `linger` to put out the last message, then the
/// connection is closed under it.
pub struct Link {
    pub inbound: Arrived,
    pub outlet: Outlet,
    pub datagrams: bool,
    pub path: &'static str,
    pub closing: watch::Receiver<Option<&'static str>>,
    linger: Duration,
    readers: Vec<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
    connection: Option<quinn::Connection>,
    open: Option<watch::Receiver<()>>,
    /// The connection a client came over; nothing for a session no connection of its own brought.
    held: Option<Held>,
}

/// Where what a client sends goes: it is counted for its connection until its session takes it.
#[derive(Clone)]
pub struct Inlet {
    events: mpsc::Sender<(Inbound, Option<Kept>)>,
    held: Option<Held>,
}

/// What a client sent that its session did not take yet, the oldest first.
pub struct Arrived(mpsc::Receiver<(Inbound, Option<Kept>)>);

fn inlet(config: &Config, held: Option<&Held>) -> (Inlet, Arrived) {
    let (events, arrived) = mpsc::channel(config.session_inbound.get());
    let held = held.cloned();
    (Inlet { events, held }, Arrived(arrived))
}

impl Inlet {
    pub async fn send(&self, event: Inbound) -> Result<(), SendError<()>> {
        let kept = self.held.as_ref().map(|held| {
            held.moved();
            held.keeps(event.bytes() as u64)
        });
        let sent = self.events.send((event, kept)).await;
        sent.map_err(|_| SendError(()))
    }
}

impl Arrived {
    pub async fn recv(&mut self) -> Option<Inbound> {
        self.0.recv().await.map(|(event, _)| event)
    }
}

/// Resolves when the outlet was closed by anyone: fan-out that found the session behind, a
/// re-check that found no account, the node going away.
pub async fn closed_elsewhere(closing: &mut watch::Receiver<Option<&'static str>>) -> &'static str {
    let closed = closing.wait_for(|closing| closing.is_some()).await;
    closed
        .ok()
        .and_then(|closing| *closing)
        .unwrap_or("relay_gone")
}

impl Drop for Link {
    fn drop(&mut self) {
        self.outlet.close("session_ended");
        for reader in &self.readers {
            reader.abort();
        }
        let reason = self.outlet.closed().unwrap_or("session_ended");
        let open = self.open.take();
        if let Some(writer) = self.writer.take() {
            tokio::spawn(lingering(
                writer,
                self.connection.take(),
                reason,
                self.linger,
                open,
            ));
        }
    }
}

/// The writer ends on its own once it put out what was queued before the close and the client
/// took it; one held up by a client that stopped reading is cut off at `linger`, and the
/// connection with it.
async fn lingering(
    mut writer: JoinHandle<()>,
    connection: Option<quinn::Connection>,
    reason: &'static str,
    linger: Duration,
    _open: Option<watch::Receiver<()>>,
) {
    tokio::select! {
        _ = &mut writer => {}
        () = tokio::time::sleep(linger) => writer.abort(),
    }
    if let Some(connection) = connection {
        connection.close(0u32.into(), reason.as_bytes());
    }
}

/// `len: u32` little-endian, then the bytes: how a control message and an object are framed.
pub async fn framed<W: tokio::io::AsyncWrite + Unpin>(
    stream: &mut W,
    bytes: &[u8],
) -> std::io::Result<()> {
    stream.write_u32_le(bytes.len() as u32).await?;
    stream.write_all(bytes).await
}

/// quinn's stream priority: 0 is our highest, so the higher the byte the lower the rank.
fn stream_priority(priority: Priority) -> i32 {
    i32::from(u8::MAX - priority)
}

// ---- QUIC ----

impl Link {
    /// A client's QUIC connection whose first bidirectional stream, the control stream, is open.
    pub fn quic(
        connection: quinn::Connection,
        control: (quinn::SendStream, quinn::RecvStream),
        held: Held,
        pacer: Pacer,
        config: &Config,
    ) -> Link {
        let (control_send, control_recv) = control;
        let (inbound, receiving) = inlet(config, Some(&held));
        let (outlet, egress) = outlet(config);
        let closing = egress.closing.clone();
        let readers = vec![
            tokio::spawn(quic_control_reading(
                control_recv,
                held.clone(),
                inbound.clone(),
            )),
            tokio::spawn(quic_groups_reading(
                connection.clone(),
                held.clone(),
                inbound.clone(),
            )),
            tokio::spawn(quic_datagrams_reading(connection.clone(), inbound)),
        ];
        let writer = tokio::spawn(quic_writing(
            connection.clone(),
            held.clone(),
            control_send,
            egress,
            pacer,
            config.group_queue.get(),
        ));
        Link {
            inbound: receiving,
            datagrams: connection.max_datagram_size().is_some(),
            outlet,
            path: "quic",
            closing,
            linger: config.linger,
            readers,
            writer: Some(writer),
            connection: Some(connection),
            open: None,
            held: Some(held),
        }
    }

    /// Whoever opens a session waits for each step of it in turn, let go with its connection.
    pub(crate) fn asks_in(&self, turns: &Arc<Turns>) -> Asker {
        let asker = turns.greeted();
        match &self.held {
            Some(held) => asker.over(held),
            None => asker,
        }
    }

    pub fn held_open(&mut self, open: watch::Receiver<()>) {
        self.open = Some(open);
    }
}

async fn read_control(recv: &mut quinn::RecvStream) -> Result<Option<Inbound>, ()> {
    let len = match recv.read_u32_le().await {
        Ok(len) => len as usize,
        Err(_) => return Ok(None),
    };
    let within_one_message = len <= WS_MESSAGE;
    if !within_one_message {
        return Err(());
    }
    let mut bytes = vec![0u8; len];
    recv.read_exact(&mut bytes).await.map_err(|_| ())?;
    match Control::heard(&bytes).ok_or(())? {
        Heard::Later { request, .. } => Ok(Some(Inbound::Later(request))),
        Heard::Known(control) if len <= control.most_encoded_bytes() => {
            Ok(Some(Inbound::Control(control)))
        }
        Heard::Known(_) => Err(()),
    }
}

async fn quic_control_reading(mut recv: quinn::RecvStream, held: Held, inbound: Inlet) {
    let _arriving = held.keeps(WS_MESSAGE as u64);
    loop {
        let event = match read_control(&mut recv).await {
            Ok(Some(event)) => event,
            Ok(None) => Inbound::Closed,
            Err(()) => Inbound::Garbled,
        };
        let ends = matches!(event, Inbound::Closed | Inbound::Garbled);
        let delivered = inbound.send(event).await.is_ok();
        if ends || !delivered {
            return;
        }
    }
}

async fn quic_groups_reading(connection: quinn::Connection, held: Held, inbound: Inlet) {
    while let Ok(stream) = connection.accept_uni().await {
        tokio::spawn(quic_group_reading(stream, held.clone(), inbound.clone()));
    }
}

async fn quic_group_reading(mut stream: quinn::RecvStream, held: Held, inbound: Inlet) {
    let mut arriving = held.opens();
    let mut header = [0u8; GroupHeader::LEN];
    if stream.read_exact(&mut header).await.is_err() {
        return;
    }
    let Ok(header) = abi::decode::<GroupHeader>(&header) else {
        let _ = inbound.send(Inbound::Garbled).await;
        return;
    };
    let mut object = 0u32;
    // FIN between objects is a clean end; a reset, or a FIN inside a prefix or an object,
    // leaves the group short. The first read error is the word: the stream says nothing after
    // it.
    let complete = loop {
        let len = match prefix(&mut stream).await {
            Prefix::Len(len) => len as usize,
            Prefix::Fin => break true,
            Prefix::Cut => break false,
        };
        let fits = len <= MAX_STREAM_OBJECT;
        if !fits {
            // The stream is stopped at the object that does not fit; the publisher hears why,
            // and the group ends short so no entry for it is left behind.
            let _ = stream.stop(0u32.into());
            let _ = inbound
                .send(Inbound::Oversize {
                    alias: header.alias,
                    group: header.group,
                })
                .await;
            let _ = inbound
                .send(Inbound::GroupEnd {
                    alias: header.alias,
                    group: header.group,
                    complete: false,
                })
                .await;
            return;
        }
        arriving.set(held.idle() + len as u64);
        let mut body = vec![0u8; len];
        if stream.read_exact(&mut body).await.is_err() {
            break false;
        }
        let delivered = inbound
            .send(Inbound::Object {
                header,
                object,
                body: body.into(),
            })
            .await
            .is_ok();
        if !delivered {
            return;
        }
        object += 1;
    };
    let _ = inbound
        .send(Inbound::GroupEnd {
            alias: header.alias,
            group: header.group,
            complete,
        })
        .await;
}

enum Prefix {
    Len(u32),
    /// The stream ended cleanly where a prefix would start.
    Fin,
    /// The stream ended inside a prefix, or was reset.
    Cut,
}

async fn prefix(stream: &mut quinn::RecvStream) -> Prefix {
    let mut bytes = [0u8; 4];
    match stream.read(&mut bytes[..1]).await {
        Ok(None) => return Prefix::Fin,
        Ok(Some(_)) => {}
        Err(_) => return Prefix::Cut,
    }
    match stream.read_exact(&mut bytes[1..]).await {
        Ok(()) => Prefix::Len(u32::from_le_bytes(bytes)),
        Err(_) => Prefix::Cut,
    }
}

async fn quic_datagrams_reading(connection: quinn::Connection, inbound: Inlet) {
    while let Ok(datagram) = connection.read_datagram().await {
        let Some(event) = datagram_arrived(datagram) else {
            continue;
        };
        if inbound.send(event).await.is_err() {
            return;
        }
    }
}

fn datagram_arrived(mut bytes: Bytes) -> Option<Inbound> {
    let fits = bytes.len() >= 16;
    if !fits {
        return None;
    }
    let header = bytes.split_to(16);
    let header: DatagramHeader = abi::decode(&header).ok()?;
    Some(Inbound::Datagram {
        header,
        payload: bytes,
    })
}

async fn quic_writing(
    connection: quinn::Connection,
    held: Held,
    mut control: quinn::SendStream,
    mut egress: Egress,
    pacer: Pacer,
    group_queue: usize,
) {
    let _ = control.set_priority(CONTROL_PRIORITY);
    let mut groups = Groups::new(group_queue);
    // One group writer per group stream, at the track's priority.
    let spawn = |priority: Priority| {
        let (connection, held, pacer) = (connection.clone(), held.clone(), pacer.clone());
        move |header, queue| {
            tokio::spawn(quic_group_writing(
                connection, held, pacer, header, priority, queue,
            ));
        }
    };
    loop {
        match egress.next().await {
            Drained::Out(Out::Control(message)) => {
                if framed(&mut control, &abi::encode(&message)).await.is_err() {
                    return;
                }
                held.moved();
            }
            Drained::Out(Out::Object {
                header,
                object,
                body,
                priority,
            }) => {
                // The client egress has no counter of its own; the lane counts its drops.
                let _ = groups.object(header, object, body, spawn(priority));
            }
            Drained::Out(Out::Group {
                header,
                priority,
                objects,
                end,
            }) => {
                let _ = groups.batch(header, objects, end, spawn(priority));
            }
            Drained::Out(Out::GroupEnd {
                alias,
                group,
                complete,
            }) => groups.end(alias, group, complete),
            Drained::Out(Out::Datagram { .. }) => {}
            Drained::Datagrams(datagrams) => {
                for (header, payload) in datagrams {
                    let frame = [abi::encode(&header), payload.to_vec()].concat();
                    let _ = connection.send_datagram(frame.into());
                }
            }
            Drained::Close => {
                // The last control message reaches the client before the link that owns the
                // connection closes it: the stream is finished and its acknowledgement awaited.
                // The link's `linger` cuts a writer off whose client never acknowledges.
                let _ = control.finish();
                let _ = control.stopped().await;
                return;
            }
        }
    }
}

/// One egress group stream: opened at the track's priority, paced, the header then each object
/// as it is queued; finished when the group completes, reset when it is cut short.
async fn quic_group_writing(
    connection: quinn::Connection,
    held: Held,
    pacer: Pacer,
    header: GroupHeader,
    priority: Priority,
    mut queue: mpsc::Receiver<GroupOut>,
) {
    let Ok(stream) = connection.open_uni().await else {
        return;
    };
    let _ = stream.set_priority(stream_priority(priority));
    let mut paced = pacer.pace(stream, Class::Client);
    if groups::written(&mut paced, &header, &mut queue).await {
        held.moved();
        let _ = paced.shutdown().await;
    } else {
        let _ = paced.into_inner().reset(0u32.into());
    }
}

// ---- websocket ----

/// The upgrade every `/v1/live` door runs: messages and frames capped at `WS_MESSAGE`.
pub fn ws_upgrade(upgrade: Upgrade) -> Upgrade {
    upgrade.most(WS_MESSAGE)
}

/// The node's own end of a session it opens on itself: what it sends the relay as a client
/// would, and what the relay sends back.
pub struct Local {
    pub inbound: Inlet,
    egress: Egress,
}

impl Local {
    /// What the relay sent next, datagrams one by one; `None` once the session closed.
    pub async fn next(&mut self) -> Option<Vec<Out>> {
        match self.egress.next().await {
            Drained::Out(out) => Some(vec![out]),
            Drained::Datagrams(datagrams) => Some(
                datagrams
                    .into_iter()
                    .map(|(header, payload)| Out::Datagram { header, payload })
                    .collect(),
            ),
            Drained::Close => None,
        }
    }
}

impl Link {
    /// A session with no connection under it: the node itself is the client, through [`Local`].
    pub fn local(config: &Config) -> (Link, Local) {
        let (inbound, receiving) = inlet(config, None);
        let (outlet, egress) = outlet(config);
        let closing = egress.closing.clone();
        let link = Link {
            inbound: receiving,
            outlet,
            datagrams: false,
            path: "local",
            closing,
            linger: config.linger,
            readers: Vec::new(),
            writer: None,
            connection: None,
            open: None,
            held: None,
        };
        (link, Local { inbound, egress })
    }

    pub fn ws(socket: Socket, config: &Config) -> Link {
        let held = socket.caller().held().clone();
        let (sink, stream) = socket.split();
        Link::websocket(sink, stream, Some(held), config)
    }

    fn websocket<W, R, Failed>(sink: W, stream: R, held: Option<Held>, config: &Config) -> Link
    where
        W: Sink<Message> + Send + Unpin + 'static,
        R: Stream<Item = Result<Message, Failed>> + Send + Unpin + 'static,
        Failed: Send + 'static,
    {
        let (inbound, receiving) = inlet(config, held.as_ref());
        let (outlet, egress) = outlet(config);
        let closing = egress.closing.clone();
        let mut halves = JoinSet::new();
        halves.spawn(ws_reading(stream, inbound));
        halves.spawn(ws_writing(sink, egress, *config));
        let ended = async move { while halves.join_next().await.is_some() {} };
        Link {
            inbound: receiving,
            outlet,
            datagrams: false,
            path: "ws",
            closing,
            linger: config.linger,
            readers: Vec::new(),
            writer: Some(tokio::spawn(ended)),
            connection: None,
            open: None,
            held,
        }
    }
}

/// Reads the socket until it closes, fails, or is silent for `IDLE`: the websocket's idle limit
/// is the QUIC transport's, and a client pings within it (the pong is the socket's own). What
/// comes once the session takes no more is dropped, not left unread: a socket let go with bytes
/// unread is reset, and a reset takes the last message from a client that has not read it yet.
async fn ws_reading<R, Failed>(mut stream: R, inbound: Inlet)
where
    R: Stream<Item = Result<Message, Failed>> + Unpin,
{
    let mut counting: HashMap<(Alias, u64), u32> = HashMap::new();
    let mut takes = true;
    while let Ok(Some(message)) = tokio::time::timeout(IDLE, stream.next()).await {
        let events = match message {
            Ok(Message::Close(_)) | Err(_) => break,
            Ok(Message::Binary(bytes)) if takes => ws_arrived(bytes, &mut counting),
            Ok(Message::Text(_)) if takes => vec![Inbound::Garbled],
            Ok(_) => continue,
        };
        for event in events {
            let garbled = matches!(event, Inbound::Garbled);
            let delivered = inbound.send(event).await.is_ok();
            takes = delivered && !garbled;
            if !takes {
                break;
            }
        }
    }
    let _ = inbound.send(Inbound::Closed).await;
}

/// The caps QUIC's framing enforces, enforced on the websocket's: a control message within its
/// `Control::most_encoded_bytes`, an object within `MAX_STREAM_OBJECT`.
fn ws_arrived(bytes: Bytes, counting: &mut HashMap<(Alias, u64), u32>) -> Vec<Inbound> {
    let frame = match WsFrame::heard(&bytes) {
        Some(Heard::Known(frame)) => frame,
        Some(Heard::Later { request, .. }) => return vec![Inbound::Later(request)],
        None => return vec![Inbound::Garbled],
    };
    match frame {
        WsFrame::Control(control) => {
            let fits = bytes.len() <= control.most_encoded_bytes();
            match fits {
                true => vec![Inbound::Control(control)],
                false => vec![Inbound::Garbled],
            }
        }
        WsFrame::Group {
            header,
            objects,
            end,
        } => {
            let key = (header.alias, header.group);
            let next = counting.entry(key).or_default();
            let mut events = Vec::new();
            for body in objects {
                let fits = body.len() <= MAX_STREAM_OBJECT;
                if !fits {
                    counting.remove(&key);
                    events.push(Inbound::Oversize {
                        alias: header.alias,
                        group: header.group,
                    });
                    // The group ends short, so no entry for it is left behind.
                    events.push(Inbound::GroupEnd {
                        alias: header.alias,
                        group: header.group,
                        complete: false,
                    });
                    return events;
                }
                let object = *next;
                *next += 1;
                events.push(Inbound::Object {
                    header,
                    object,
                    body: body.into(),
                });
            }
            let complete = match end {
                Ending::More => None,
                Ending::Complete => Some(true),
                Ending::Cut | Ending::Other(_) => Some(false),
            };
            if let Some(complete) = complete {
                counting.remove(&key);
                events.push(Inbound::GroupEnd {
                    alias: header.alias,
                    group: header.group,
                    complete,
                });
            }
            events
        }
        WsFrame::Datagram { header, payload } => vec![Inbound::Datagram {
            header,
            payload: payload.into(),
        }],
    }
}

/// The bytes a `WsFrame::Group` takes beyond its objects: the tag, the header, the vector's
/// length and `end`.
const WS_GROUP_FRAME: usize = 1 + GroupHeader::LEN + 4 + 1;

/// A replayed group as websocket frames, each within `WS_MESSAGE` encoded (an object costs its
/// bytes and a 4-byte length), so one big group does not hold the socket from control; the last
/// frame ends the group as the cache holds it, complete or cut, and a still-open group's live
/// objects follow in later frames. A closed group with no objects is one ending frame.
pub(super) fn ws_group_frames(
    header: GroupHeader,
    objects: &[Bytes],
    end: Option<bool>,
) -> Vec<WsFrame> {
    let mut frames: Vec<WsFrame> = Vec::new();
    let mut slice: Vec<Vec<u8>> = Vec::new();
    let mut bytes = WS_GROUP_FRAME;
    for body in objects {
        let costs = 4 + body.len();
        if bytes + costs > WS_MESSAGE && !slice.is_empty() {
            frames.push(WsFrame::Group {
                header,
                objects: std::mem::take(&mut slice),
                end: Ending::More,
            });
            bytes = WS_GROUP_FRAME;
        }
        bytes += costs;
        slice.push(body.to_vec());
    }
    let ending = match end {
        None => Ending::More,
        Some(true) => Ending::Complete,
        Some(false) => Ending::Cut,
    };
    if !slice.is_empty() || end.is_some() {
        frames.push(WsFrame::Group {
            header,
            objects: slice,
            end: ending,
        });
    }
    frames
}

async fn ws_writing<W>(mut sink: W, mut egress: Egress, config: Config)
where
    W: Sink<Message> + Unpin,
{
    let mut ping = tokio::time::interval(KEEP_ALIVE);
    let mut backlog = serial_backlog(config);
    loop {
        let next = tokio::select! {
            next = serial_frames(&mut backlog, &mut egress) => next,
            _ = ping.tick() => {
                if sink.send(Message::Ping(Default::default())).await.is_err() {
                    return;
                }
                continue;
            }
        };
        let Some(frames) = next else {
            let reason = egress.closing.borrow().unwrap_or_default();
            let close = CloseFrame {
                code: close_code::NORMAL,
                reason: reason.into(),
            };
            let _ = sink.send(Message::Close(Some(close))).await;
            let _ = sink.close().await;
            return;
        };
        for frame in frames {
            let sent = sink.send(Message::Binary(abi::encode(&frame).into())).await;
            if sent.is_err() {
                return;
            }
        }
    }
}

fn serial_backlog(config: Config) -> Backlog {
    Backlog::new(config.session_outbound.get(), config.group_queue.get())
}

async fn serial_frames(backlog: &mut Backlog, egress: &mut Egress) -> Option<Vec<WsFrame>> {
    loop {
        while let Some(drained) = egress.ready_now() {
            let closes = matches!(drained, Drained::Close);
            egress.heed(backlog.take(drained));
            if closes {
                break;
            }
        }
        if let Some(frames) = backlog.frames() {
            return Some(frames);
        }
        if backlog.closed() {
            return None;
        }
        let drained = egress.next().await;
        egress.heed(backlog.take(drained));
    }
}

// ---- a carried stream: a session from a linked network, framed as a websocket's ----

impl Link {
    pub fn carried<S>(stream: S, config: &Config) -> Link
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let (read, write) = tokio::io::split(stream);
        let (inbound, receiving) = inlet(config, None);
        let (outlet, egress) = outlet(config);
        let closing = egress.closing.clone();
        let readers = vec![tokio::spawn(carried_reading(read, inbound))];
        let writer = tokio::spawn(carried_writing(write, egress, *config));
        Link {
            inbound: receiving,
            outlet,
            datagrams: false,
            path: "carried",
            closing,
            linger: config.linger,
            readers,
            writer: Some(writer),
            connection: None,
            open: None,
            held: None,
        }
    }
}

pub enum Read {
    Frame(Bytes),
    Oversized,
    Ended,
}

/// One frame of a carried stream: a `u32` little-endian length within `WS_MESSAGE`, then it.
pub async fn read_carried<R: AsyncRead + Unpin>(read: &mut R) -> Read {
    let Ok(len) = read.read_u32_le().await else {
        return Read::Ended;
    };
    let fits = len as usize <= WS_MESSAGE;
    if !fits {
        return Read::Oversized;
    }
    let mut bytes = vec![0u8; len as usize];
    match read.read_exact(&mut bytes).await {
        Ok(_) => Read::Frame(bytes.into()),
        Err(_) => Read::Ended,
    }
}

pub async fn write_carried<W: AsyncWrite + Unpin>(
    write: &mut W,
    frame: &WsFrame,
) -> std::io::Result<()> {
    let bytes = abi::encode(frame);
    let len = u32::try_from(bytes.len()).map_err(std::io::Error::other)?;
    write.write_u32_le(len).await?;
    write.write_all(&bytes).await?;
    write.flush().await
}

/// The frames of a carried stream, as `ws_reading` reads a websocket's.
pub fn carried_arrived(read: Read, counting: &mut HashMap<(Alias, u64), u32>) -> Vec<Inbound> {
    match read {
        Read::Frame(bytes) => ws_arrived(bytes, counting),
        Read::Oversized => vec![Inbound::Garbled],
        Read::Ended => vec![Inbound::Closed],
    }
}

async fn carried_reading<R: AsyncRead + Unpin>(mut read: R, inbound: Inlet) {
    let mut counting: HashMap<(Alias, u64), u32> = HashMap::new();
    loop {
        for event in carried_arrived(read_carried(&mut read).await, &mut counting) {
            let ends = matches!(event, Inbound::Closed | Inbound::Garbled);
            let delivered = inbound.send(event).await.is_ok();
            if ends || !delivered {
                return;
            }
        }
    }
}

async fn carried_writing<W: AsyncWrite + Unpin>(mut write: W, mut egress: Egress, config: Config) {
    let mut backlog = serial_backlog(config);
    while let Some(frames) = serial_frames(&mut backlog, &mut egress).await {
        for frame in frames {
            if write_carried(&mut write, &frame).await.is_err() {
                return;
            }
        }
    }
    let _ = write.shutdown().await;
}

/// What one event of a carried session becomes on the way: passed on, skipped, or the end.
pub enum Carry<T> {
    Pass(T),
    Skip,
    End,
}

/// What a client sent its own node, as the frame its carried stream passes on. An oversize
/// object is cut where it was read, and its group's end follows.
pub fn carried_frame(inbound: Inbound) -> Carry<WsFrame> {
    let frame = match inbound {
        Inbound::Control(control) => WsFrame::Control(control),
        Inbound::Object { header, body, .. } => WsFrame::Group {
            header,
            objects: vec![body.to_vec()],
            end: Ending::More,
        },
        Inbound::GroupEnd {
            alias,
            group,
            complete,
        } => WsFrame::Group {
            header: GroupHeader { alias, group },
            objects: Vec::new(),
            end: match complete {
                true => Ending::Complete,
                false => Ending::Cut,
            },
        },
        Inbound::Datagram { header, payload } => WsFrame::Datagram {
            header,
            payload: payload.to_vec(),
        },
        Inbound::Oversize { .. } | Inbound::Later(_) => return Carry::Skip,
        Inbound::Garbled | Inbound::Closed => return Carry::End,
    };
    Carry::Pass(frame)
}

/// What the hosting node sent a carried session, as its client's outlet takes it. The client's
/// own path decides whether datagrams ride datagrams.
pub fn carried_out(inbound: Inbound, datagrams: bool) -> Carry<Out> {
    let out = match inbound {
        Inbound::Control(Control::Welcome(welcome)) => {
            Out::Control(Control::Welcome(live_wire::Welcome {
                datagrams,
                ..welcome
            }))
        }
        Inbound::Control(control) => Out::Control(control),
        Inbound::Object {
            header,
            object,
            body,
        } => Out::Object {
            header,
            object,
            body,
            priority: CARRIED_PRIORITY,
        },
        Inbound::GroupEnd {
            alias,
            group,
            complete,
        } => Out::GroupEnd {
            alias,
            group,
            complete,
        },
        Inbound::Datagram { header, payload } => Out::Datagram { header, payload },
        Inbound::Oversize { .. } | Inbound::Later(_) => return Carry::Skip,
        Inbound::Garbled | Inbound::Closed => return Carry::End,
    };
    Carry::Pass(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_lingering_link_holds_the_relay_open_until_its_writer_ends() {
        let (links, open) = watch::channel(());
        let (finish, finished) = tokio::sync::oneshot::channel::<()>();
        let writer = tokio::spawn(async move {
            let _ = finished.await;
        });
        let linger = Duration::from_secs(3600);
        let ended = tokio::spawn(lingering(writer, None, "node_closing", linger, Some(open)));
        tokio::task::yield_now().await;
        assert!(futures::FutureExt::now_or_never(links.closed()).is_none());
        finish.send(()).unwrap();
        ended.await.unwrap();
        assert!(futures::FutureExt::now_or_never(links.closed()).is_some());
    }

    type FromClient = Result<Message, std::convert::Infallible>;

    /// A websocket session whose last message is `last`, dropped by the relay: what holds the
    /// relay open, and the client's two ends.
    fn let_go(
        last: Control,
    ) -> (
        watch::Sender<()>,
        futures::channel::mpsc::Sender<FromClient>,
        futures::channel::mpsc::Receiver<Message>,
    ) {
        let (to_node, stream) = futures::channel::mpsc::channel(0);
        let (sink, from_node) = futures::channel::mpsc::channel(8);
        let mut link = Link::websocket(sink, stream, None, &Config::default());
        let (links, open) = watch::channel(());
        link.held_open(open);
        link.outlet.send(Out::Control(last));
        (links, to_node, from_node)
    }

    #[tokio::test]
    async fn a_websocket_is_let_go_once_its_client_answered_the_close_and_not_before() {
        let last = Control::GoAway { in_ms: 1 };
        let (links, mut to_node, mut from_node) = let_go(last.clone());
        let mut heard = Vec::new();
        loop {
            match from_node.next().await.unwrap() {
                Message::Ping(_) => {}
                Message::Binary(bytes) => heard.push(abi::decode::<WsFrame>(&bytes).unwrap()),
                Message::Close(_) => break,
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(heard, [WsFrame::Control(last)]);
        for on_its_way in [Message::Pong(Bytes::new()), Message::Text("late".into())] {
            to_node.send(Ok(on_its_way)).await.unwrap();
        }
        assert!(futures::FutureExt::now_or_never(links.closed()).is_none());
        to_node.send(Ok(Message::Close(None))).await.unwrap();
        links.closed().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_websocket_whose_client_never_answers_the_close_is_let_go_at_linger() {
        let began = tokio::time::Instant::now();
        let (links, to_node, _from_node) = let_go(Control::GoAway { in_ms: 1 });
        links.closed().await;
        let took = began.elapsed();
        assert!(took >= Config::default().linger && took < KEEP_ALIVE);
        while !to_node.is_closed() {
            tokio::task::yield_now().await;
        }
    }

    #[test]
    fn a_datagram_slot_keeps_the_newest_per_track() {
        let (outlet, egress) = outlet(&Config::default());
        let header = |object| DatagramHeader {
            alias: 1,
            group: 0,
            object,
        };
        assert_eq!(
            outlet.send(Out::Datagram {
                header: header(1),
                payload: Bytes::from_static(&[1])
            }),
            Sent::Queued
        );
        assert_eq!(
            outlet.send(Out::Datagram {
                header: header(2),
                payload: Bytes::from_static(&[2])
            }),
            Sent::Superseded
        );
        assert_eq!(
            egress.latest.take(),
            vec![(header(2), Bytes::from_static(&[2]))]
        );
    }

    #[test]
    fn an_ordered_queue_that_overflows_closes_the_connection_as_behind() {
        let config = Config::default();
        let (outlet, _egress) = outlet(&config);
        let message = Out::Control(Control::GoAway { in_ms: 1 });
        for _ in 0..config.session_outbound.get() {
            assert_eq!(outlet.send(message.clone()), Sent::Queued);
        }
        assert_eq!(outlet.send(message), Sent::Behind);
        assert_eq!(outlet.closed(), Some("behind"));
    }

    #[test]
    fn the_last_word_before_a_close_goes_out_whenever_the_close_comes() {
        const CLOSES: usize = 20_000;
        let refused = Out::Control(Control::Refused {
            request: 0,
            code: live_wire::Code::Malformed,
        });
        let (closes, outlets) = std::sync::mpsc::channel::<Outlet>();
        std::thread::scope(|threads| {
            threads.spawn(move || {
                for outlet in outlets {
                    outlet.send(refused.clone());
                    outlet.close("malformed_request");
                }
            });
            for close in 0..CLOSES {
                let (outlet, mut egress) = outlet(&Config::default());
                closes.send(outlet).unwrap();
                let mut heard = 0;
                loop {
                    match egress.ready_now() {
                        Some(Drained::Out(_)) => heard += 1,
                        Some(Drained::Close) => break,
                        Some(Drained::Datagrams(_)) | None => std::hint::spin_loop(),
                    }
                }
                assert_eq!(
                    heard, 1,
                    "close {close} went out before what was sent before it"
                );
            }
            drop(closes);
        });
    }

    #[test]
    fn a_session_closed_as_behind_takes_nothing_more() {
        let config = Config::default();
        let (outlet, mut egress) = outlet(&config);
        let message = Out::Control(Control::GoAway { in_ms: 1 });
        for _ in 0..config.session_outbound.get() {
            assert_eq!(outlet.send(message.clone()), Sent::Queued);
        }
        // the dropped object: the queue is full, the session closes as behind
        assert_eq!(outlet.send(message.clone()), Sent::Behind);
        // the writer frees room, then the group's end arrives: it must be refused
        assert!(egress.ordered.try_recv().is_ok());
        let end = Out::GroupEnd {
            alias: 1,
            group: 0,
            complete: true,
        };
        assert_eq!(outlet.send(end), Sent::Behind);
        let mut left = 0;
        while let Ok(out) = egress.ordered.try_recv() {
            assert!(matches!(out, Out::Control(_)), "a group end was queued");
            left += 1;
        }
        assert_eq!(left, config.session_outbound.get() - 1);
    }

    #[test]
    fn a_websocket_group_numbers_its_objects_across_slices() {
        let header = GroupHeader { alias: 3, group: 7 };
        let mut counting = HashMap::new();
        let first = ws_arrived(
            abi::encode(&WsFrame::Group {
                header,
                objects: vec![vec![1], vec![2]],
                end: Ending::More,
            })
            .into(),
            &mut counting,
        );
        let second = ws_arrived(
            abi::encode(&WsFrame::Group {
                header,
                objects: vec![vec![3]],
                end: Ending::Complete,
            })
            .into(),
            &mut counting,
        );
        let objects: Vec<u32> = first
            .iter()
            .chain(&second)
            .filter_map(|event| match event {
                Inbound::Object { object, .. } => Some(*object),
                _ => None,
            })
            .collect();
        assert_eq!(objects, vec![0, 1, 2]);
        assert!(matches!(
            second.last(),
            Some(Inbound::GroupEnd { complete: true, .. })
        ));
        assert!(counting.is_empty());
    }

    #[test]
    fn a_websocket_frame_over_the_wire_caps_is_garbled_or_oversize() {
        let mut counting = HashMap::new();
        let control = WsFrame::Control(Control::Watch {
            request: 1,
            namespace: "n".repeat(live_wire::CONTROL_BYTES as usize),
        });
        assert!(matches!(
            ws_arrived(abi::encode(&control).into(), &mut counting).as_slice(),
            [Inbound::Garbled]
        ));
        let header = GroupHeader { alias: 3, group: 7 };
        let group = WsFrame::Group {
            header,
            objects: vec![vec![0; MAX_STREAM_OBJECT + 1]],
            end: Ending::Complete,
        };
        assert!(matches!(
            ws_arrived(abi::encode(&group).into(), &mut counting).as_slice(),
            [
                Inbound::Oversize { alias: 3, group: 7 },
                Inbound::GroupEnd {
                    alias: 3,
                    group: 7,
                    complete: false,
                },
            ]
        ));
    }

    #[test]
    fn a_replayed_group_within_one_object_size_is_one_ending_frame() {
        let header = GroupHeader { alias: 1, group: 2 };
        let objects = [Bytes::from_static(b"a"), Bytes::from_static(b"bc")];
        let frames = ws_group_frames(header, &objects, Some(true));
        assert_eq!(
            frames,
            vec![WsFrame::Group {
                header,
                objects: vec![b"a".to_vec(), b"bc".to_vec()],
                end: Ending::Complete
            }]
        );
        assert_eq!(
            ws_group_frames(header, &[], Some(true)),
            vec![WsFrame::Group {
                header,
                objects: Vec::new(),
                end: Ending::Complete
            }]
        );
        assert!(ws_group_frames(header, &[], None).is_empty());
    }

    #[test]
    fn a_replayed_group_past_one_object_size_is_sliced_and_only_the_last_slice_ends_it() {
        let header = GroupHeader { alias: 1, group: 2 };
        let big = Bytes::from(vec![0; MAX_STREAM_OBJECT]);
        let objects = [big.clone(), Bytes::from_static(b"x"), big.clone()];
        let frames = ws_group_frames(header, &objects, Some(true));
        let ends = |frames: &[WsFrame]| -> Vec<Ending> {
            frames
                .iter()
                .map(|frame| match frame {
                    WsFrame::Group { end, .. } => *end,
                    WsFrame::Control(_) | WsFrame::Datagram { .. } => unreachable!(),
                })
                .collect()
        };
        // The one-byte object rides with the first big one (both fit the message); the second
        // big one does not, so it is the frame that ends the group.
        assert_eq!(ends(&frames), vec![Ending::More, Ending::Complete]);
        // A cached group abandoned replays cut, in the frame: nothing is left to infer.
        assert_eq!(
            ends(&ws_group_frames(header, &objects, Some(false))),
            vec![Ending::More, Ending::Cut]
        );
        // Many small objects slice the same way: every frame fits and every object crosses once.
        let small = vec![Bytes::from_static(b"x"); 70_000];
        let sliced = ws_group_frames(header, &small, Some(true));
        assert!(sliced.len() > 1);
        let carried: usize = sliced
            .iter()
            .map(|frame| match frame {
                WsFrame::Group { objects, .. } => objects.len(),
                WsFrame::Control(_) | WsFrame::Datagram { .. } => unreachable!(),
            })
            .sum();
        assert_eq!(carried, 70_000, "every object crosses once");
        let empties = vec![Bytes::new(); 20_000];
        for frame in
            frames
                .iter()
                .chain(&sliced)
                .chain(&ws_group_frames(header, &empties, Some(true)))
        {
            assert!(
                abi::encode(frame).len() <= WS_MESSAGE,
                "each frame fits the socket"
            );
        }
        let open = ws_group_frames(header, &objects, None);
        assert_eq!(open.len(), 2);
        assert!(matches!(
            open.last(),
            Some(WsFrame::Group {
                end: Ending::More,
                ..
            })
        ));
    }

    #[test]
    fn a_cut_frame_from_a_publisher_ends_its_group_short() {
        let mut counting = HashMap::new();
        let header = GroupHeader { alias: 1, group: 2 };
        let cut = WsFrame::Group {
            header,
            objects: vec![b"a".to_vec()],
            end: Ending::Cut,
        };
        let events = ws_arrived(abi::encode(&cut).into(), &mut counting);
        assert!(matches!(
            events.as_slice(),
            [
                Inbound::Object { object: 0, .. },
                Inbound::GroupEnd {
                    complete: false,
                    ..
                }
            ]
        ));
        assert!(counting.is_empty(), "the group is over: its count is gone");
    }

    #[tokio::test]
    async fn a_carried_stream_writes_voice_before_video_and_only_the_newest_group_of_a_track() {
        let config = Config::default();
        let (outlet, egress) = outlet(&config);
        let object = |group| Out::Object {
            header: GroupHeader { alias: 1, group },
            object: 0,
            body: Bytes::from_static(b"v"),
            priority: 128,
        };
        outlet.send(object(0));
        outlet.send(object(0));
        outlet.send(object(1));
        let voice = DatagramHeader {
            alias: 2,
            group: 0,
            object: 0,
        };
        outlet.send(Out::Datagram {
            header: voice,
            payload: Bytes::from_static(b"a"),
        });
        let (ours, mut theirs) = tokio::io::duplex(1 << 16);
        let writer = tokio::spawn(carried_writing(ours, egress, config));
        let mut frames = Vec::new();
        for _ in 0..2 {
            let Read::Frame(bytes) = read_carried(&mut theirs).await else {
                panic!("the stream ended early");
            };
            frames.push(abi::decode::<WsFrame>(&bytes).unwrap());
        }
        assert_eq!(
            frames,
            vec![
                WsFrame::Datagram {
                    header: voice,
                    payload: b"a".to_vec(),
                },
                WsFrame::Group {
                    header: GroupHeader { alias: 1, group: 1 },
                    objects: vec![b"v".to_vec()],
                    end: Ending::More,
                },
            ],
            "group 0, never started, is skipped for group 1"
        );
        outlet.close("session_ended");
        assert!(matches!(read_carried(&mut theirs).await, Read::Ended));
        writer.await.unwrap();
    }
}
