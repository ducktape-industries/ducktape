//! halo's relay over the web: `/v1/halo` takes a WebSocket and carries halo's QUIC in it, for keys
//! that reach a member over HTTPS alone.

use std::io;
use std::net::IpAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::extract::ws::Message;
use axum::middleware::from_fn;
use axum::response::Response;
use axum::routing::get;
use bytes::Bytes;
use connections::http::{Caller, Listening, Port, Socket, Upgrade, carried};
use futures::{SinkExt as _, StreamExt as _};

use crate::Halo;
use crate::links::Links;
use crate::reach::RELAY_ROUTE;
use crate::relay::{Ended, Pipe};

#[derive(Clone)]
pub struct Relaying {
    links: Arc<Links>,
}

impl Halo {
    pub fn relaying(&self) -> Relaying {
        Relaying {
            links: (*self.links).clone(),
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
        let port = Port {
            listener,
            connections: self.links.connections().clone(),
        };
        let app = self.routes::<()>().layer(from_fn(carried));
        let app = app.into_make_service_with_connect_info::<Caller>();
        axum::serve(Listening(port), app).await
    }

    pub fn upgraded(self, upgrade: Upgrade) -> Response {
        let peer = upgrade.caller().peer();
        let from = peer.map(|peer| peer.ip().to_canonical());
        upgrade.on_upgrade(move |socket| self.relayed(socket, from))
    }

    async fn relayed(self, socket: Socket, from: Option<IpAddr>) {
        let held = socket.caller().held().clone();
        if let Err(error) = self.links.relayed(piped(socket), held, from).await {
            tracing::debug!(
                target: "ducktape::halo",
                %error,
                reason = "unrelayed",
                "a halo link carried over http did not come up"
            );
        }
    }
}

async fn upgraded(State(relaying): State<Relaying>, upgrade: Upgrade) -> Response {
    relaying.upgraded(upgrade)
}

fn piped(socket: Socket) -> Pipe {
    let (sink, stream) = socket.split();
    let send = sink.sink_map_err(io::Error::other).with(|packet: Bytes| {
        futures::future::ready(Ok::<Message, io::Error>(Message::Binary(packet)))
    });
    let recv = stream.filter_map(|message| futures::future::ready(arrived(message)));
    Pipe {
        send: Box::pin(send),
        recv: Box::pin(recv),
    }
}

fn arrived(message: Result<Message, axum::Error>) -> Option<Result<Bytes, Ended>> {
    match message {
        Ok(Message::Binary(packet)) => Some(Ok(packet)),
        Ok(Message::Close(Some(frame))) => Some(Err(Ended::Closed {
            code: Some(frame.code),
            reason: frame.reason.as_str().to_owned(),
        })),
        Ok(Message::Close(None)) => Some(Err(Ended::Closed {
            code: None,
            reason: String::new(),
        })),
        Ok(Message::Text(_)) => Some(Err(Ended::Text)),
        Ok(Message::Ping(_) | Message::Pong(_)) => None,
        Err(error) => Some(Err(Ended::Unreceived(error.to_string()))),
    }
}

#[cfg(test)]
mod tests {
    use axum::extract::ws::CloseFrame;

    use super::*;

    #[test]
    fn a_close_from_the_far_end_keeps_its_code_and_reason() {
        let frame = CloseFrame {
            code: 1001,
            reason: "going away".into(),
        };
        let closed = Ended::Closed {
            code: Some(1001),
            reason: "going away".into(),
        };
        assert_eq!(arrived(Ok(Message::Close(Some(frame)))), Some(Err(closed)));
        let bare = Ended::Closed {
            code: None,
            reason: String::new(),
        };
        assert_eq!(arrived(Ok(Message::Close(None))), Some(Err(bare)));
        assert_eq!(
            arrived(Ok(Message::Text("x".into()))),
            Some(Err(Ended::Text))
        );
        assert_eq!(arrived(Ok(Message::Ping(Bytes::new()))), None);
    }
}
