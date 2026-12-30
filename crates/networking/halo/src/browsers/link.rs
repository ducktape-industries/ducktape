//! This computer's end of one browser's link, whose data channels are streams of bytes: every one a
//! browser opens that keeps what is sent on it whole and in order.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Instant;

use bytes::{Buf as _, Bytes};
use connections::Held;
use futures::channel::mpsc as pieces;
use futures::stream::{BoxStream, Fuse, SelectAll};
use futures::{StreamExt as _, stream};
use str0m::channel::{ChannelId, Reliability};
use str0m::net::{Protocol, Receive, Transmit};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcError};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::mpsc;

use super::stun::{Number, Stun, number};
use super::{ADDRESSES, Calls, Front, Packet, Place};
use crate::quic::{IDLE, STREAMS_A_LINK_STARTS_WITH};

/// The most of a stream one message holds: every browser takes as much.
const MESSAGE: usize = 16 << 10;
/// How many messages of a stream wait to be sent before its writer waits too.
const UNSENT: usize = 2;
/// How many of the checks sent to an address wait for an answer: str0m sends one every three seconds at
/// the slowest and goes by none older than the last nine from each of this computer's addresses.
const CHECKS: usize = 32;

/// A browser that was answered. It is let go once this is dropped.
pub struct Browser {
    streams: mpsc::UnboundedReceiver<Stream>,
}

impl Browser {
    pub async fn accept(&mut self) -> Option<Stream> {
        self.streams.recv().await
    }
}

/// A data channel of a browser's as a stream of bytes, however they were cut into messages.
pub struct Stream {
    pub protocol: String,
    held: Held,
    came: mpsc::UnboundedReceiver<Bytes>,
    left: Bytes,
    goes: pieces::Sender<Bytes>,
}

impl Stream {
    pub fn held(&self) -> &Held {
        &self.held
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        while this.left.is_empty() {
            let Some(bytes) = ready!(this.came.poll_recv(cx)) else {
                return Poll::Ready(Ok(()));
            };
            this.left = bytes;
        }
        let count = this.left.len().min(buf.remaining());
        buf.put_slice(&this.left[..count]);
        this.left.advance(count);
        if this.left.is_empty() {
            this.left = Bytes::new();
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let gone = |_| io::Error::from(io::ErrorKind::BrokenPipe);
        let goes = &mut self.get_mut().goes;
        ready!(goes.poll_ready(cx)).map_err(gone)?;
        let count = buf.len().min(MESSAGE);
        goes.start_send(Bytes::copy_from_slice(&buf[..count]))
            .map_err(gone)?;
        Poll::Ready(Ok(count))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().goes.disconnect();
        Poll::Ready(Ok(()))
    }
}

/// A piece a stream wrote, or that it writes no more.
type Written = (ChannelId, Option<Bytes>);

/// An address the browser was sent packets at.
#[derive(Default)]
struct Toward {
    /// The address of this computer that heard it there.
    near: Option<IpAddr>,
    /// The checks sent there, by number, the newest last.
    checks: VecDeque<Number>,
}

pub(crate) struct End {
    pub(super) rtc: Rtc,
    calls: Calls,
    fronts: Vec<Front>,
    /// Where the browser is, by its own calls here or as it is seen elsewhere, at most [`ADDRESSES`].
    /// Every place it is sent anything at is one of these.
    addresses: Vec<SocketAddr>,
    places: HashMap<Place, Toward>,
    /// Where an introducer sees the browser, until the two are linked.
    seen: Fuse<BoxStream<'static, SocketAddr>>,
    channels: HashMap<ChannelId, mpsc::UnboundedSender<Bytes>>,
    written: SelectAll<BoxStream<'static, Written>>,
    unsent: Option<Written>,
    /// Streams written to their end, closed once the browser has all of them.
    ending: Vec<ChannelId>,
    opened: mpsc::UnboundedSender<Stream>,
    held: Held,
}

impl End {
    pub(super) fn of(rtc: Rtc, calls: Calls, fronts: Vec<Front>, held: Held) -> (End, Browser) {
        let (opened, streams) = mpsc::unbounded_channel();
        let end = End {
            rtc,
            calls,
            fronts,
            addresses: Vec::new(),
            places: HashMap::new(),
            seen: stream::empty().boxed().fuse(),
            channels: HashMap::new(),
            written: SelectAll::new(),
            unsent: None,
            ending: Vec::new(),
            opened,
            held,
        };
        (end, Browser { streams })
    }

    /// Goes on until the browser is gone, this computer lets it go, or nobody takes its streams. The
    /// browser is sent nothing before it called here itself or was `seen` somewhere.
    pub(crate) async fn runs(mut self, seen: BoxStream<'static, SocketAddr>) {
        self.seen = seen.fuse();
        if let Err(error) = self.goes_on().await {
            tracing::debug!(target: "ducktape::halo", %error, "a browser's link failed");
        }
    }

    async fn goes_on(mut self) -> Result<(), RtcError> {
        let over = self.held.over();
        let opened = self.opened.clone();
        let mut heard = Instant::now();
        tokio::pin!(over);
        self.rtc.handle_input(Input::Timeout(heard))?;
        while self.rtc.is_alive() {
            let due = self.settle().await?;
            if self.write()? || self.close() {
                continue;
            }
            let silent = heard + IDLE;
            let room = self.unsent.is_none();
            tokio::select! {
                () = &mut over => break,
                () = opened.closed() => break,
                () = tokio::time::sleep_until(silent.into()) => break,
                () = tokio::time::sleep_until(due.into()) => {
                    self.rtc.handle_input(Input::Timeout(Instant::now()))?;
                }
                came = self.calls.packets.recv() => {
                    let Some(packet) = came else {
                        break;
                    };
                    heard = Instant::now();
                    self.take(heard, packet)?;
                }
                Some(at) = self.seen.next() => self.goes_to(at),
                Some(written) = self.written.next(), if room => self.unsent = Some(written),
            }
        }
        Ok(())
    }

    /// Sends checks where the browser was seen. A browser is seen by a check it sends after those to this
    /// computer, so this one's come to it second: some carriers lose whatever a phone sends to an address
    /// that sent to it first.
    pub(super) fn goes_to(&mut self, at: SocketAddr) {
        let there = Candidate::host(at, Protocol::Udp).ok();
        if let Some(there) = there.filter(|_| self.is_at(at)) {
            self.rtc.add_remote_candidate(there);
        }
    }

    /// Whether this is an address of the browser's, as each is while there is room for one more.
    fn is_at(&mut self, at: SocketAddr) -> bool {
        let is_known = self.addresses.contains(&at);
        let is_one_more = !is_known && self.addresses.len() < ADDRESSES;
        if is_one_more {
            self.addresses.push(at);
        }
        is_known || is_one_more
    }

    pub(super) fn take(&mut self, now: Instant, packet: Packet) -> Result<(), RtcError> {
        let (through, source) = packet.place;
        let of =
            |front: &&Front| front.through == through && front.base.is_ipv4() == source.is_ipv4();
        let Some(front) = self.fronts.iter().find(of) else {
            return Ok(());
        };
        let Ok(contents) = packet.bytes.as_ref().try_into() else {
            return Ok(());
        };
        let mut toward = self.places.get_mut(&packet.place);
        if let Some(toward) = &mut toward {
            toward.near = packet.to;
        }
        let came = Receive {
            proto: Protocol::Udp,
            source,
            destination: front.base,
            contents,
        };
        let came = Input::Receive(now, came);
        match Stun::of(&packet.bytes) {
            Some(Stun::Answer) => {
                // str0m takes an answer to any check of its own, whichever address that one went to.
                let sent = toward.zip(number(&packet.bytes));
                let is_from_there =
                    sent.is_some_and(|(there, number)| there.checks.contains(&number));
                if !is_from_there || !self.rtc.accepts(&came) {
                    return Ok(());
                }
                let mut known = self.calls.browsers.known();
                known.answered(packet.place, self.calls.number);
            }
            // str0m answers a call from any address, and calls each back.
            Some(Stun::Request) if !self.rtc.accepts(&came) || !self.is_at(source) => {
                return Ok(());
            }
            _ => {}
        }
        self.rtc.handle_input(came)
    }

    pub(super) async fn settle(&mut self) -> Result<Instant, RtcError> {
        loop {
            match self.rtc.poll_output()? {
                Output::Timeout(due) => return Ok(due),
                Output::Transmit(packet) => self.send(packet).await,
                Output::Event(event) => self.hear(event),
            }
        }
    }

    async fn send(&mut self, packet: Transmit) {
        let is_from = |front: &&Front| front.base == packet.source;
        let Some(front) = self.fronts.iter().find(is_from) else {
            return;
        };
        let place = (front.through, packet.destination);
        let calls = &self.calls;
        let toward = self.places.entry(place).or_insert_with(|| {
            calls.browsers.known().asks(place, calls.number);
            Toward::default()
        });
        if Stun::of(&packet.contents) == Some(Stun::Request) {
            toward.checks.extend(number(&packet.contents));
            let older = toward.checks.len().saturating_sub(CHECKS);
            toward.checks.drain(..older);
        }
        let near = toward.near;
        calls.browsers.send(place, near, &packet.contents).await;
    }

    fn hear(&mut self, event: Event) {
        match event {
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                self.rtc.disconnect();
            }
            Event::IceConnectionStateChange(state) if state.is_connected() => {
                self.seen = stream::empty().boxed().fuse();
            }
            Event::ChannelOpen(id, _) => self.open(id),
            Event::ChannelData(came) => {
                if let Some(stream) = self.channels.get(&came.id) {
                    let kept = self.held.keeps(came.data.len() as u64);
                    stream.send(kept.with(came.data.into())).ok();
                }
            }
            Event::ChannelClose(id) => {
                self.channels.remove(&id);
            }
            _ => {}
        }
    }

    fn open(&mut self, id: ChannelId) {
        let config = self.rtc.channel(id).and_then(|one| one.config().cloned());
        let whole = config
            .filter(|config| config.ordered && matches!(config.reliability, Reliability::Reliable));
        let room = self.channels.len() < STREAMS_A_LINK_STARTS_WITH as usize;
        let Some(config) = whole.filter(|_| room) else {
            self.rtc.direct_api().close_data_channel(id);
            return;
        };
        let (comes, came) = mpsc::unbounded_channel();
        let (goes, written) = pieces::channel(UNSENT);
        self.channels.insert(id, comes);
        let written = written.map(Some).chain(stream::iter([None]));
        self.written
            .push(written.map(move |piece| (id, piece)).boxed());
        let stream = Stream {
            protocol: config.protocol,
            held: self.held.clone(),
            came,
            left: Bytes::new(),
            goes,
        };
        self.opened.send(stream).ok();
    }

    fn write(&mut self) -> Result<bool, RtcError> {
        let Some((id, piece)) = self.unsent.take() else {
            return Ok(false);
        };
        let Some(piece) = piece else {
            self.ending.push(id);
            return Ok(true);
        };
        let Some(mut channel) = self.rtc.channel(id) else {
            return Ok(true);
        };
        let went = channel.write(true, &piece)?;
        if !went {
            self.unsent = Some((id, Some(piece)));
        }
        Ok(went)
    }

    /// Closes each stream written to its end that the browser has whole, and says whether any was.
    fn close(&mut self) -> bool {
        let before = self.ending.len();
        self.ending.retain(|id| {
            let left = self.rtc.channel(*id).map(|mut one| one.buffered_amount());
            if left == Some(0) {
                self.rtc.direct_api().close_data_channel(*id);
            }
            left.is_some_and(|left| left > 0)
        });
        self.ending.len() < before
    }
}
