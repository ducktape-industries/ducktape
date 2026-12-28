//! The one session a client keeps its follows and its heads on, open while anything reads them; a node
//! that serves no follows on a session leaves each a socket of its own.

use futures::{Sink, SinkExt as _, Stream, StreamExt as _};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use super::{Client, handshake_refused, unanswered};
use crate::wire::follows::{Ended, Following, Follows, Heads};
use crate::wire::{Head, Pushed, capabilities, route};
use crate::{Error, Result};

#[derive(Default)]
pub(super) struct Shared {
    open: tokio::sync::Mutex<Option<Follows>>,
}

impl Shared {
    /// What `ask` holds on the session, opened when none stands; `None` where the node serves no
    /// follows on one.
    pub(super) async fn on<Held>(
        &self,
        client: &Client,
        ask: impl Fn(&Follows) -> Option<Held>,
    ) -> Result<Option<Held>> {
        let mut open = self.open.lock().await;
        if let Some(held) = open.as_ref().and_then(&ask) {
            return Ok(Some(held));
        }
        *open = None;
        if !served(client).await? {
            return Ok(None);
        }
        let base = client.base.replacen("http", "ws", 1);
        let unbounded = WebSocketConfig {
            max_message_size: None,
            max_frame_size: None,
            ..WebSocketConfig::default()
        };
        let url = format!("{base}{}", route::SESSION);
        let socket = client
            .websocket(url, None, Some(unbounded))
            .await
            .map_err(handshake_refused)?;
        let follows = Follows::default();
        let held = ask(&follows);
        let (asking, telling) = socket.split();
        tokio::spawn(driven(asking, telling, follows.clone()));
        *open = Some(follows);
        Ok(held)
    }
}

async fn served(client: &Client) -> Result<bool> {
    let named = match client.capabilities().await {
        Ok(named) => named,
        Err(Error::Failed { status: 404, .. }) => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(named
        .iter()
        .any(|name| name == capabilities::SESSION_FOLLOWS))
}

async fn driven<N, T, Failed>(mut node: N, mut told: T, follows: Follows)
where
    N: Sink<Message> + Unpin,
    N::Error: std::fmt::Display,
    T: Stream<Item = std::result::Result<Message, Failed>> + Unpin,
    Failed: std::fmt::Display,
{
    let asking = async {
        while let Some(ask) = std::future::poll_fn(|cx| follows.poll_ask(cx)).await {
            if let Err(error) = node.send(Message::Binary(ask)).await {
                return follows.lost(&error.to_string());
            }
        }
    };
    let hearing = async {
        loop {
            match told.next().await {
                Some(Ok(Message::Binary(told))) => follows.heard(&told),
                Some(Ok(Message::Close(why))) => {
                    let why = why.map(|frame| frame.reason.into_owned());
                    return follows.lost(&why.unwrap_or_else(closed));
                }
                Some(Ok(_)) => {}
                Some(Err(error)) => return follows.lost(&error.to_string()),
                None => return follows.lost(&closed()),
            }
        }
    };
    tokio::select! {
        () = asking => {}
        () = hearing => {}
    }
}

fn closed() -> String {
    "the node closed the session".to_owned()
}

pub(super) fn ended(ended: Ended) -> Error {
    match ended {
        Ended::Refused { status, body } => {
            let status = reqwest::StatusCode::from_u16(status);
            unanswered(status.unwrap_or(reqwest::StatusCode::BAD_GATEWAY), &body)
        }
        Ended::Finished => Error::Unfollowed("the node ended the follow".to_owned()),
        Ended::Cut(why) | Ended::Lost(why) => Error::Unfollowed(why),
    }
}

pub(super) fn pushes(mut following: Following) -> impl Stream<Item = Result<Pushed>> + Unpin {
    futures::stream::poll_fn(move |cx| following.poll_next(cx)).map(|pushed| pushed.map_err(ended))
}

pub(super) fn heads(mut heads: Heads) -> impl Stream<Item = Result<Head>> + Unpin {
    futures::stream::poll_fn(move |cx| heads.poll_next(cx)).map(|head| head.map_err(ended))
}
