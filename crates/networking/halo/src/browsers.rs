//! Browsers that link to this computer by plain WebRTC, over the sockets halo holds already. A packet's
//! first byte tells a browser's from QUIC's (RFC 9443). One is taken by the name an answer gave, as the
//! answer to a check this computer sent there, or from an address that answered one. What an offer says of
//! where its browser is counts for nothing, since anyone may name anyone's address: an introducer that
//! passed the answer on says where it sees whoever calls that name, and keeps the packet to itself. The
//! offer and the answer name each end's certificate, so whoever passes them on reads nothing the two say.

mod link;
mod offering;
mod stun;

use std::collections::HashMap;
use std::fmt;
use std::future::poll_fn;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Instant;

use bytes::Bytes;
use connections::Held;
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use str0m::change::SdpOffer;
use str0m::error::SdpError;
use str0m::net::Protocol;
use str0m::{Candidate, RtcConfig, RtcError};
use tokio::sync::mpsc;

use crate::quic::canonical;
pub(crate) use link::End;
pub use link::{Browser, Stream};
pub use offering::Offering;
pub(crate) use stun::name_given;
use stun::{Stun, name_in};

/// What is sent and not yet acknowledged, over all of a browser's streams.
const WINDOW: usize = 1 << 20;
/// How many packets wait for a browser's end to read them; UDP loses the rest.
const UNREAD: usize = 1024;
/// At how many addresses one browser is, so that nobody has this computer flood others: a phone on two
/// networks has four.
pub(crate) const ADDRESSES: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum Unmet {
    #[error("the offer is not one a browser makes: {0}")]
    Unread(#[from] SdpError),
    #[error("no answer to the offer: {0}")]
    Unanswered(#[from] RtcError),
    #[error("another browser's link goes by the name in the answer")]
    Taken,
    #[error("the introducer that brought the offer is gone: {0}")]
    Untold(#[from] io::Error),
}

/// Which of halo's sockets a packet goes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Through {
    Main,
    Door,
}

/// An address this computer is reached at, and the one of its own that packets there come to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Front {
    pub(crate) told: SocketAddr,
    pub(crate) base: SocketAddr,
    pub(crate) through: Through,
}

struct Packet {
    place: Place,
    to: Option<IpAddr>,
    bytes: Bytes,
}

type Place = (Through, SocketAddr);

/// Whose packets are whose. Each is known by its number from the first of its names on.
#[derive(Default)]
struct Known {
    last: u64,
    here: HashMap<u64, mpsc::Sender<Packet>>,
    names: HashMap<String, u64>,
    /// Everyone who sent a check to an address. Each knows by the check's number whether an answer is to one of theirs.
    asked: HashMap<Place, Vec<u64>>,
    /// Whose an address is, since it answered a check of theirs.
    places: HashMap<Place, u64>,
}

impl Known {
    fn called(&mut self, name: String) -> Option<(u64, mpsc::Receiver<Packet>)> {
        if self.names.contains_key(&name) {
            return None;
        }
        let (comes, packets) = mpsc::channel(UNREAD);
        self.last += 1;
        self.here.insert(self.last, comes);
        self.names.insert(name, self.last);
        Some((self.last, packets))
    }

    fn whose(&self, place: &Place, packet: &[u8]) -> &[u64] {
        let one = match Stun::of(packet) {
            Some(Stun::Answer) => return self.asked.get(place).map_or(&[], Vec::as_slice),
            Some(Stun::Request) => name_in(packet).and_then(|name| self.names.get(name)),
            None => self.places.get(place),
        };
        one.map_or(&[], std::slice::from_ref)
    }

    fn asks(&mut self, place: Place, number: u64) {
        self.asked.entry(place).or_default().push(number);
    }

    fn answered(&mut self, place: Place, number: u64) {
        self.places.insert(place, number);
    }

    fn forget(&mut self, number: u64) {
        self.here.remove(&number);
        self.names.retain(|_, one| *one != number);
        self.places.retain(|_, one| *one != number);
        self.asked.retain(|_, all| {
            all.retain(|one| *one != number);
            !all.is_empty()
        });
    }
}

/// The packets that come to whoever goes by one name, until this is dropped.
pub(crate) struct Calls {
    browsers: Arc<Browsers>,
    number: u64,
    packets: mpsc::Receiver<Packet>,
}

impl Calls {
    pub(crate) async fn seen(&mut self) -> Option<SocketAddr> {
        let (_, from) = self.packets.recv().await?.place;
        Some(from)
    }
}

impl Drop for Calls {
    fn drop(&mut self) {
        self.browsers.known().forget(self.number);
    }
}

/// Halo's sockets as browsers share them, and the browsers known at them.
#[derive(Default)]
pub(crate) struct Browsers {
    main: Mutex<Option<Arc<dyn AsyncUdpSocket>>>,
    door: Mutex<Option<Arc<dyn AsyncUdpSocket>>>,
    known: Mutex<Known>,
}

impl fmt::Debug for Browsers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Browsers")
    }
}

/// A socket of halo's that gives QUIC what is QUIC's.
#[derive(Debug)]
struct Shared {
    socket: Arc<dyn AsyncUdpSocket>,
    through: Through,
    browsers: Arc<Browsers>,
}

impl AsyncUdpSocket for Shared {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        self.socket.clone().create_io_poller()
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        self.socket.try_send(transmit)
    }

    /// A browser's packets are left empty, which quinn passes over.
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        loop {
            let count = ready!(self.socket.poll_recv(cx, bufs, meta))?;
            let mut any = count == 0;
            for (buf, meta) in bufs.iter().zip(meta.iter_mut()).take(count) {
                let came = buf.get(..meta.len).unwrap_or_default();
                if came.first().is_some_and(of_a_browser) {
                    self.browsers.came(self.through, meta, came);
                    meta.len = 0;
                } else {
                    any = true;
                }
            }
            if any {
                return Poll::Ready(Ok(count));
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        self.socket.max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.socket.max_receive_segments()
    }

    fn may_fragment(&self) -> bool {
        self.socket.may_fragment()
    }
}

/// STUN and DTLS, whose first bytes no packet of QUIC's has while its fixed bit is set.
fn of_a_browser(first: &u8) -> bool {
    matches!(first, 0..=3 | 20..=63)
}

impl Browsers {
    pub(crate) fn share(
        self: &Arc<Self>,
        through: Through,
        socket: Arc<dyn AsyncUdpSocket>,
    ) -> Arc<dyn AsyncUdpSocket> {
        *self.socket(through) = Some(socket.clone());
        Arc::new(Shared {
            socket,
            through,
            browsers: self.clone(),
        })
    }

    fn socket(&self, through: Through) -> MutexGuard<'_, Option<Arc<dyn AsyncUdpSocket>>> {
        let socket = match through {
            Through::Main => &self.main,
            Through::Door => &self.door,
        };
        socket.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn came(&self, through: Through, meta: &RecvMeta, came: &[u8]) {
        let place = (through, canonical(meta.addr));
        let known = self.known();
        for bytes in came.chunks(meta.stride.max(1)) {
            let whose = known.whose(&place, bytes).iter();
            for browser in whose.filter_map(|number| known.here.get(number)) {
                let packet = Packet {
                    place,
                    to: meta.dst_ip,
                    bytes: Bytes::copy_from_slice(bytes),
                };
                browser.try_send(packet).ok();
            }
        }
    }

    pub(crate) fn called(self: &Arc<Self>, name: &str) -> Result<Calls, Unmet> {
        let called = self.known().called(name.to_owned());
        let (number, packets) = called.ok_or(Unmet::Taken)?;
        Ok(Calls {
            browsers: self.clone(),
            number,
            packets,
        })
    }

    /// Every browser's end ends once nothing more can come to it.
    pub(crate) fn close(&self) {
        *self.known() = Known::default();
    }

    async fn send(&self, (through, to): Place, near: Option<IpAddr>, contents: &[u8]) {
        let Some(socket) = self.socket(through).clone() else {
            return;
        };
        let six = socket.local_addr().is_ok_and(|at| at.is_ipv6());
        let destination = match to.ip() {
            IpAddr::V4(ip) if six => SocketAddr::new(ip.to_ipv6_mapped().into(), to.port()),
            _ => to,
        };
        let transmit = Transmit {
            destination,
            ecn: None,
            contents,
            segment_size: None,
            src_ip: near,
        };
        let mut writable = None;
        while let Err(error) = socket.try_send(&transmit) {
            if error.kind() != io::ErrorKind::WouldBlock {
                return;
            }
            let poller = writable.get_or_insert_with(|| socket.clone().create_io_poller());
            if poll_fn(|cx| poller.as_mut().poll_writable(cx))
                .await
                .is_err()
            {
                return;
            }
        }
    }

    pub(crate) fn answers(
        self: &Arc<Self>,
        offer: &str,
        fronts: Vec<Front>,
        held: Held,
    ) -> Result<(String, End, Browser), Unmet> {
        let offer = SdpOffer::from_sdp_string(&unaddressed(offer))?;
        let mut rtc = RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .clear_codecs()
            .set_sctp_max_buffered_amount(WINDOW)
            .build(Instant::now());
        for front in &fronts {
            let candidate = match front.told == front.base {
                true => Candidate::host(front.told, Protocol::Udp),
                false => Candidate::server_reflexive(front.told, front.base, Protocol::Udp),
            };
            if let Ok(candidate) = candidate {
                rtc.add_local_candidate(candidate);
            }
        }
        let answer = rtc.sdp_api().accept_offer(offer)?.to_sdp_string();
        // str0m takes a check only at an address it was given as this computer's own. Given here, once the
        // answer is written, they are not in it.
        for front in &fronts {
            if let Ok(own) = Candidate::host(front.base, Protocol::Udp) {
                rtc.add_local_candidate(own);
            }
        }
        let name = rtc.direct_api().local_ice_credentials().ufrag;
        let calls = self.called(&name)?;
        let (end, browser) = End::of(rtc, calls, fronts, held);
        Ok((answer, end, browser))
    }
}

fn unaddressed(offer: &str) -> String {
    let lines = offer
        .lines()
        .filter(|line| !line.starts_with("a=candidate:"));
    lines.flat_map(|line| [line, "\r\n"]).collect()
}

#[cfg(test)]
mod tests;
