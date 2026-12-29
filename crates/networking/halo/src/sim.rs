//! An in-memory medium for tests: every node that joins one `SimNet` reaches every other by
//! key, streams are in-memory pipes whose far end has gone once it is dropped, and datagrams are
//! dropped when the receiver's queue is full.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use bytes::Bytes;
use commonware_cryptography::ed25519::PublicKey;
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};
use tokio::sync::{mpsc, watch};

use crate::transport::{Ends, Error, Transport};

const WINDOW: usize = 64 << 10;
const DATAGRAM_QUEUE: usize = 1024;

struct Inbox {
    streams: mpsc::UnboundedSender<(PublicKey, SimStream)>,
    datagrams: mpsc::Sender<(PublicKey, Bytes)>,
}

#[derive(Default)]
pub struct SimNet {
    inboxes: Mutex<HashMap<PublicKey, Inbox>>,
}

pub struct SimLink {
    me: PublicKey,
    net: Arc<SimNet>,
    streams: tokio::sync::Mutex<mpsc::UnboundedReceiver<(PublicKey, SimStream)>>,
    datagrams: tokio::sync::Mutex<mpsc::Receiver<(PublicKey, Bytes)>>,
}

/// One end of an in-memory stream: its far end sees it gone once `_held_here` drops with it.
pub struct SimStream {
    pipe: DuplexStream,
    _held_here: watch::Sender<()>,
    held_there: watch::Receiver<()>,
    finished_here: Arc<AtomicBool>,
}

fn piped() -> (SimStream, SimStream) {
    let (ours, theirs) = tokio::io::duplex(WINDOW);
    let (held_by_us, watched_by_them) = watch::channel(());
    let (held_by_them, watched_by_us) = watch::channel(());
    let our_end = SimStream {
        pipe: ours,
        _held_here: held_by_us,
        held_there: watched_by_us,
        finished_here: Arc::default(),
    };
    let their_end = SimStream {
        pipe: theirs,
        _held_here: held_by_them,
        held_there: watched_by_them,
        finished_here: Arc::default(),
    };
    (our_end, their_end)
}

impl Ends for SimStream {
    fn ended(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut held_there = self.held_there.clone();
        let finished_here = self.finished_here.clone();
        async move {
            while held_there.changed().await.is_ok() {}
            let finished_before_its_far_end_let_go = finished_here.load(Ordering::Acquire);
            if finished_before_its_far_end_let_go {
                std::future::pending::<()>().await;
            }
        }
    }
}

impl AsyncRead for SimStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().pipe).poll_read(cx, buf)
    }
}

impl AsyncWrite for SimStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().pipe).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().pipe).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let shut = Pin::new(&mut this.pipe).poll_shutdown(cx);
        if let Poll::Ready(Ok(())) = shut {
            this.finished_here.store(true, Ordering::Release);
        }
        shut
    }
}

impl SimNet {
    pub fn new() -> Arc<SimNet> {
        Arc::new(SimNet::default())
    }

    pub fn join(self: &Arc<SimNet>, me: PublicKey) -> SimLink {
        let (streams, accepted) = mpsc::unbounded_channel();
        let (datagrams, received) = mpsc::channel(DATAGRAM_QUEUE);
        self.inboxes
            .lock()
            .expect("the sim lock is never poisoned")
            .insert(me.clone(), Inbox { streams, datagrams });
        SimLink {
            me,
            net: self.clone(),
            streams: tokio::sync::Mutex::new(accepted),
            datagrams: tokio::sync::Mutex::new(received),
        }
    }
}

impl Transport for SimLink {
    type Stream = SimStream;

    async fn connect(&self, to: &PublicKey) -> Result<SimStream, Error> {
        let (ours, theirs) = piped();
        let inboxes = self
            .net
            .inboxes
            .lock()
            .expect("the sim lock is never poisoned");
        let inbox = inboxes
            .get(to)
            .ok_or_else(|| Error::Unreachable(to.clone()))?;
        inbox
            .streams
            .send((self.me.clone(), theirs))
            .map_err(|_| Error::Unreachable(to.clone()))?;
        Ok(ours)
    }

    fn away(&self, key: &PublicKey) -> bool {
        let inboxes = self
            .net
            .inboxes
            .lock()
            .expect("the sim lock is never poisoned");
        !inboxes.contains_key(key)
    }

    async fn accept(&self) -> Option<(PublicKey, SimStream)> {
        self.streams.lock().await.recv().await
    }

    async fn send_datagram(&self, to: &PublicKey, frame: Bytes) -> Result<(), Error> {
        let inboxes = self
            .net
            .inboxes
            .lock()
            .expect("the sim lock is never poisoned");
        let inbox = inboxes
            .get(to)
            .ok_or_else(|| Error::Unreachable(to.clone()))?;
        let _ = inbox.datagrams.try_send((self.me.clone(), frame));
        Ok(())
    }

    async fn recv_datagram(&self) -> Option<(PublicKey, Bytes)> {
        self.datagrams.lock().await.recv().await
    }
}
