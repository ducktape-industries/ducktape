//! A client's session with its node on one websocket: each ask is answered under its id, a head
//! it pinned keeps the session and is let go when its handle drops, and the socket ending fails
//! every ask still waiting, so the next ask opens a new one.
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::{Sink, SinkExt as _, Stream, StreamExt as _};
use reqwest::StatusCode;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use super::{Chunks, Client, PinnedHead, Socket, framed_pinned, read_as, unanswered};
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
    Ask(SessionAsk, mpsc::UnboundedSender<Told>),
    Release(u64),
}

pub(super) struct Heard {
    pub(super) status: StatusCode,
    told: mpsc::UnboundedReceiver<Told>,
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

    async fn told(
        &self,
        client: &Client,
        route: SessionRoute,
        pass: Option<String>,
        body: Vec<u8>,
    ) -> Result<(mpsc::UnboundedSender<Asking>, u64, Heard)> {
        let asks = Box::pin(self.opened(client)).await?;
        let id = self.asked.fetch_add(1, Ordering::Relaxed);
        let (telling, mut told) = mpsc::unbounded_channel();
        let asked = SessionAsked::Route { route, body };
        let ask = SessionAsk { id, pass, asked };
        let sent = asks.send(Asking::Ask(ask, telling));
        sent.map_err(|_| Error::Closed)?;
        let Some(Told::Status(status)) = told.recv().await else {
            return Err(Error::Closed);
        };
        let status = StatusCode::from_u16(status).map_err(|_| Error::Closed)?;
        Ok((asks, id, Heard { status, told }))
    }

    pub(super) async fn asked(
        &self,
        client: &Client,
        route: SessionRoute,
        pass: Option<String>,
        body: Vec<u8>,
    ) -> Result<Heard> {
        let (_, _, heard) = self.told(client, route, pass, body).await?;
        Ok(heard)
    }

    pub(super) async fn pinned(
        self: &Arc<Self>,
        client: &Client,
        route: SessionRoute,
        pass: Option<String>,
    ) -> Result<PinnedHead> {
        let (asks, pinned_by, heard) = self.told(client, route, pass, Vec::new()).await?;
        let held = Released { asks, pinned_by };
        let status = heard.status;
        let mut read = heard.whole().await?;
        if status != StatusCode::OK {
            return Err(unanswered(status, &read));
        }
        let Some(pinned) = framed_pinned(&mut read) else {
            return Err(Error::Closed);
        };
        Ok(PinnedHead {
            pinned: pinned?,
            _held: Box::new((held, self.clone())),
        })
    }
}

impl Heard {
    pub(super) async fn answered<T: borsh::BorshDeserialize>(self) -> Result<T> {
        let status = self.status;
        let body = self.whole().await?;
        read_as(status, &body)
    }

    pub(super) async fn whole(mut self) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        loop {
            match self.told.recv().await {
                Some(Told::Body(bytes)) => body.extend_from_slice(&bytes),
                Some(Told::Ended) => return Ok(body),
                Some(Told::Cut(_)) => return Err(Error::Cut),
                Some(Told::Status(_)) | None => return Err(Error::Closed),
            }
        }
    }

    pub(super) fn chunks(self) -> Chunks {
        let next = |told: Option<mpsc::UnboundedReceiver<Told>>| async move {
            let mut told = told?;
            match told.recv().await {
                Some(Told::Body(bytes)) => Some((Ok(bytes::Bytes::from(bytes)), Some(told))),
                Some(Told::Ended) => None,
                Some(Told::Cut(_)) => Some((Err(Error::Cut), None)),
                Some(Told::Status(_)) | None => Some((Err(Error::Closed), None)),
            }
        };
        Box::pin(futures::stream::unfold(Some(self.told), next))
    }
}

type Waiting = (u64, mpsc::UnboundedSender<Told>);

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
            Asking::Ask(ask, telling) => {
                if waiting.send((ask.id, telling)).is_err() {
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
    let mut waiting = BTreeMap::new();
    while let Some(Ok(message)) = node.next().await {
        let Message::Binary(bytes) = message else {
            continue;
        };
        let Ok(SessionTold { id, told }) = abi::decode(&bytes) else {
            return;
        };
        while let Ok((asked, telling)) = waited.try_recv() {
            waiting.insert(asked, telling);
        }
        let last = matches!(told, Told::Ended | Told::Cut(_));
        if let Some(telling) = waiting.get(&id) {
            let _ = telling.send(told);
        }
        if last {
            waiting.remove(&id);
        }
    }
}
