//! A placement shares one HTTP client across whole and streamed requests. They go to public URLs, none of
//! them this computer's or its network's, and, by a grant of its own, to servers on this computer's
//! loopback. Response streams belong to the run that opened them. One not sent is told from one cut, and
//! each connection opened for them is counted, how long that took being this computer's own way out.
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use abi::open::Open;
use abi::role::halo::{Capability, HTTP_CONNECT, http};
use abi::{Refusal, reason};
use connections::{Held, Promised};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use node_client::Keepalive;
use reqwest::redirect;
use tower::{Layer, Service};
use url::Url;

use super::beyond::Beyond;
use super::counting::Asker;

/// A response read a chunk at a time, and when its request was asked for.
struct Stream {
    held: Held,
    _unread: Promised,
    asked: Instant,
    pace: Mutex<http::Pace>,
    response: tokio::sync::Mutex<reqwest::Response>,
}

impl Stream {
    fn of(held: &Held, asked: Instant, response: reqwest::Response) -> Stream {
        let pace = http::Pace {
            head_us: micros_since(asked),
            newest_us: None,
        };
        Stream {
            held: held.clone(),
            _unread: held.promises_a_stream(u64::from(MOST_UNREAD)),
            asked,
            pace: Mutex::new(pace),
            response: tokio::sync::Mutex::new(response),
        }
    }

    fn pace(&self) -> MutexGuard<'_, http::Pace> {
        self.pace
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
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

/// Where a placement's grants let its requests go.
#[derive(Clone, Copy)]
pub(crate) struct Reach {
    beyond: bool,
    loopback: bool,
}

impl Reach {
    pub(crate) fn of(grants: &[Capability]) -> Reach {
        Reach {
            beyond: grants.contains(&Capability::Http),
            loopback: grants.contains(&Capability::Loopback),
        }
    }
}

#[derive(Default)]
pub(crate) struct Streams {
    opened: AtomicU64,
    held: Mutex<HashMap<u64, Arc<Stream>>>,
}

impl Streams {
    fn held(&self) -> MutexGuard<'_, HashMap<u64, Arc<Stream>>> {
        self.held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn open(&self, stream: u64) -> Result<Arc<Stream>, Refusal> {
        let held = self.held().get(&stream).cloned();
        held.ok_or_else(|| {
            Refusal::new(
                reason::NOT_FOUND,
                format!("no stream {stream} is open: it ended, or was never opened"),
            )
        })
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

fn with_causes(error: &dyn std::error::Error) -> String {
    let mut told = error.to_string();
    let mut cause = error.source();
    while let Some(next) = cause {
        told.push_str(": ");
        told.push_str(&next.to_string());
        cause = next.source();
    }
    told
}

fn url_within(reach: Reach, beyond: &Beyond, target: &str) -> Result<Url, Refusal> {
    let url = Url::parse(target).map_err(|error| {
        Refusal::new(
            reason::INVALID_INPUT,
            format!("the URL does not parse: {error}"),
        )
    })?;
    let literal = (url.host_str()).and_then(|host| {
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .parse()
            .ok()
    });
    let on_loopback = literal.is_some_and(|ip: IpAddr| ip.to_canonical().is_loopback());
    let let_there = reach.loopback && on_loopback;
    if let_there {
        return Ok(url);
    }
    if !reach.beyond {
        return Err(Refusal::new(
            reason::UNAUTHORIZED,
            format!(
                "{url} names no server on this computer's loopback by its IP address, and the placement grants no {}",
                Capability::Http.as_str()
            ),
        ));
    }
    if literal.is_some_and(|ip| !beyond.holds(ip)) {
        return Err(Refusal::new(
            reason::INVALID_INPUT,
            format!("{url} is not a public address outside this computer's own network"),
        ));
    }
    Ok(url)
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

async fn sent(pool: &Pool, reach: Reach, payload: &[u8]) -> Result<reqwest::Response, Refusal> {
    let (head, body): (http::Head, Vec<u8>) = abi::decode(payload)?;
    head.check()?;
    let url = url_within(reach, &pool.beyond, &head.target)?;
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
    let mut response = sent(pool, reach, payload).await?;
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
    let response = sent(pool, reach, payload).await?;
    let status = response.status().as_u16();
    let headers = headers_of(&response);
    let stream = streams.opened.fetch_add(1, Ordering::AcqRel);
    streams
        .held()
        .insert(stream, Arc::new(Stream::of(held, asked, response)));
    Ok(abi::encode(&http::Opened {
        status,
        headers,
        stream,
    }))
}

pub(crate) async fn next_chunk(payload: &[u8], streams: &Streams) -> Result<Vec<u8>, Refusal> {
    let stream: u64 = abi::decode(payload)?;
    let open = streams.open(stream)?;
    let chunk = open.response.lock().await.chunk().await;
    match chunk {
        Ok(Some(chunk)) => {
            open.held.moved();
            open.pace().newest_us = Some(micros_since(open.asked));
            Ok(abi::encode(&Some(chunk.to_vec())))
        }
        Ok(None) => {
            streams.held().remove(&stream);
            Ok(abi::encode(&None::<Vec<u8>>))
        }
        Err(error) => {
            streams.held().remove(&stream);
            let why = format!("stream {stream} broke off: {}", with_causes(&error));
            Err(Refusal::new(reason::WRONG_STATE, why))
        }
    }
}

pub(crate) fn pace(payload: &[u8], streams: &Streams) -> Result<Vec<u8>, Refusal> {
    let open = streams.open(abi::decode(payload)?)?;
    let pace = *open.pace();
    Ok(abi::encode(&Open::of(&pace)))
}

#[cfg(test)]
mod tests;
