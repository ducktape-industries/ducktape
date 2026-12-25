//! A client's session with its node on one websocket, opened and driven in a task apart from every
//! asker: each ask is answered whole under its id, a pinned head is let go when its handle drops, and
//! a socket that ends or does not open fails every ask still waiting, so the next opens another.
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::{Sink, SinkExt as _, Stream, StreamExt as _};
use reqwest::StatusCode;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use super::{Client, PinnedHead, Socket, framed_pinned, read_as, unanswered};
use crate::wire::{SessionAsk, SessionAsked, SessionRoute, SessionTold, Told, route};
use crate::{Error, Result};

pub(super) struct Session {
    open: Mutex<Option<Open>>,
    asked: AtomicU64,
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
    Ask(Waiting, Vec<u8>),
    Release(u64),
}

type Asker = oneshot::Sender<Result<Heard>>;

#[derive(Debug, PartialEq, Eq)]
struct Heard {
    status: StatusCode,
    body: Vec<u8>,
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

/// A pinned head's hold on the session it was pinned on.
pub(super) struct Held {
    pin: Released,
    _session: Arc<Session>,
}

impl Held {
    pub(super) fn stands(&self) -> bool {
        !self.pin.asks.is_closed()
    }
}

impl Session {
    pub(super) fn new() -> Session {
        Session {
            open: Mutex::new(None),
            asked: AtomicU64::new(1),
        }
    }

    fn opened(&self, client: &Client) -> mpsc::UnboundedSender<Asking> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let held = open.as_ref().filter(|held| !held.asks.is_closed());
        if let Some(held) = held {
            return held.asks.clone();
        }
        let (asks, asking) = mpsc::unbounded_channel();
        let unsessioned = Client {
            session: None,
            ..client.clone()
        };
        let driving = tokio::spawn(connected(unsessioned, asking)).abort_handle();
        *open = Some(Open {
            asks: asks.clone(),
            driving,
        });
        asks
    }

    fn asking(
        &self,
        client: &Client,
        route: SessionRoute,
        pass: Option<String>,
        body: Vec<u8>,
    ) -> Result<(Released, oneshot::Receiver<Result<Heard>>)> {
        let id = self.asked.fetch_add(1, Ordering::Relaxed);
        let asked = SessionAsked::Route { route, body };
        let message = SessionAsk { id, pass, asked }.message();
        let message = message.map_err(Error::Refused)?;
        let asks = self.opened(client);
        let (asker, answer) = oneshot::channel();
        let sent = asks.send(Asking::Ask((id, asker), message));
        sent.map_err(|_| Error::Closed)?;
        let pinned_by = id;
        Ok((Released { asks, pinned_by }, answer))
    }

    pub(super) async fn asked<T: borsh::BorshDeserialize>(
        &self,
        client: &Client,
        route: SessionRoute,
        pass: Option<String>,
        body: Vec<u8>,
    ) -> Result<T> {
        let (_, answer) = self.asking(client, route, pass, body)?;
        let heard = answer.await.map_err(|_| Error::Closed)??;
        read_as(heard.status, &heard.body)
    }

    pub(super) async fn pinned(
        self: &Arc<Self>,
        client: &Client,
        route: SessionRoute,
        pass: Option<String>,
        body: Vec<u8>,
    ) -> Result<PinnedHead> {
        let (pin, answer) = self.asking(client, route, pass, body)?;
        let mut heard = answer.await.map_err(|_| Error::Closed)??;
        if heard.status != StatusCode::OK {
            return Err(unanswered(heard.status, &heard.body));
        }
        let Some(pinned) = framed_pinned(&mut heard.body) else {
            return Err(Error::Closed);
        };
        Ok(PinnedHead {
            pinned: pinned?,
            held: Held {
                pin,
                _session: self.clone(),
            },
        })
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

async fn connected(client: Client, asks: mpsc::UnboundedReceiver<Asking>) {
    match opening(client).await {
        Ok(socket) => driven(socket, asks).await,
        Err(why) => unopened(why, asks),
    }
}

async fn opening(client: Client) -> Result<Socket> {
    let base = client.base.replacen("http", "ws", 1);
    let unbounded = WebSocketConfig {
        max_message_size: None,
        max_frame_size: None,
        ..WebSocketConfig::default()
    };
    let url = format!("{base}{}", route::SESSION);
    Ok(client.websocket(url, None, Some(unbounded)).await?)
}

fn unopened(why: Error, mut asks: mpsc::UnboundedReceiver<Asking>) {
    asks.close();
    let mut why = Some(why);
    while let Ok(asking) = asks.try_recv() {
        let Asking::Ask((_, asker), _) = asking else {
            continue;
        };
        let _ = asker.send(Err(why.take().unwrap_or(Error::Closed)));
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
        let message = match asking {
            Asking::Ask(asked, message) => {
                if waiting.send(asked).is_err() {
                    return;
                }
                message
            }
            Asking::Release(pinned_by) => abi::encode(&SessionAsk {
                id: 0,
                pass: None,
                asked: SessionAsked::Release(pinned_by),
            }),
        };
        if node.send(Message::Binary(message)).await.is_err() {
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
