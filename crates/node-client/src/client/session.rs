//! A client's session with its node on one websocket: each ask is answered whole under its id and
//! what is told an asker that left is dropped, a head it pinned keeps the session and is let go when
//! its handle drops, and the socket ending fails every ask still waiting, so the next opens another.
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::{Sink, SinkExt as _, Stream, StreamExt as _};
use reqwest::StatusCode;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use super::{Client, PinnedHead, Socket, framed_pinned, read_as, unanswered};
use crate::wire::{SessionAsk, SessionAsked, SessionRoute, SessionTold, Told, route};
use crate::{Error, Result};

pub(super) struct Session {
    open: tokio::sync::Mutex<Option<Open>>,
    asked: AtomicU64,
    sockets: AtomicU64,
}

struct Open {
    asks: mpsc::UnboundedSender<Asking>,
    driving: tokio::task::AbortHandle,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.driving.abort();
    }
}

enum Asking {
    Ask(SessionAsk, Asker),
    Release(u64),
}

type Asker = oneshot::Sender<Result<Heard>>;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Heard {
    pub(super) status: StatusCode,
    pub(super) body: Vec<u8>,
}

struct Released {
    asks: mpsc::UnboundedSender<Asking>,
    pinned_by: u64,
}

impl Drop for Released {
    fn drop(&mut self) {
        let _ = self.asks.send(Asking::Release(self.pinned_by));
    }
}

impl Session {
    pub(super) fn new() -> Session {
        Session {
            open: tokio::sync::Mutex::new(None),
            asked: AtomicU64::new(1),
            sockets: AtomicU64::new(0),
        }
    }

    pub(super) fn connection(&self) -> u64 {
        self.sockets.load(Ordering::Relaxed)
    }

    async fn opened(&self, client: &Client) -> Result<mpsc::UnboundedSender<Asking>> {
        let mut open = self.open.lock().await;
        let held = open.as_ref().filter(|held| !held.asks.is_closed());
        if let Some(held) = held {
            return Ok(held.asks.clone());
        }
        let base = client.base.replacen("http", "ws", 1);
        let unbounded = WebSocketConfig {
            max_message_size: None,
            max_frame_size: None,
            ..WebSocketConfig::default()
        };
        let url = format!("{base}{}", route::SESSION);
        let socket = client.websocket(url, Some(unbounded)).await?;
        self.sockets.fetch_add(1, Ordering::Relaxed);
        let (asks, asking) = mpsc::unbounded_channel();
        let driving = tokio::spawn(driven(socket, asking)).abort_handle();
        *open = Some(Open {
            asks: asks.clone(),
            driving,
        });
        Ok(asks)
    }

    async fn asking(
        &self,
        client: &Client,
        route: SessionRoute,
        pass: Option<String>,
        body: Vec<u8>,
    ) -> Result<(Released, oneshot::Receiver<Result<Heard>>)> {
        let asks = Box::pin(self.opened(client)).await?;
        let id = self.asked.fetch_add(1, Ordering::Relaxed);
        let (asker, answer) = oneshot::channel();
        let asked = SessionAsked::Route { route, body };
        let ask = SessionAsk { id, pass, asked };
        let sent = asks.send(Asking::Ask(ask, asker));
        sent.map_err(|_| Error::Closed)?;
        let pinned_by = id;
        Ok((Released { asks, pinned_by }, answer))
    }

    pub(super) async fn asked(
        &self,
        client: &Client,
        route: SessionRoute,
        pass: Option<String>,
        body: Vec<u8>,
    ) -> Result<Heard> {
        let (_, answer) = self.asking(client, route, pass, body).await?;
        answer.await.map_err(|_| Error::Closed)?
    }

    pub(super) async fn pinned(
        self: &Arc<Self>,
        client: &Client,
        route: SessionRoute,
        pass: Option<String>,
    ) -> Result<PinnedHead> {
        let (held, answer) = self.asking(client, route, pass, Vec::new()).await?;
        let mut heard = answer.await.map_err(|_| Error::Closed)??;
        if heard.status != StatusCode::OK {
            return Err(unanswered(heard.status, &heard.body));
        }
        let Some(pinned) = framed_pinned(&mut heard.body) else {
            return Err(Error::Closed);
        };
        Ok(PinnedHead {
            pinned: pinned?,
            _held: Box::new((held, self.clone())),
        })
    }
}

impl Heard {
    pub(super) fn answered<T: borsh::BorshDeserialize>(self) -> Result<T> {
        read_as(self.status, &self.body)
    }
}

type Waiting = (u64, Asker);

struct Answering {
    asker: Asker,
    status: Option<StatusCode>,
    body: Vec<u8>,
}

impl Answering {
    fn of(asker: Asker) -> Answering {
        Answering {
            asker,
            status: None,
            body: Vec::new(),
        }
    }

    fn told(mut self, told: Told) -> Option<Answering> {
        if self.asker.is_closed() {
            return None;
        }
        let heard = match told {
            Told::Status(status) => {
                self.status = StatusCode::from_u16(status).ok();
                return Some(self);
            }
            Told::Body(bytes) => {
                self.body.extend_from_slice(&bytes);
                return Some(self);
            }
            Told::Ended => self.status.ok_or(Error::Closed).map(|status| Heard {
                status,
                body: self.body,
            }),
            Told::Cut(_) => Err(Error::Cut),
        };
        let _ = self.asker.send(heard);
        None
    }
}

async fn driven(socket: Socket, asks: mpsc::UnboundedReceiver<Asking>) {
    let (asking, telling) = socket.split();
    over(asking, telling, asks).await;
}

async fn over<N, T, Failed>(asking: N, telling: T, asks: mpsc::UnboundedReceiver<Asking>)
where
    N: Sink<Message> + Unpin,
    T: Stream<Item = std::result::Result<Message, Failed>> + Unpin,
{
    let (waiting, waited) = mpsc::unbounded_channel();
    tokio::select! {
        () = sent(asking, asks, waiting) => {}
        () = received(telling, waited) => {}
    }
}

async fn sent<N: Sink<Message> + Unpin>(
    mut node: N,
    mut asks: mpsc::UnboundedReceiver<Asking>,
    waiting: mpsc::UnboundedSender<Waiting>,
) {
    while let Some(asking) = asks.recv().await {
        let ask = match asking {
            Asking::Ask(ask, asker) => {
                if waiting.send((ask.id, asker)).is_err() {
                    return;
                }
                ask
            }
            Asking::Release(pinned_by) => SessionAsk {
                id: 0,
                pass: None,
                asked: SessionAsked::Release(pinned_by),
            },
        };
        let ask = Message::Binary(abi::encode(&ask));
        if node.send(ask).await.is_err() {
            return;
        }
    }
}

async fn received<T, Failed>(mut node: T, mut waited: mpsc::UnboundedReceiver<Waiting>)
where
    T: Stream<Item = std::result::Result<Message, Failed>> + Unpin,
{
    let mut waiting: BTreeMap<u64, Answering> = BTreeMap::new();
    while let Some(Ok(message)) = node.next().await {
        let Message::Binary(bytes) = message else {
            continue;
        };
        let Ok(SessionTold { id, told }) = abi::decode(&bytes) else {
            return;
        };
        while let Ok((asked, asker)) = waited.try_recv() {
            waiting.insert(asked, Answering::of(asker));
        }
        let answering = waiting
            .remove(&id)
            .and_then(|answering| answering.told(told));
        if let Some(answering) = answering {
            waiting.insert(id, answering);
        }
    }
}
