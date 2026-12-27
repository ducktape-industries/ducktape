//! The relayed path: halo's own QUIC carried as packets in a pipe of messages (a WebSocket on a
//! member's HTTPS address), one quinn endpoint per pipe, so a member that takes no UDP from another
//! is reached with the same handshake, admission and lanes.

use std::fmt;
use std::future::Future;
use std::io::{self, IoSliceMut};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::future::Either;
use futures::{Sink, SinkExt as _, Stream, StreamExt as _};
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use tokio::sync::{mpsc, watch};

use crate::quic::Home;

pub type Outbound = Pin<Box<dyn Sink<Bytes, Error = io::Error> + Send>>;
pub type Inbound = Pin<Box<dyn Stream<Item = Result<Bytes, Ended>> + Send>>;

pub struct Pipe {
    pub send: Outbound,
    pub recv: Inbound,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Ended {
    #[error("this side let the relay go")]
    Released,
    #[error("the far end closed the relay with code {code:?}: {reason}")]
    Closed { code: Option<u16>, reason: String },
    #[error("the relay's stream ended with no close")]
    Finished,
    #[error("the relay carried a text message")]
    Text,
    #[error("the relay failed to receive: {0}")]
    Unreceived(String),
    #[error("the relay failed to send: {0}")]
    Unsent(String),
}

#[cfg(feature = "sim")]
impl Pipe {
    pub fn pair() -> (Pipe, Pipe) {
        let (to_far, from_near) = futures::channel::mpsc::unbounded::<Bytes>();
        let (to_near, from_far) = futures::channel::mpsc::unbounded::<Bytes>();
        let near = Pipe {
            send: Box::pin(to_far.sink_map_err(io::Error::other)),
            recv: Box::pin(from_far.map(Ok::<Bytes, Ended>)),
        };
        let far = Pipe {
            send: Box::pin(to_near.sink_map_err(io::Error::other)),
            recv: Box::pin(from_near.map(Ok::<Bytes, Ended>)),
        };
        (near, far)
    }
}

pub(crate) const HERE: SocketAddr =
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 1));
pub(crate) const THERE: SocketAddr =
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 2), 1));

type Arriving = Option<mpsc::Receiver<Bytes>>;

/// A pipe as the socket of one quinn endpoint. The endpoint alone takes what the pipe brings, yet each
/// connection and stream of it holds the socket too, so the pipe ends as it is released, whoever holds it.
pub(crate) struct Session {
    out: mpsc::Sender<Bytes>,
    inbound: Mutex<Arriving>,
    ended: watch::Receiver<Option<Ended>>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Session")
    }
}

impl Session {
    pub(crate) fn over(pipe: Pipe, home: &Home) -> Arc<Session> {
        let (out, outgoing) = mpsc::channel(1);
        let (incoming, inbound) = mpsc::channel(1);
        let (end, ended) = watch::channel(None);
        home.runs(pump(pipe, outgoing, incoming, end));
        Arc::new(Session {
            out,
            inbound: Mutex::new(Some(inbound)),
            ended,
        })
    }

    pub(crate) async fn ended(&self) -> Ended {
        let mut watching = self.ended.clone();
        let ended = watching
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|ended| ended.clone());
        ended.unwrap_or(Ended::Released)
    }

    pub(crate) fn end(&self) -> Option<Ended> {
        self.ended.borrow().clone()
    }

    pub(crate) fn release(&self) {
        *self.inbound() = None;
    }

    fn inbound(&self) -> MutexGuard<'_, Arriving> {
        self.inbound.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn broken(ended: &watch::Receiver<Option<Ended>>, kind: io::ErrorKind) -> io::Error {
    match ended.borrow().clone() {
        Some(ended) => io::Error::new(kind, ended),
        None => kind.into(),
    }
}

async fn unless_released<T>(
    next: impl Future<Output = Option<T>>,
    incoming: &mpsc::Sender<Bytes>,
) -> Result<Option<T>, Ended> {
    let released = incoming.closed();
    futures::pin_mut!(next, released);
    match futures::future::select(next, released).await {
        Either::Left((next, _)) => Ok(next),
        Either::Right(((), _)) => Err(Ended::Released),
    }
}

async fn pump(
    pipe: Pipe,
    mut outgoing: mpsc::Receiver<Bytes>,
    incoming: mpsc::Sender<Bytes>,
    end: watch::Sender<Option<Ended>>,
) {
    let Pipe { mut send, mut recv } = pipe;
    let sending = async {
        while let Ok(Some(packet)) = unless_released(outgoing.recv(), &incoming).await {
            if let Err(error) = send.feed(packet).await {
                return Ended::Unsent(error.to_string());
            }
            while let Ok(more) = outgoing.try_recv() {
                if let Err(error) = send.feed(more).await {
                    return Ended::Unsent(error.to_string());
                }
            }
            if let Err(error) = send.flush().await {
                return Ended::Unsent(error.to_string());
            }
        }
        let _ = send.close().await;
        Ended::Released
    };
    let receiving = async {
        loop {
            let packet = match unless_released(recv.next(), &incoming).await {
                Ok(Some(Ok(packet))) => packet,
                Ok(Some(Err(ended))) | Err(ended) => return ended,
                Ok(None) => return Ended::Finished,
            };
            if incoming.send(packet).await.is_err() {
                return Ended::Released;
            }
        }
    };
    futures::pin_mut!(sending, receiving);
    let (ended, _) = futures::future::select(sending, receiving)
        .await
        .factor_first();
    end.send_replace(Some(ended));
}

type Reserving = Pin<
    Box<dyn Future<Output = Result<mpsc::OwnedPermit<Bytes>, mpsc::error::SendError<()>>> + Send>,
>;

struct Writable {
    out: mpsc::Sender<Bytes>,
    ended: watch::Receiver<Option<Ended>>,
    waiting: Mutex<Option<Reserving>>,
}

impl fmt::Debug for Writable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Writable")
    }
}

impl UdpPoller for Writable {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let waiting = this
            .waiting
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        let out = this.out.clone();
        let reserving = waiting.get_or_insert_with(|| Box::pin(out.reserve_owned()));
        let Poll::Ready(reserved) = reserving.as_mut().poll(cx) else {
            return Poll::Pending;
        };
        *waiting = None;
        match reserved {
            Ok(_room) => Poll::Ready(Ok(())),
            Err(_) => Poll::Ready(Err(broken(&this.ended, io::ErrorKind::BrokenPipe))),
        }
    }
}

impl AsyncUdpSocket for Session {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Writable {
            out: self.out.clone(),
            ended: self.ended.clone(),
            waiting: Mutex::new(None),
        })
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        match self.out.try_send(Bytes::copy_from_slice(transmit.contents)) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => Err(io::ErrorKind::WouldBlock.into()),
            Err(mpsc::error::TrySendError::Closed(_)) => {
                Err(broken(&self.ended, io::ErrorKind::BrokenPipe))
            }
        }
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut inbound = self.inbound();
        let Some(arriving) = inbound.as_mut() else {
            return Poll::Pending;
        };
        let Poll::Ready(packet) = arriving.poll_recv(cx) else {
            return Poll::Pending;
        };
        let Some(packet) = packet else {
            return Poll::Ready(Err(broken(&self.ended, io::ErrorKind::ConnectionAborted)));
        };
        let (Some(buf), Some(slot)) = (bufs.first_mut(), meta.first_mut()) else {
            return Poll::Ready(Ok(0));
        };
        let len = packet.len().min(buf.len());
        buf[..len].copy_from_slice(&packet[..len]);
        *slot = RecvMeta {
            addr: THERE,
            len,
            stride: len,
            ecn: None,
            dst_ip: None,
        };
        Poll::Ready(Ok(1))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(HERE)
    }

    fn may_fragment(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quiet() -> Outbound {
        Box::pin(
            futures::sink::drain::<Bytes>().sink_map_err(|never| -> io::Error { match never {} }),
        )
    }

    fn piped(pipe: Pipe) -> Arc<Session> {
        Session::over(pipe, &Home::here().unwrap())
    }

    fn over(arrivals: Vec<Result<Bytes, Ended>>) -> Arc<Session> {
        let recv = futures::stream::iter(arrivals).chain(futures::stream::pending());
        piped(Pipe {
            send: quiet(),
            recv: Box::pin(recv),
        })
    }

    async fn received(session: &Session) -> io::Result<usize> {
        let mut buf = [0u8; 64];
        let mut bufs = [IoSliceMut::new(&mut buf)];
        let mut meta = [RecvMeta::default()];
        std::future::poll_fn(|cx| session.poll_recv(cx, &mut bufs, &mut meta)).await
    }

    fn sent(session: &Session, contents: &[u8]) -> io::Result<()> {
        session.try_send(&Transmit {
            destination: THERE,
            ecn: None,
            contents,
            segment_size: None,
            src_ip: None,
        })
    }

    #[tokio::test]
    async fn a_close_from_the_far_end_is_the_sessions_end_with_its_code_and_reason() {
        let closed = Ended::Closed {
            code: Some(1001),
            reason: "going away".into(),
        };
        let session = over(vec![Ok(Bytes::from_static(b"one")), Err(closed.clone())]);
        assert_eq!(received(&session).await.unwrap(), 1);
        assert_eq!(session.ended().await, closed);
        assert_eq!(session.end(), Some(closed));
    }

    #[tokio::test]
    async fn quinn_reads_the_end_of_the_pipe_in_the_error_the_socket_answers() {
        let closed = Ended::Closed {
            code: None,
            reason: String::new(),
        };
        let session = over(vec![Err(closed.clone())]);
        session.ended().await;
        let error = received(&session).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
        let inner = error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<Ended>());
        assert_eq!(inner, Some(&closed));
        let error = sent(&session, b"late").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        let inner = error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<Ended>());
        assert_eq!(inner, Some(&closed));
    }

    #[tokio::test]
    async fn a_stream_that_ends_with_no_close_says_so() {
        let session = piped(Pipe {
            send: quiet(),
            recv: Box::pin(futures::stream::empty()),
        });
        assert_eq!(session.ended().await, Ended::Finished);
    }

    #[tokio::test(start_paused = true)]
    async fn a_released_session_ends_its_pipe_while_it_is_held_and_packets_wait_to_be_taken() {
        let waiting = || Ok(Bytes::from_static(b"late"));
        let session = over(vec![waiting(), waiting(), waiting()]);
        session.release();
        let ended = tokio::time::timeout(crate::quic::IDLE, session.ended()).await;
        assert_eq!(ended, Ok(Ended::Released));
    }

    #[tokio::test(start_paused = true)]
    async fn a_released_session_ends_its_pipe_while_a_send_waits_for_a_far_end_that_takes_nothing()
    {
        let stuck = quiet().with(|_: Bytes| futures::future::pending::<Result<Bytes, io::Error>>());
        let session = piped(Pipe {
            send: Box::pin(stuck),
            recv: Box::pin(futures::stream::pending()),
        });
        sent(&session, b"out").unwrap();
        session.release();
        let ended = tokio::time::timeout(crate::quic::IDLE, session.ended()).await;
        assert_eq!(ended, Ok(Ended::Released));
    }

    #[tokio::test]
    async fn a_send_that_fails_ends_the_session_with_its_error() {
        let refused = quiet().with(|_: Bytes| {
            futures::future::ready(Err::<Bytes, io::Error>(io::Error::other("refused")))
        });
        let session = piped(Pipe {
            send: Box::pin(refused),
            recv: Box::pin(futures::stream::pending()),
        });
        sent(&session, b"out").unwrap();
        assert_eq!(session.ended().await, Ended::Unsent("refused".into()));
    }
}
