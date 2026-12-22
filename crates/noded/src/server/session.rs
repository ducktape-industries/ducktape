//! A reader's session on one websocket: a route's ask is answered by that route under the ask's id, and a
//! head it pins stays pinned until the session lets it go. The heads go on for as long as the session does,
//! the newest whenever its client takes one more message, and each follow until the session lets it go.
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;

use abi::{Refusal, reason};
use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::http::{HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{MethodRouter, get};
use futures::channel::{mpsc as queue, oneshot};
use futures::stream::{AbortHandle, BoxStream, SelectAll};
use futures::{FutureExt as _, Sink, SinkExt as _, Stream, StreamExt as _, pin_mut};
use http_body_util::BodyExt as _;
use tokio::sync::{mpsc, watch};
use tower::ServiceExt as _;

use super::{Reply, closing};
use crate::changes::{Newest, Writing};
use crate::standing::{Over, Shared};
use crate::wire::{
    Follow, Head, OUTCOMES_HEADER, READ_HEADER, SessionAsk, SessionAsked, SessionRoute,
    SessionTold, Told, Watch, route,
};

/// What a session's follows are answered by.
pub(crate) trait Followed: Clone + Send + Sync + 'static {
    fn heads(&self, writing: Arc<Writing>) -> Newest;
    fn follow(&self, writing: Arc<Writing>, asked: Asked) -> Telling;
}

pub(crate) struct Asked {
    pub(crate) pass: Option<String>,
    pub(crate) follow: Follow,
    pub(crate) asks: queue::UnboundedReceiver<Watch>,
}

pub(crate) type Telling = BoxStream<'static, Told>;

pub(crate) async fn refused(response: Response) -> Telling {
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
    let told = match body {
        Ok(body) => [Told::Status(status), Told::Body(body.to_vec()), Told::Ended],
        Err(error) => [
            Told::Status(status),
            Told::Body(Vec::new()),
            Told::Cut(error.to_string()),
        ],
    };
    futures::stream::iter(told).boxed()
}

pub(crate) fn followed<Served>(serve: impl FnOnce(Shared) -> Served) -> Telling
where
    Served: Future<Output = Over> + Send + 'static,
{
    let (line, pushed) = queue::channel(0);
    let over = serve(Shared(line)).map(|over| Told::Cut(why(over)));
    let opened = futures::stream::iter([Told::Status(StatusCode::OK.as_u16())]);
    let told = futures::stream::select(pushed.map(Told::Body), over.into_stream());
    opened.chain(told).boxed()
}

fn why(over: Over) -> String {
    match over {
        Over::Refused(refusal) => refusal.sentence,
        Over::Stopped => "the node stopped".to_owned(),
        Over::Ended => "the session ended".to_owned(),
        Over::Malformed => "a follow was sent what is not a Watch".to_owned(),
    }
}

pub(crate) fn sessioned(routes: Router, following: impl Followed) -> Router {
    let session = session(routes.clone(), following);
    routes.route(route::SESSION, session)
}

fn session(asked: Router, following: impl Followed) -> MethodRouter {
    let session = move |upgrade: WebSocketUpgrade| {
        let asked = asked.clone();
        let following = following.clone();
        async move {
            upgrade.on_upgrade(move |socket| async move {
                let (client, asks) = socket.split();
                served(client, asks, asked, following).await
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

/// Where the writer takes its next message, asked for once the last is written, so what the session says is
/// as new as the moment its client takes it.
type Room = oneshot::Sender<Message>;

enum Left {
    Ended,
    Closing,
}

struct Standing {
    asks: queue::UnboundedSender<Watch>,
    letting_go: AbortHandle,
}

impl Drop for Standing {
    fn drop(&mut self) {
        self.letting_go.abort();
    }
}

struct Session<F> {
    routes: Router,
    following: F,
    writing: Arc<Writing>,
    flying: SelectAll<Answering>,
    held: BTreeMap<u64, Body>,
    follows: BTreeMap<u64, Standing>,
    heads: Option<oneshot::Receiver<()>>,
}

async fn served<C, F, Failed>(client: C, asks: F, routes: Router, following: impl Followed)
where
    C: Sink<Message> + Unpin,
    F: Stream<Item = Result<Message, Failed>> + Unpin,
{
    let writing = Arc::new(Writing::default());
    let (asking, rooms) = mpsc::channel(1);
    let session = Session {
        routes,
        following,
        writing: writing.clone(),
        flying: SelectAll::new(),
        held: BTreeMap::new(),
        follows: BTreeMap::new(),
        heads: None,
    };
    let sending = sent(client, asking, writing);
    pin_mut!(sending);
    let left = tokio::select! {
        left = session.answered(asks, rooms) => left,
        () = &mut sending => return,
    };
    match left {
        Left::Ended => {}
        Left::Closing => sending.await,
    }
}

async fn sent<C: Sink<Message> + Unpin>(
    mut client: C,
    asking: mpsc::Sender<Room>,
    writing: Arc<Writing>,
) {
    loop {
        let (room, told) = oneshot::channel();
        if asking.send(room).await.is_err() {
            return;
        }
        let Ok(told) = told.await else {
            return;
        };
        writing.begin();
        if client.send(told).await.is_err() {
            return;
        }
        writing.end();
    }
}

impl<F: Followed> Session<F> {
    async fn answered<A, Failed>(mut self, mut asks: A, mut rooms: mpsc::Receiver<Room>) -> Left
    where
        A: Stream<Item = Result<Message, Failed>> + Unpin,
    {
        let mut room: Option<Room> = None;
        loop {
            tokio::select! {
                dropped = cut(&mut self.heads) => {
                    let Ok(()) = dropped else {
                        return Left::Ended;
                    };
                    let last = match room {
                        Some(room) => Some(room),
                        None => rooms.recv().await,
                    };
                    let said = last.is_some_and(|room| room.send(closing()).is_ok());
                    return if said { Left::Closing } else { Left::Ended };
                }
                ask = asks.next() => {
                    let Some(Ok(message)) = ask else {
                        return Left::Ended;
                    };
                    let Message::Binary(bytes) = message else {
                        continue;
                    };
                    let Ok(ask) = abi::decode(&bytes) else {
                        return Left::Ended;
                    };
                    self.asked(ask);
                }
                asked = rooms.recv(), if room.is_none() => {
                    let Some(asked) = asked else {
                        return Left::Ended;
                    };
                    room = Some(asked);
                }
                Some(said) = self.flying.next(), if room.is_some() && !self.flying.is_empty() => {
                    match said {
                        Said::Held(id, body) => {
                            self.held.insert(id, body);
                        }
                        Said::Told(told) => {
                            let message = Message::Binary(abi::encode(&told).into());
                            let given = room.take().is_some_and(|room| room.send(message).is_ok());
                            if !given {
                                return Left::Ended;
                            }
                        }
                    }
                }
            }
        }
    }

    fn asked(&mut self, ask: SessionAsk) {
        let SessionAsk { id, pass, asked } = ask;
        match asked {
            SessionAsked::Release(asked) => {
                self.held.remove(&asked);
                self.follows.remove(&asked);
            }
            SessionAsked::Route { route, body } => {
                let asked = request(route, pass, body);
                let answering = answering(self.routes.clone(), id, route.pins(), asked);
                self.flying.push(answering);
            }
            SessionAsked::Heads => self.heads(id),
            SessionAsked::Follow(follow) => self.follow(id, pass, follow),
            SessionAsked::Watch { follow, watch } => {
                if let Some(standing) = self.follows.get(&follow) {
                    let _ = standing.asks.unbounded_send(watch);
                }
            }
        }
    }

    fn heads(&mut self, id: u64) {
        let hears_them = self.heads.is_some();
        let telling = match hears_them {
            true => refusing(HEARD),
            false => {
                let Newest { head, cut } = self.following.heads(self.writing.clone());
                self.heads = Some(cut);
                newest(head)
            }
        };
        self.tell(id, telling);
    }

    fn follow(&mut self, id: u64, pass: Option<String>, follow: Follow) {
        let (asks, asked) = queue::unbounded();
        let hears_heads = self.heads.is_some();
        let telling = match hears_heads {
            true => {
                let asks = asked;
                let asked = Asked { pass, follow, asks };
                self.following.follow(self.writing.clone(), asked)
            }
            false => refusing(UNHEARD),
        };
        let (telling, letting_go) = futures::stream::abortable(telling);
        self.tell(id, telling);
        self.follows.insert(id, Standing { asks, letting_go });
    }

    fn tell(&mut self, id: u64, telling: impl Stream<Item = Told> + Send + 'static) {
        let told = telling.map(move |told| Said::Told(SessionTold { id, told }));
        self.flying.push(Box::pin(told));
    }
}

fn newest(head: watch::Receiver<Option<Head>>) -> Telling {
    let opened = futures::stream::iter([Told::Status(StatusCode::OK.as_u16())]);
    let heads = futures::stream::unfold(head, |mut head| async move {
        head.changed().await.ok()?;
        let newest = (*head.borrow_and_update())?;
        Some((Told::Body(abi::encode(&newest)), head))
    });
    opened.chain(heads).boxed()
}

async fn cut(heads: &mut Option<oneshot::Receiver<()>>) -> Result<(), oneshot::Canceled> {
    match heads {
        Some(cut) => cut.await,
        None => std::future::pending().await,
    }
}

const HEARD: &str = "a session is told the heads already, for as long as it lasts";
const UNHEARD: &str =
    "a quiet follow says nothing, so a session asks for the heads before it follows";

fn refusing(why: &'static str) -> Telling {
    let refusal = Refusal::new(reason::WRONG_STATE, why);
    let response = Reply::<()>::Refused(refusal).into_response();
    futures::stream::once(refused(response)).flatten().boxed()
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
