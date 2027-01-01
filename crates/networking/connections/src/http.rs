//! The HTTP connections to this computer and their websockets. What one sent that nobody took yet, and
//! what it was answered and did not take, is counted as its own, and one let go ends here: its requests
//! are dropped where they are, and its next read or write fails.

#[cfg(test)]
mod tests;

use std::convert::Infallible;
use std::future::poll_fn;
use std::io;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};

use axum::body::Body;
use axum::extract::connect_info::Connected;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, Request};
use axum::http::header::CONNECTION;
use axum::http::request::Parts;
use axum::http::{Extensions, HeaderValue, StatusCode, Version};
use axum::middleware::Next;
use axum::response::{IntoResponse as _, Response};
use axum::serve::{IncomingStream, Listener};
use bytes::Bytes;
use futures::{FutureExt as _, Sink, Stream};
use http_body::{Body as _, Frame, SizeHint};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

use crate::{Connections, Held, Kept, Moving};

/// What an HTTP/2 client may have sent on one connection that nobody took yet: hyper's own window.
const HTTP2_WINDOW: u64 = 1 << 20;
/// What a websocket reads into, taken whole as it opens.
const SOCKET_BUFFER: u64 = 128 << 10;

/// The connection a request came over.
#[derive(Clone)]
pub struct Caller {
    held: Held,
    peer: Option<SocketAddr>,
    arriving: Arc<Mutex<Arriving>>,
}

/// What a connection sent that is still in the buffers under its handlers.
struct Arriving {
    idle: u64,
    unread: u64,
    last: u64,
    requests: u64,
    kept: Kept,
}

impl Caller {
    pub fn of(held: Held, peer: Option<SocketAddr>) -> Caller {
        let arriving = Arriving {
            idle: held.idle(),
            unread: 0,
            last: 0,
            requests: 0,
            kept: held.keeps(0),
        };
        Caller {
            held,
            peer,
            arriving: Arc::new(Mutex::new(arriving)),
        }
    }

    pub fn held(&self) -> &Held {
        &self.held
    }

    /// Where it connected from; nothing for one inside a link.
    pub fn peer(&self) -> Option<SocketAddr> {
        self.peer
    }

    /// Hands it to what a request is asked of without its connection, as a session asks its routes.
    pub fn asks(&self, extensions: &mut Extensions) {
        extensions.insert(ConnectInfo(self.clone()));
    }

    /// The body of an ask that is here whole and waits its turn.
    pub fn waiting(&self, asked: Bytes) -> Body {
        let kept = self.held.keeps(asked.len() as u64);
        Flow::of(Body::from(asked), Counting::Waiting(Some(kept)))
    }

    /// Whose request these came with; nothing for one asked from inside this process.
    pub fn found(extensions: &Extensions) -> Option<Caller> {
        let ConnectInfo(caller) = extensions.get::<ConnectInfo<Caller>>()?;
        Some(caller.clone())
    }

    fn read(&self, bytes: usize) {
        let bytes = bytes as u64;
        self.arrive(|arriving| {
            arriving.last = bytes;
            arriving.unread += bytes;
        });
    }

    /// All it sent before its last read was taken: a request's head, or a whole message.
    fn heard(&self) {
        self.arrive(|arriving| arriving.unread = arriving.unread.min(arriving.last));
    }

    fn begins(&self) -> Answering {
        self.arrive(|arriving| {
            let alone = arriving.requests == 0;
            if alone {
                arriving.unread = arriving.unread.min(arriving.last);
            }
            arriving.requests += 1;
        });
        Answering(self.clone())
    }

    fn took(&self, bytes: usize) {
        self.arrive(|arriving| {
            let unread = arriving.unread.saturating_sub(bytes as u64);
            arriving.unread = unread.min(HTTP2_WINDOW);
        });
    }

    fn arrive(&self, change: impl FnOnce(&mut Arriving)) {
        let mut arriving = self.arriving.lock().unwrap_or_else(PoisonError::into_inner);
        change(&mut arriving);
        let more = arriving.unread.saturating_sub(arriving.idle);
        arriving.kept.set(more);
    }
}

/// A request that is not answered to its end.
struct Answering(Caller);

impl Drop for Answering {
    fn drop(&mut self) {
        self.0.arrive(|arriving| arriving.requests -= 1);
    }
}

impl Default for Caller {
    /// Whoever asks this process from inside it, over no connection.
    fn default() -> Caller {
        Caller::of(Arc::new(Connections::default()).open(0), None)
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Caller, Infallible> {
        Ok(Caller::found(&parts.extensions).unwrap_or_default())
    }
}

/// Where connections come in, each with whose it is and what it is counted as.
pub trait Door: Send + 'static {
    type Io: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    fn accept(&mut self) -> impl Future<Output = (Self::Io, Caller)> + Send;
}

/// A socket of this computer's own: each connection to it is a stranger's until it proves more, and
/// sends what is written to it at once. An answer often goes out as its head and then its body; held
/// back until the asker says it has the head, the body would come 40 ms late.
pub struct Port<L> {
    pub listener: L,
    pub connections: Arc<Connections>,
}

impl<L: Listener<Io = TcpStream, Addr = SocketAddr>> Door for Port<L> {
    type Io = TcpStream;

    /// Lets those the one before made room for close first, so no burst opens files past the room.
    async fn accept(&mut self) -> (TcpStream, Caller) {
        tokio::task::yield_now().await;
        let (stream, peer) = self.listener.accept().await;
        if let Err(error) = stream.set_nodelay(true) {
            tracing::debug!(target: "ducktape::http", %error, "a connection keeps nagle");
        }
        (stream, Caller::of(self.connections.open(1), Some(peer)))
    }
}

/// A door as axum serves it.
pub struct Listening<D>(pub D);

impl<D: Door> Listener for Listening<D> {
    type Io = Io<D::Io>;
    type Addr = ();

    async fn accept(&mut self) -> (Io<D::Io>, ()) {
        let (stream, caller) = self.0.accept().await;
        let stream = Moving::new(stream, caller.held.clone());
        (Io { stream, caller }, ())
    }

    fn local_addr(&self) -> io::Result<()> {
        Ok(())
    }
}

impl<D: Door> Connected<IncomingStream<'_, Listening<D>>> for Caller {
    fn connect_info(stream: IncomingStream<'_, Listening<D>>) -> Caller {
        stream.io().caller.clone()
    }
}

/// The bytes under a connection, each read of them its caller's until something above takes it.
pub struct Io<S> {
    stream: Moving<S>,
    caller: Caller,
}

impl<S: AsyncRead + Unpin> AsyncRead for Io<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        ready!(Pin::new(&mut this.stream).poll_read(cx, buf))?;
        this.caller.read(buf.filled().len() - before);
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Io<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }
}

/// A body on its way, and what is counted for it.
struct Flow {
    body: Body,
    counting: Counting,
}

enum Counting {
    /// A request's, its connection's until it is taken. What its handler left of it is handed on.
    Arriving {
        caller: Caller,
        left: Option<oneshot::Sender<Body>>,
    },
    /// An ask's that is here whole, counted until it is taken.
    Waiting(Option<Kept>),
    /// An answer's that is here whole, counted as long as anybody holds its bytes.
    Whole(Option<Kept>),
    /// An answer's on its way out: one made as it is taken is counted piece by piece.
    Leaving { answering: Answering, pieces: bool },
}

impl Flow {
    fn of(body: Body, counting: Counting) -> Body {
        if body.is_end_stream() {
            return body;
        }
        Body::new(Flow { body, counting })
    }
}

impl Counting {
    fn counted(&mut self, data: Bytes) -> Bytes {
        match self {
            Counting::Arriving { caller, .. } => {
                caller.took(data.len());
                data
            }
            Counting::Waiting(kept) => {
                kept.take();
                data
            }
            Counting::Whole(kept) => match kept.take() {
                Some(kept) => kept.with(data),
                None => data,
            },
            Counting::Leaving { pieces: false, .. } => data,
            Counting::Leaving {
                answering: Answering(caller),
                pieces: true,
            } => caller.held.keeps(data.len() as u64).with(data),
        }
    }
}

impl Drop for Flow {
    fn drop(&mut self) {
        let Counting::Arriving { left, .. } = &mut self.counting else {
            return;
        };
        if let Some(left) = left.take() {
            let _ = left.send(std::mem::take(&mut self.body));
        }
    }
}

impl http_body::Body for Flow {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = self.get_mut();
        let frame = ready!(Pin::new(&mut this.body).poll_frame(cx));
        let counted = |frame: Frame<Bytes>| frame.map_data(|data| this.counting.counted(data));
        Poll::Ready(frame.map(|frame| frame.map(counted)))
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

/// Goes outermost: a request and its answer are its connection's until they are taken. One whose size is
/// known is here whole, and [`whole`] counts it. Over HTTP/1 an answer given before its request was read
/// to the end says that the connection ends with it.
pub async fn carried(request: Request, next: Next) -> Response {
    let Some(caller) = Caller::found(request.extensions()) else {
        return next.run(request).await;
    };
    let answering = caller.begins();
    let one_request_at_a_time = request.version() < Version::HTTP_2;
    let (left, unread) = oneshot::channel();
    let arriving = Counting::Arriving {
        caller: caller.clone(),
        left: one_request_at_a_time.then_some(left),
    };
    let request = request.map(|body| Flow::of(body, arriving));
    let mut answer = tokio::select! {
        biased;
        () = caller.held.over() => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        answer = next.run(request) => answer,
    };
    let mut reading_on = Box::pin(read_to_the_end(unread, caller));
    let ended = reading_on.as_mut().now_or_never();
    if ended != Some(true) {
        let close = HeaderValue::from_static("close");
        answer.headers_mut().insert(CONNECTION, close);
    }
    if ended.is_none() {
        tokio::spawn(reading_on);
    }
    answer.map(|body| {
        let pieces = body.size_hint().exact().is_none();
        Flow::of(body, Counting::Leaving { answering, pieces })
    })
}

async fn read_to_the_end(unread: oneshot::Receiver<Body>, caller: Caller) -> bool {
    let Ok(mut body) = unread.await else {
        return true;
    };
    let mut most = caller.held.largest();
    while let Some(frame) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        let Ok(frame) = frame else {
            return false;
        };
        let bytes = frame.data_ref().map_or(0, Bytes::len);
        caller.took(bytes);
        let Some(less) = most.checked_sub(bytes as u64) else {
            return false;
        };
        most = less;
    }
    true
}

/// Goes over what makes an answer whole, and under what codes it.
pub async fn whole(caller: Caller, request: Request, next: Next) -> Response {
    let answer = next.run(request).await;
    let Some(bytes) = answer.body().size_hint().exact() else {
        return answer;
    };
    let kept = caller.held.keeps(bytes);
    answer.map(|body| Flow::of(body, Counting::Whole(Some(kept))))
}

/// Whoever counts what a request takes. Its websocket goes on in a task of its own once the request is
/// answered, so that task is polled through here, and what it sends is told here.
pub trait Counts: Send + Sync {
    fn polls(
        self: Arc<Self>,
        serving: Pin<&mut (dyn Future<Output = ()> + Send)>,
        cx: &mut Context<'_>,
    ) -> Poll<()>;
    fn sends(&self, bytes: u64);
}

/// Left in a request's extensions by whoever counts it.
#[derive(Clone)]
pub struct CountedBy(pub Arc<dyn Counts>);

/// A websocket's request, over the connection it is asked on.
pub struct Upgrade {
    upgrade: WebSocketUpgrade,
    caller: Caller,
    counted_by: Option<CountedBy>,
}

impl<S: Send + Sync> FromRequestParts<S> for Upgrade {
    type Rejection = WebSocketUpgradeRejection;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let upgrade = WebSocketUpgrade::from_request_parts(parts, state).await?;
        let caller = Caller::found(&parts.extensions).unwrap_or_default();
        let counted_by = parts.extensions.get().cloned();
        Ok(Upgrade {
            upgrade,
            caller,
            counted_by,
        })
    }
}

impl Upgrade {
    pub fn caller(&self) -> &Caller {
        &self.caller
    }

    pub fn protocols(self, protocols: impl IntoIterator<Item = &'static str>) -> Upgrade {
        let upgrade = self.upgrade.protocols(protocols);
        Upgrade { upgrade, ..self }
    }

    /// The largest message it takes, whole or in one frame.
    pub fn most(self, bytes: usize) -> Upgrade {
        let upgrade = self.upgrade.max_message_size(bytes).max_frame_size(bytes);
        Upgrade { upgrade, ..self }
    }

    pub fn on_upgrade<Serving>(
        self,
        serve: impl FnOnce(Socket) -> Serving + Send + 'static,
    ) -> Response
    where
        Serving: Future<Output = ()> + Send + 'static,
    {
        let (caller, counted_by) = (self.caller, self.counted_by);
        self.upgrade.on_upgrade(move |socket| {
            let socket = Socket::of(socket, caller, counted_by.clone());
            counted(counted_by, serve(socket))
        })
    }
}

async fn counted(by: Option<CountedBy>, serving: impl Future<Output = ()> + Send) {
    let Some(CountedBy(counts)) = by else {
        return serving.await;
    };
    let mut serving = pin!(serving);
    poll_fn(|cx| counts.clone().polls(serving.as_mut(), cx)).await
}

/// A websocket, counted for the buffers it keeps: they grow to its largest message each way, and stay.
pub struct Socket {
    socket: WebSocket,
    caller: Caller,
    counted_by: Option<CountedBy>,
    largest_in: u64,
    largest_out: u64,
    buffers: Kept,
}

impl Socket {
    fn of(socket: WebSocket, caller: Caller, counted_by: Option<CountedBy>) -> Socket {
        let buffers = caller.held.keeps(SOCKET_BUFFER);
        Socket {
            socket,
            caller,
            counted_by,
            largest_in: 0,
            largest_out: 0,
            buffers,
        }
    }

    pub fn caller(&self) -> &Caller {
        &self.caller
    }

    fn count(&mut self) {
        let messages = self.largest_in + self.largest_out;
        self.buffers.set(SOCKET_BUFFER + messages);
    }
}

fn said(message: &Message) -> u64 {
    let bytes = match message {
        Message::Text(text) => text.len(),
        Message::Binary(bytes) | Message::Ping(bytes) | Message::Pong(bytes) => bytes.len(),
        Message::Close(_) => 0,
    };
    bytes as u64
}

impl Stream for Socket {
    type Item = Result<Message, axum::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let heard = ready!(Pin::new(&mut this.socket).poll_next(cx));
        if let Some(Ok(message)) = &heard {
            this.largest_in = this.largest_in.max(said(message));
            this.count();
            this.caller.heard();
        }
        Poll::Ready(heard)
    }
}

impl Sink<Message> for Socket {
    type Error = axum::Error;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), axum::Error>> {
        Pin::new(&mut self.get_mut().socket).poll_ready(cx)
    }

    fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), axum::Error> {
        let this = self.get_mut();
        let bytes = said(&message);
        this.largest_out = this.largest_out.max(bytes);
        this.count();
        if let Some(CountedBy(counts)) = &this.counted_by {
            counts.sends(bytes);
        }
        Pin::new(&mut this.socket).start_send(message)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), axum::Error>> {
        Pin::new(&mut self.get_mut().socket).poll_flush(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), axum::Error>> {
        Pin::new(&mut self.get_mut().socket).poll_close(cx)
    }
}
