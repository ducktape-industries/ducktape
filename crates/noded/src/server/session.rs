//! A reader's session on one websocket: a route answers its ask under the ask's id, a pinned head, a
//! follow and a lane's stream stay until the session lets them go, and the newest heads go on as long as it
//! does. It has as much open as one HTTP/2 connection may: past that the next ask waits, and what would
//! stay is refused.
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::pin::Pin;
use std::sync::Arc;

use abi::{Refusal, reason};
use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::extract::ws::Message;
use axum::http::{HeaderValue, Method, StatusCode, Uri};
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse as _, Response};
use axum::routing::{MethodRouter, get};
use connections::http::{Caller, Upgrade};
use connections::{Held, Kept};
use futures::channel::{mpsc as queue, oneshot};
use futures::stream::{AbortHandle, BoxStream, SelectAll};
use futures::{FutureExt as _, Sink, SinkExt as _, Stream, StreamExt as _, pin_mut};
use http_body_util::BodyExt as _;
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::sync::{mpsc, watch};
use tower::ServiceExt as _;

use super::{Reply, closing};
use crate::changes::{Newest, Writing};
use crate::spending::Spending;
use crate::standing::{Over, Shared};
use crate::wire::{
    Follow, Head, LaneCall, OUTCOMES_HEADER, READ_HEADER, SESSION_MESSAGE_BYTES, SessionAsk,
    SessionAsked, SessionRoute, SessionTold, Told, Watch, route,
};

/// What a session's follows and lanes are answered by.
pub(crate) trait Followed: Clone + Send + Sync + 'static {
    fn heads(&self, writing: Arc<Writing>) -> Newest;
    fn follow(&self, writing: Arc<Writing>, asked: Asked) -> Telling;
    fn lane(&self, writing: Arc<Writing>, asked: Listened) -> Telling;
}

pub(crate) struct Asked {
    pub(crate) caller: Caller,
    pub(crate) pass: Option<String>,
    pub(crate) follow: Follow,
    /// What the ask holds, until the follow that comes of it counts its own.
    pub(crate) kept: Kept,
    pub(crate) asks: BoxStream<'static, Watch>,
}

pub(crate) struct Listened {
    pub(crate) caller: Caller,
    pub(crate) pass: Option<String>,
    pub(crate) call: LaneCall,
    /// What the ask holds, until the lane's stream took it.
    pub(crate) kept: Kept,
}

pub(crate) type Telling = BoxStream<'static, Told>;

/// What `opening` tells once it stands, or the refusal it met.
pub(crate) fn telling(
    opening: impl Future<Output = Result<Telling, Response>> + Send + 'static,
) -> Telling {
    let telling = async move {
        match opening.await {
            Ok(telling) => telling,
            Err(refusal) => refused(refusal).await,
        }
    };
    futures::stream::once(telling).flatten().boxed()
}

async fn refused(response: Response) -> Telling {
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

pub(crate) fn followed<Served>(held: &Held, serve: impl FnOnce(Shared) -> Served) -> Telling
where
    Served: Future<Output = Over> + Send + 'static,
{
    let (line, pushed) = queue::channel(0);
    let held = held.clone();
    let over = serve(Shared { line, held }).map(|over| Told::Cut(why(over)));
    let opened = futures::stream::iter([Told::Status(StatusCode::OK.as_u16())]);
    let told = futures::stream::select(pushed.map(Told::Body), over.into_stream());
    opened.chain(told).boxed()
}

/// What a lane's far end writes, read only as its session takes it. At each head, `reads` judges the
/// reader anew before any more is told, so a lane that says nothing ends with the right to hear it too.
pub(crate) fn listened<Judging>(
    stream: impl AsyncRead + Send + Unpin + 'static,
    newest: Newest,
    reads: impl FnMut() -> Judging + Send + 'static,
) -> Telling
where
    Judging: Future<Output = Result<(), Over>> + Send + 'static,
{
    let opened = futures::stream::iter([Told::Status(StatusCode::OK.as_u16())]);
    let hearing = Some((stream, newest, reads));
    let told = futures::stream::unfold(hearing, |hearing| async move {
        let (mut stream, mut newest, mut reads) = hearing?;
        let mut piece = Vec::with_capacity(LANE_PIECE);
        let read = loop {
            let moved = tokio::select! {
                biased;
                moved = newest.head.changed() => moved,
                read = stream.read_buf(&mut piece) => break read,
            };
            let judged = match moved {
                Ok(()) => reads().await,
                Err(_) => Err(Over::Stopped),
            };
            if let Err(over) = judged {
                return Some((Told::Cut(why(over)), None));
            }
        };
        Some(match read {
            Ok(0) => (Told::Ended, None),
            Ok(_) => (Told::Body(piece), Some((stream, newest, reads))),
            Err(error) => (Told::Cut(error.to_string()), None),
        })
    });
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

const AT_ONCE: usize = 200;
const LANE_PIECE: usize = 16 << 10;

pub(crate) fn sessioned(
    routes: Router,
    following: impl Followed,
    spending: Arc<Spending>,
) -> Router {
    let counted = from_fn_with_state(spending, crate::spending::counted);
    let session = session(routes.clone(), following).layer(counted);
    routes.route(route::SESSION, session)
}

fn session(asked: Router, following: impl Followed) -> MethodRouter {
    let session = move |upgrade: Upgrade| {
        let asked = asked.clone();
        let following = following.clone();
        let upgrade = upgrade.most(SESSION_MESSAGE_BYTES);
        async move {
            upgrade.on_upgrade(move |socket| async move {
                let caller = socket.caller().clone();
                let (client, asks) = socket.split();
                served(caller, client, asks, asked, following).await
            })
        }
    };
    get(session)
}

enum Said {
    Told(SessionTold),
    Held(u64, Body),
    Answered(u64),
    Unfollowed(u64, AbortHandle),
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

struct Waiting {
    watch: Watch,
    _kept: Kept,
    _taken: oneshot::Sender<()>,
}

struct Standing {
    asks: queue::UnboundedSender<Waiting>,
    letting_go: AbortHandle,
}

impl Drop for Standing {
    fn drop(&mut self) {
        self.letting_go.abort();
    }
}

struct Session<F> {
    caller: Caller,
    routes: Router,
    following: F,
    writing: Arc<Writing>,
    flying: SelectAll<Answering>,
    unanswered: usize,
    pinning: BTreeSet<u64>,
    held: BTreeMap<u64, Body>,
    follows: BTreeMap<u64, Standing>,
    heads: Option<oneshot::Receiver<()>>,
}

async fn served<C, F, Failed>(
    caller: Caller,
    client: C,
    asks: F,
    routes: Router,
    following: impl Followed,
) where
    C: Sink<Message> + Unpin,
    F: Stream<Item = Result<Message, Failed>> + Unpin,
{
    let writing = Arc::new(Writing::default());
    let (asking, rooms) = mpsc::channel(1);
    let session = Session {
        caller,
        routes,
        following,
        writing: writing.clone(),
        flying: SelectAll::new(),
        unanswered: 0,
        pinning: BTreeSet::new(),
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
                ask = asks.next(), if self.unanswered < AT_ONCE => {
                    let Some(Ok(message)) = ask else {
                        return Left::Ended;
                    };
                    let Message::Binary(bytes) = message else {
                        continue;
                    };
                    let Ok(ask) = abi::decode(&bytes) else {
                        return Left::Ended;
                    };
                    self.asked(ask, bytes.len() as u64);
                }
                asked = rooms.recv(), if room.is_none() => {
                    let Some(asked) = asked else {
                        return Left::Ended;
                    };
                    room = Some(asked);
                }
                Some(said) = self.flying.next(), if room.is_some() && !self.flying.is_empty() => {
                    match said {
                        Said::Held(id, body) => self.hold(id, body),
                        Said::Answered(id) => {
                            self.unanswered -= 1;
                            self.pinning.remove(&id);
                        }
                        Said::Unfollowed(id, letting_go) => self.unfollowed(id, &letting_go),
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

    fn asked(&mut self, ask: SessionAsk, bytes: u64) {
        let SessionAsk { id, pass, asked } = ask;
        match asked {
            SessionAsked::Release(asked) => {
                self.pinning.remove(&asked);
                self.held.remove(&asked);
                self.unfollow(asked);
            }
            SessionAsked::Route { route, body } => self.route(id, pass, route, body),
            SessionAsked::Heads => self.heads(id),
            SessionAsked::Follow(follow) => {
                let kept = self.caller.held().keeps(bytes);
                self.follow(id, pass, follow, kept);
            }
            SessionAsked::Watch { follow, watch } => {
                let kept = self.caller.held().keeps(bytes);
                self.watch(id, follow, watch, kept);
            }
            SessionAsked::Lane(call) => {
                let kept = self.caller.held().keeps(bytes);
                self.lane(id, pass, call, kept);
            }
        }
    }

    fn full(&self) -> bool {
        self.pinning.len() + self.held.len() + self.follows.len() >= AT_ONCE
    }

    fn route(&mut self, id: u64, pass: Option<String>, route: SessionRoute, body: Vec<u8>) {
        let pins = route.pins();
        let too_many = pins && self.full();
        if too_many {
            return self.refuse(id, reason::CAPACITY, FULL);
        }
        if pins {
            self.pinning.insert(id);
        }
        let asked = request(&self.caller, route, pass, body);
        self.answer(id, answering(self.routes.clone(), id, pins, asked));
    }

    fn hold(&mut self, id: u64, body: Body) {
        let wanted = self.pinning.remove(&id);
        if wanted {
            self.held.insert(id, body);
        }
    }

    fn heads(&mut self, id: u64) {
        let hears_them = self.heads.is_some();
        if hears_them {
            return self.refuse(id, reason::WRONG_STATE, HEARD);
        }
        let Newest { head, cut } = self.following.heads(self.writing.clone());
        self.heads = Some(cut);
        self.flying.push(Box::pin(saying(id, newest(head))));
    }

    fn follow(&mut self, id: u64, pass: Option<String>, follow: Follow, kept: Kept) {
        let (asks, waiting) = queue::unbounded::<Waiting>();
        let asked = Asked {
            caller: self.caller.clone(),
            pass,
            follow,
            kept,
            asks: waiting.map(|waiting| waiting.watch).boxed(),
        };
        let writing = self.writing.clone();
        self.stand(id, asks, |following| following.follow(writing, asked));
    }

    fn lane(&mut self, id: u64, pass: Option<String>, call: LaneCall, kept: Kept) {
        let (asks, _) = queue::unbounded::<Waiting>();
        let asked = Listened {
            caller: self.caller.clone(),
            pass,
            call,
            kept,
        };
        let writing = self.writing.clone();
        self.stand(id, asks, |following| following.lane(writing, asked));
    }

    fn stand(
        &mut self,
        id: u64,
        asks: queue::UnboundedSender<Waiting>,
        telling: impl FnOnce(&F) -> Telling,
    ) {
        let unheard = self.heads.is_none();
        if unheard {
            return self.refuse(id, reason::WRONG_STATE, UNHEARD);
        }
        self.unfollow(id);
        if self.full() {
            return self.refuse(id, reason::CAPACITY, FULL);
        }
        let (telling, letting_go) = futures::stream::abortable(telling(&self.following));
        let unfollowed = futures::stream::iter([Said::Unfollowed(id, letting_go.clone())]);
        let telling = saying(id, telling).chain(unfollowed);
        self.flying.push(Box::pin(telling));
        self.follows.insert(id, Standing { asks, letting_go });
    }

    fn unfollow(&mut self, id: u64) {
        let stood = self.follows.remove(&id).is_some();
        if stood {
            self.unanswered += 1;
        }
    }

    fn unfollowed(&mut self, id: u64, letting_go: &AbortHandle) {
        if letting_go.is_aborted() {
            self.unanswered -= 1;
        } else {
            self.follows.remove(&id);
        }
    }

    fn watch(&mut self, id: u64, follow: u64, watch: Watch, kept: Kept) {
        let Some(follow) = self.follows.get(&follow) else {
            return;
        };
        let (taking, taken) = oneshot::channel();
        let _ = follow.asks.unbounded_send(Waiting {
            watch,
            _kept: kept,
            _taken: taking,
        });
        let taken = taken.map(move |_| Said::Answered(id));
        self.unanswered += 1;
        self.flying.push(Box::pin(taken.into_stream()));
    }

    fn refuse(&mut self, id: u64, reason: &str, why: &str) {
        let response = Reply::<()>::Refused(Refusal::new(reason, why)).into_response();
        let telling = futures::stream::once(refused(response)).flatten();
        self.answer(id, saying(id, telling));
    }

    fn answer(&mut self, id: u64, answer: impl Stream<Item = Said> + Send + 'static) {
        let answered = futures::stream::iter([Said::Answered(id)]);
        self.unanswered += 1;
        self.flying.push(Box::pin(answer.chain(answered)));
    }
}

fn saying(
    id: u64,
    telling: impl Stream<Item = Told> + Send + 'static,
) -> impl Stream<Item = Said> + Send + 'static {
    telling.map(move |told| Said::Told(SessionTold { id, told }))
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
    "a quiet follow or lane says nothing, so a session asks for the heads before either";
const FULL: &str = "this session keeps as much open as one may: let one go first";

fn request(caller: &Caller, route: SessionRoute, pass: Option<String>, body: Vec<u8>) -> Request {
    let mut asked = Request::new(caller.waiting(body.into()));
    caller.asks(asked.extensions_mut());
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

fn answering(
    routes: Router,
    id: u64,
    pins: bool,
    asked: Request,
) -> impl Stream<Item = Said> + Send + 'static {
    let next = move |step: Step| said(routes.clone(), id, pins, step);
    futures::stream::unfold(Step::Ask(Box::new(asked)), next)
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
