//! halo's relay over the web: `/v1/halo` takes a WebSocket and carries halo's QUIC in it, for keys
//! that reach a member over HTTPS alone.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use axum::routing::get;
use bytes::Bytes;
use futures::{SinkExt as _, StreamExt as _};

use crate::Halo;
use crate::links::Links;
use crate::reach::RELAY_ROUTE;
use crate::relay::Pipe;

#[derive(Clone)]
pub struct Relaying {
    links: Arc<Links>,
}

impl Halo {
    pub fn relaying(&self) -> Relaying {
        Relaying {
            links: self.links.clone(),
        }
    }
}

impl Relaying {
    pub fn routes<S: Clone + Send + Sync + 'static>(self) -> Router<S> {
        Router::new()
            .route(RELAY_ROUTE, get(upgraded))
            .with_state(self)
    }

    pub async fn serve(self, listener: tokio::net::TcpListener) -> io::Result<()> {
        let app = self
            .routes::<()>()
            .into_make_service_with_connect_info::<SocketAddr>();
        axum::serve(listener, app).await
    }

    pub fn upgraded(self, upgrade: WebSocketUpgrade) -> Response {
        upgrade.on_upgrade(move |socket| self.relayed(socket))
    }

    async fn relayed(self, socket: WebSocket) {
        if let Err(error) = self.links.relayed(piped(socket)).await {
            tracing::debug!(
                target: "ducktape::halo",
                %error,
                reason = "unrelayed",
                "a halo link carried over http did not come up"
            );
        }
    }
}

async fn upgraded(State(relaying): State<Relaying>, upgrade: WebSocketUpgrade) -> Response {
    relaying.upgraded(upgrade)
}

fn piped(socket: WebSocket) -> Pipe {
    let (sink, stream) = socket.split();
    let send = sink.sink_map_err(io::Error::other).with(|packet: Bytes| {
        futures::future::ready(Ok::<Message, io::Error>(Message::Binary(packet)))
    });
    let recv = stream.filter_map(|message| {
        futures::future::ready(match message {
            Ok(Message::Binary(packet)) => Some(Ok(packet)),
            Ok(Message::Ping(_) | Message::Pong(_)) => None,
            Ok(Message::Text(_) | Message::Close(_)) => {
                Some(Err(io::ErrorKind::ConnectionAborted.into()))
            }
            Err(error) => Some(Err(io::Error::other(error))),
        })
    });
    Pipe {
        send: Box::pin(send),
        recv: Box::pin(recv),
    }
}
