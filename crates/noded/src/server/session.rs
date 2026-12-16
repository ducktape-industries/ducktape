//! A reader's session on one websocket: each ask names a route of this node and carries that
//! route's body, the route itself answers it under the ask's id, and a head an ask pins stays
//! pinned until the session lets it go or its socket ends.
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::pin::Pin;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::http::{HeaderValue, Method, StatusCode, Uri};
use axum::routing::{MethodRouter, get};
use futures::stream::SelectAll;
use futures::{Sink, SinkExt as _, Stream, StreamExt as _};
use http_body_util::BodyExt as _;
use tokio::sync::mpsc;
use tower::ServiceExt as _;

use crate::wire::{
    OUTCOMES_HEADER, READ_HEADER, SessionAsk, SessionAsked, SessionRoute, SessionTold, Told, route,
};

pub(crate) fn sessioned(routes: Router) -> Router {
    let session = session(routes.clone());
    routes.route(route::SESSION, session)
}

fn session(asked: Router) -> MethodRouter {
    let session = move |upgrade: WebSocketUpgrade| {
        let asked = asked.clone();
        async move {
            upgrade.on_upgrade(move |socket| async move {
                let (client, asks) = socket.split();
                served(client, asks, asked).await
            })
        }
    };
    get(session)
}

enum Said {
    Told(SessionTold),
    Held(u64, Body),
}

enum Step {
    Ask(Box<Request>),
    Read { body: Body, holds: bool },
    Hold(Body),
    End,
    Done,
}

type Answering = Pin<Box<dyn Stream<Item = Said> + Send>>;

async fn served<C, F, Failed>(client: C, asks: F, routes: Router)
where
    C: Sink<Message> + Unpin,
    F: Stream<Item = Result<Message, Failed>> + Unpin,
{
    let (telling, told) = mpsc::channel(1);
    tokio::select! {
        () = answered(asks, routes, telling) => {}
        () = sent(client, told) => {}
    }
}

async fn sent<C: Sink<Message> + Unpin>(mut client: C, mut telling: mpsc::Receiver<Message>) {
    while let Some(told) = telling.recv().await {
        if client.send(told).await.is_err() {
            return;
        }
    }
}

async fn answered<F, Failed>(mut asks: F, routes: Router, telling: mpsc::Sender<Message>)
where
    F: Stream<Item = Result<Message, Failed>> + Unpin,
{
    let mut flying = SelectAll::new();
    let mut held = BTreeMap::new();
    let mut next = None;
    loop {
        tokio::select! {
            ask = asks.next() => {
                let Some(Ok(message)) = ask else {
                    return;
                };
                let Message::Binary(bytes) = message else {
                    continue;
                };
                let Ok(SessionAsk { id, pass, asked }) = abi::decode(&bytes) else {
                    return;
                };
                match asked {
                    SessionAsked::Release(pinned) => {
                        held.remove(&pinned);
                    }
                    SessionAsked::Route { route, body } => {
                        let asked = request(route, pass, body);
                        flying.push(answering(routes.clone(), id, route.pins(), asked));
                    }
                }
            }
            Some(said) = flying.next(), if next.is_none() && !flying.is_empty() => match said {
                Said::Held(id, body) => {
                    held.insert(id, body);
                }
                Said::Told(told) => {
                    next = Some(Message::Binary(abi::encode(&told).into()));
                }
            },
            room = telling.reserve(), if next.is_some() => {
                let (Ok(room), Some(told)) = (room, next.take()) else {
                    return;
                };
                room.send(told);
            }
        }
    }
}

fn request(route: SessionRoute, pass: Option<String>, body: Vec<u8>) -> Request {
    let mut asked = Request::new(Body::from(body));
    *asked.method_mut() = match route {
        SessionRoute::Status => Method::GET,
        _ => Method::POST,
    };
    *asked.uri_mut() = Uri::from_static(route.path());
    let pass = pass.and_then(|pass| HeaderValue::from_str(&pass).ok());
    if let Some(pass) = pass {
        asked.headers_mut().insert(READ_HEADER, pass);
    }
    if route == SessionRoute::Blobs {
        let each = HeaderValue::from_static("1");
        asked.headers_mut().insert(OUTCOMES_HEADER, each);
    }
    asked
}

fn answering(routes: Router, id: u64, pins: bool, asked: Request) -> Answering {
    let next = move |step: Step| said(routes.clone(), id, pins, step);
    Box::pin(futures::stream::unfold(Step::Ask(Box::new(asked)), next))
}

async fn said(routes: Router, id: u64, pins: bool, step: Step) -> Option<(Said, Step)> {
    let told = |told: Told| Said::Told(SessionTold { id, told });
    match step {
        Step::Ask(asked) => {
            let Ok(response) = routes.oneshot(*asked).await;
            let status = response.status();
            let holds = pins && status == StatusCode::OK;
            let body = response.into_body();
            Some((
                told(Told::Status(status.as_u16())),
                Step::Read { body, holds },
            ))
        }
        Step::Read { mut body, holds } => match body.frame().await {
            None => Some((told(Told::Ended), Step::Done)),
            Some(Err(error)) => Some((told(Told::Cut(error.to_string())), Step::Done)),
            Some(Ok(frame)) => {
                let bytes = frame.into_data().map(|data| data.to_vec());
                let next = match holds {
                    true => Step::Hold(body),
                    false => Step::Read { body, holds },
                };
                Some((told(Told::Body(bytes.unwrap_or_default())), next))
            }
        },
        Step::Hold(body) => Some((Said::Held(id, body), Step::End)),
        Step::End => Some((told(Told::Ended), Step::Done)),
        Step::Done => None,
    }
}
