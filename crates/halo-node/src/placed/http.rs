//! A placement shares one HTTP client across whole and streamed requests. They go to public URLs, none of
//! them this computer's or its network's, and, by a grant of its own, to servers on this computer's
//! loopback. Response streams belong to the run that opened them, and one opened for a row of the network's
//! state is let go with that row. One not sent is told from one cut, and each connection opened for them is
//! counted, how long that took being this computer's own way out.
use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use abi::open::Open;
use abi::role::halo::{Capability, Given, HTTP_CONNECT, http};
use abi::{Refusal, reason};
use connections::{Held, Promised};
use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared};
use node_client::Keepalive;
use reqwest::redirect;
use tokio::task::AbortHandle;
use tower::{Layer, Service};
use url::Url;

use super::beyond::Beyond;
use super::counting::Asker;

/// Answers once the row a request was sent for is gone, with a height it is gone at.
type Gone = Shared<BoxFuture<'static, u64>>;

/// Why a request came to nothing.
#[derive(Debug)]
pub(crate) enum Failed {
    Refused(Refusal),
    /// The row it was sent for is gone at this height.
    LetGo(u64),
}

impl From<Refusal> for Failed {
    fn from(refusal: Refusal) -> Failed {
        Failed::Refused(refusal)
    }
}

impl Failed {
    pub(crate) fn refusal(self) -> Refusal {
        match self {
            Failed::Refused(refusal) => refusal,
            Failed::LetGo(height) => Refusal::new(
                reason::STALE,
                format!(
                    "the row this request was sent for is gone at height {height}, so it was let go"
                ),
            ),
        }
    }
}

/// The row a stream is open for, and the task that lets the stream go with it.
struct Until {
    gone: Gone,
    letting_go: AbortHandle,
}

impl Drop for Until {
    fn drop(&mut self) {
        self.letting_go.abort();
    }
}

/// A response read a chunk at a time, and when its request was asked for.
struct Stream {
    held: Held,
    url: Url,
    _unread: Promised,
    asked: Instant,
    pace: Mutex<http::Pace>,
    response: tokio::sync::Mutex<reqwest::Response>,
    until: Option<Until>,
}

impl Stream {
    fn of(
        held: &Held,
        asked: Instant,
        response: reqwest::Response,
        until: Option<Until>,
    ) -> Stream {
        let pace = http::Pace {
            head_us: micros_since(asked),
            newest_us: None,
        };
        Stream {
            held: held.clone(),
            url: response.url().clone(),
            _unread: held.promises_a_stream(u64::from(MOST_UNREAD)),
            asked,
            pace: Mutex::new(pace),
            response: tokio::sync::Mutex::new(response),
            until,
        }
    }

    async fn chunk(&self) -> Result<reqwest::Result<Option<Vec<u8>>>, Failed> {
        let read = async {
            let chunk = self.response.lock().await.chunk().await;
            chunk.map(|chunk| chunk.map(|bytes| bytes.to_vec()))
        };
        match &self.until {
            Some(until) => while_it_stands(until.gone.clone(), read).await,
            None => Ok(read.await),
        }
    }

    fn pace(&self) -> MutexGuard<'_, http::Pace> {
        self.pace
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

async fn while_it_stands<T>(gone: Gone, work: impl Future<Output = T>) -> Result<T, Failed> {
    tokio::select! {
        biased;
        height = gone => Err(Failed::LetGo(height)),
        done = work => Ok(done),
    }
}

fn micros_since(asked: Instant) -> u64 {
    u64::try_from(asked.elapsed().as_micros()).unwrap_or(u64::MAX)
}

pub(crate) struct Pool {
    beyond: Beyond,
    asker: Asker,
    client: tokio::sync::OnceCell<reqwest::Client>,
}

impl Pool {
    pub(crate) fn new(beyond: Beyond, asker: Asker) -> Pool {
        Pool {
            beyond,
            asker,
            client: tokio::sync::OnceCell::new(),
        }
    }

    async fn client(&self) -> Result<&reqwest::Client, Refusal> {
        let built = || async {
            let client = builder(self.beyond.clone(), self.asker.clone()).build();
            client.map_err(|error| refused(&error))
        };
        self.client.get_or_try_init(built).await
    }
}

/// Counts each connection a client opens, from its name looked up to its TLS agreed on.
#[derive(Clone)]
struct Connects(Asker);

#[derive(Clone)]
struct Connecting<S> {
    connector: S,
    asker: Asker,
}

impl<S> Layer<S> for Connects {
    type Service = Connecting<S>;

    fn layer(&self, connector: S) -> Connecting<S> {
        Connecting {
            connector,
            asker: self.0.clone(),
        }
    }
}

impl<To, S> Service<To> for Connecting<S>
where
    S: Service<To> + 'static,
    S::Future: Send + 'static,
    To: 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = BoxFuture<'static, Result<S::Response, S::Error>>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.connector.poll_ready(context)
    }

    fn call(&mut self, to: To) -> Self::Future {
        let asking = self.asker.asks(HTTP_CONNECT);
        let connected = self.connector.call(to);
        connected
            .inspect(move |connected| asking.answered(connected.is_err()))
            .boxed()
    }
}

/// Where what a program was given lets its requests go.
#[derive(Clone)]
pub(crate) struct Reach(Arc<Given>);

impl Reach {
    pub(crate) fn of(given: Arc<Given>) -> Reach {
        Reach(given)
    }

    fn goes_beyond(&self) -> bool {
        self.0.has(Capability::Http)
    }

    /// Whether its owner lets it call servers on this computer's loopback, and then this one.
    fn calls_here(&self, server: SocketAddr) -> Option<bool> {
        (self.0.has(Capability::Loopback)).then(|| self.0.calls(server))
    }
}

#[derive(Clone)]
enum Listed {
    Open(Arc<Stream>),
    LetGo(u64),
}

type List = Mutex<HashMap<u64, Listed>>;

fn locked(list: &List) -> MutexGuard<'_, HashMap<u64, Listed>> {
    list.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Default)]
pub(crate) struct Streams {
    opened: AtomicU64,
    list: Arc<List>,
}

impl Streams {
    fn keep(
        &self,
        held: &Held,
        asked: Instant,
        response: reqwest::Response,
        gone: Option<Gone>,
    ) -> Vec<u8> {
        let stream = self.opened.fetch_add(1, Ordering::AcqRel);
        let opened = http::Opened {
            status: response.status().as_u16(),
            headers: headers_of(&response),
            stream,
        };
        let mut list = locked(&self.list);
        let until = gone.map(|gone| Until {
            letting_go: self.let_go_with(stream, gone.clone()),
            gone,
        });
        let kept = Arc::new(Stream::of(held, asked, response, until));
        list.insert(stream, Listed::Open(kept));
        abi::encode(&opened)
    }

    fn let_go_with(&self, stream: u64, gone: Gone) -> AbortHandle {
        let list = Arc::downgrade(&self.list);
        let letting_go = async move {
            let height = gone.await;
            let Some(list) = list.upgrade() else {
                return;
            };
            if let Some(listed) = locked(&list).get_mut(&stream) {
                *listed = Listed::LetGo(height);
            }
        };
        tokio::spawn(letting_go).abort_handle()
    }

    fn open(&self, stream: u64) -> Result<Arc<Stream>, Failed> {
        let listed = locked(&self.list).get(&stream).cloned();
        match listed {
            Some(Listed::Open(open)) => Ok(open),
            Some(Listed::LetGo(height)) => Err(Failed::LetGo(height)),
            None => Err(Failed::Refused(Refusal::new(
                reason::NOT_FOUND,
                format!("no stream {stream} is open: it ended, or was never opened"),
            ))),
        }
    }
}

fn refused(error: &dyn std::error::Error) -> Refusal {
    Refusal::new(reason::WRONG_STATE, with_causes(error))
}

fn unsent(error: &reqwest::Error) -> Refusal {
    match error.is_connect() {
        true => Refusal::new(reason::NOT_FOUND, with_causes(error)),
        false => refused(error),
    }
}

pub(crate) fn with_causes(error: &dyn std::error::Error) -> String {
    let mut told = error.to_string();
    let mut cause = error.source();
    while let Some(next) = cause {
        told.push_str(": ");
        told.push_str(&next.to_string());
        cause = next.source();
    }
    told
}

fn url_within(reach: &Reach, beyond: &Beyond, target: &str) -> Result<Url, Refusal> {
    let url = Url::parse(target).map_err(|error| {
        Refusal::new(
            reason::INVALID_INPUT,
            format!("the URL does not parse: {error}"),
        )
    })?;
    let leads_out = goes_to(reach, &url)?;
    if leads_out && ip_of(&url).is_some_and(|ip| !beyond.holds(ip)) {
        return Err(Refusal::new(
            reason::INVALID_INPUT,
            format!("{url} is not a public address outside this computer's own network"),
        ));
    }
    Ok(url)
}

fn ip_of(url: &Url) -> Option<IpAddr> {
    let host = url.host_str()?;
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse()
        .ok()
}

/// Whether `url`, where the program may send a request, leads past this computer: refused where it may not.
fn goes_to(reach: &Reach, url: &Url) -> Result<bool, Refusal> {
    let here = ip_of(url)
        .map(|ip| ip.to_canonical())
        .filter(IpAddr::is_loopback);
    let server = (here.zip(url.port_or_known_default())).map(|(ip, port)| (ip, port).into());
    let its_owner_says = server.and_then(|server| reach.calls_here(server));
    match its_owner_says {
        Some(true) => return Ok(false),
        Some(false) => {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                format!(
                    "{url} is none of the servers this computer's owner lets the program call here"
                ),
            ));
        }
        None => {}
    }
    if !reach.goes_beyond() {
        return Err(Refusal::new(
            reason::UNAUTHORIZED,
            format!(
                "{url} names no server on this computer's loopback by its IP address, and the placement grants no {}",
                Capability::Http.as_str()
            ),
        ));
    }
    Ok(true)
}

fn method(method: &http::Method) -> Result<reqwest::Method, Refusal> {
    let known = match method {
        http::Method::Get => reqwest::Method::GET,
        http::Method::Post => reqwest::Method::POST,
        http::Method::Put => reqwest::Method::PUT,
        http::Method::Patch => reqwest::Method::PATCH,
        http::Method::Delete => reqwest::Method::DELETE,
        http::Method::Named(token) => {
            let read = reqwest::Method::from_bytes(token.as_bytes());
            read.map_err(|_| Refusal::new(reason::INVALID_INPUT, "no HTTP token names the method"))?
        }
    };
    Ok(known)
}

const MOST_UNREAD: u32 = 2 << 20;
const HTTP2_PING_AFTER_SILENCE: Duration = Duration::from_secs(30);
const HTTP2_PING_ANSWERED_WITHIN: Duration = Duration::from_secs(15);

fn builder(beyond: Beyond, asker: Asker) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder()
        .redirect(redirect::Policy::none())
        .no_proxy()
        .dns_resolver(Arc::new(beyond))
        .connector_layer(Connects(asker))
        .tcp_keepalive(Keepalive::CHROMIUM.idle)
        .tcp_keepalive_interval(Keepalive::CHROMIUM.interval)
        .tcp_keepalive_retries(None::<u32>)
        .http2_initial_stream_window_size(MOST_UNREAD)
        .http2_keep_alive_interval(HTTP2_PING_AFTER_SILENCE)
        .http2_keep_alive_timeout(HTTP2_PING_ANSWERED_WITHIN);
    #[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
    let builder = builder.tcp_user_timeout(None::<Duration>);
    builder
}

type Request = (http::Head, Vec<u8>);

async fn sent(
    pool: &Pool,
    reach: Reach,
    (head, body): Request,
) -> Result<reqwest::Response, Refusal> {
    head.check()?;
    let url = url_within(&reach, &pool.beyond, &head.target)?;
    let client = pool.client().await?;
    let mut request = client.request(method(&head.method)?, url);
    for (name, value) in &head.headers {
        request = request.header(name, value);
    }
    let sent = request.body(body).send().await;
    sent.map_err(|error| unsent(&error))
}

fn headers_of(response: &reqwest::Response) -> Vec<(String, String)> {
    response
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            let value = value.to_str().ok()?;
            Some((name.as_str().to_owned(), value.to_owned()))
        })
        .collect()
}

pub(crate) async fn fetched(
    pool: &Pool,
    reach: Reach,
    payload: &[u8],
    held: &Held,
) -> Result<Vec<u8>, Refusal> {
    let mut response = sent(pool, reach, abi::decode(payload)?).await?;
    let status = response.status().as_u16();
    let headers = headers_of(&response);
    let mut body = Vec::new();
    let mut kept = held.keeps(0);
    while let Some(chunk) = response.chunk().await.map_err(|error| refused(&error))? {
        held.moved();
        body.extend_from_slice(&chunk);
        kept.set(body.capacity() as u64);
    }
    Ok(abi::encode(&http::Response {
        status,
        headers,
        body,
    }))
}

pub(crate) async fn opened(
    pool: &Pool,
    reach: Reach,
    payload: &[u8],
    streams: &Streams,
    held: &Held,
) -> Result<Vec<u8>, Refusal> {
    let asked = Instant::now();
    let response = sent(pool, reach, abi::decode(payload)?).await?;
    Ok(streams.keep(held, asked, response, None))
}

pub(crate) async fn opened_while(
    pool: &Pool,
    reach: Reach,
    request: Request,
    streams: &Streams,
    held: &Held,
    gone: impl Future<Output = u64> + Send + 'static,
) -> Result<Vec<u8>, Failed> {
    let asked = Instant::now();
    let gone = gone.boxed().shared();
    let response = while_it_stands(gone.clone(), sent(pool, reach, request)).await??;
    Ok(streams.keep(held, asked, response, Some(gone)))
}

/// The next chunk of a stream whose server the program may still call. One it may not is let go.
pub(crate) async fn next_within(
    reach: Reach,
    payload: &[u8],
    streams: &Streams,
) -> Result<Vec<u8>, Failed> {
    let stream: u64 = abi::decode(payload)?;
    let open = streams.open(stream)?;
    if let Err(refusal) = goes_to(&reach, &open.url) {
        locked(&streams.list).remove(&stream);
        return Err(refusal.into());
    }
    next_chunk(payload, streams).await
}

async fn next_chunk(payload: &[u8], streams: &Streams) -> Result<Vec<u8>, Failed> {
    let stream: u64 = abi::decode(payload)?;
    let open = streams.open(stream)?;
    match open.chunk().await? {
        Ok(Some(chunk)) => {
            open.held.moved();
            open.pace().newest_us = Some(micros_since(open.asked));
            Ok(abi::encode(&Some(chunk)))
        }
        Ok(None) => {
            locked(&streams.list).remove(&stream);
            Ok(abi::encode(&None::<Vec<u8>>))
        }
        Err(error) => {
            locked(&streams.list).remove(&stream);
            let why = format!("stream {stream} broke off: {}", with_causes(&error));
            Err(Refusal::new(reason::WRONG_STATE, why).into())
        }
    }
}

pub(crate) fn pace(payload: &[u8], streams: &Streams) -> Result<Vec<u8>, Refusal> {
    let open = streams
        .open(abi::decode(payload)?)
        .map_err(Failed::refusal)?;
    let pace = *open.pace();
    Ok(abi::encode(&Open::of(&pace)))
}

#[cfg(test)]
mod tests;
