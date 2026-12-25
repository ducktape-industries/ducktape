//! A placement shares one HTTP client across whole and streamed requests to public URLs.
//! HTTP/2 is negotiated over TLS, and a server that answers no ping on it is gone. Response streams
//! belong to the run that opened them. A request no connection opened for is told apart from one cut.
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use abi::role::halo::http;
use abi::{Refusal, reason};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect;
use url::Url;

type Held = Arc<tokio::sync::Mutex<reqwest::Response>>;

#[derive(Default)]
pub(crate) struct Pool(tokio::sync::OnceCell<reqwest::Client>);

impl Pool {
    async fn client(&self) -> Result<&reqwest::Client, Refusal> {
        self.0
            .get_or_try_init(|| async { builder().build().map_err(|error| refused(&error)) })
            .await
    }
}

#[derive(Default)]
pub(crate) struct Streams {
    opened: AtomicU64,
    held: Mutex<HashMap<u64, Held>>,
}

impl Streams {
    fn held(&self) -> MutexGuard<'_, HashMap<u64, Held>> {
        self.held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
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

struct PublicOnly;

#[derive(Debug, thiserror::Error)]
#[error("{0} has no public address")]
struct NotPublic(String);

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let found = tokio::net::lookup_host((host.as_str(), 0)).await?;
            let public: Vec<SocketAddr> = found.filter(|address| public(address.ip())).collect();
            if public.is_empty() {
                return Err(Box::new(NotPublic(host)) as Box<dyn std::error::Error + Send + Sync>);
            }
            let addresses: Addrs = Box::new(public.into_iter());
            Ok(addresses)
        })
    }
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(mapped) => public_v4(mapped),
            None => public_v6(ip),
        },
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let this_network = a == 0;
    let shared = a == 100 && (64..128).contains(&b);
    let protocol = a == 192 && b == 0 && c == 0;
    let benchmarking = a == 198 && (18..20).contains(&b);
    let reserved = a >= 240;
    let special = this_network || shared || protocol || benchmarking || reserved;
    let local = ip.is_loopback() || ip.is_private() || ip.is_link_local();
    let unrouted = ip.is_multicast() || ip.is_documentation();
    !(special || local || unrouted)
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let local = ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local();
    let unrouted = ip.is_unspecified() || ip.is_multicast();
    !(local || unrouted)
}

fn public_url(target: &str) -> Result<Url, Refusal> {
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
    if literal.is_some_and(|ip: IpAddr| !public(ip)) {
        return Err(Refusal::new(
            reason::INVALID_INPUT,
            format!("{url} is not a public address"),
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

const KEEPALIVE: Duration = Duration::from_secs(45);
const HTTP2_PING_AFTER_SILENCE: Duration = Duration::from_secs(30);
const HTTP2_PING_ANSWERED_WITHIN: Duration = Duration::from_secs(15);

fn builder() -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder()
        .redirect(redirect::Policy::none())
        .no_proxy()
        .dns_resolver(Arc::new(PublicOnly))
        .tcp_keepalive(KEEPALIVE)
        .tcp_keepalive_interval(KEEPALIVE)
        .tcp_keepalive_retries(None::<u32>)
        .http2_keep_alive_interval(HTTP2_PING_AFTER_SILENCE)
        .http2_keep_alive_timeout(HTTP2_PING_ANSWERED_WITHIN);
    #[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
    let builder = builder.tcp_user_timeout(None::<Duration>);
    builder
}

async fn sent(pool: &Pool, payload: &[u8]) -> Result<reqwest::Response, Refusal> {
    let (head, body): (http::Head, Vec<u8>) = abi::decode(payload)?;
    head.check()?;
    let url = public_url(&head.target)?;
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

pub(crate) async fn fetched(pool: &Pool, payload: &[u8]) -> Result<Vec<u8>, Refusal> {
    let response = sent(pool, payload).await?;
    let status = response.status().as_u16();
    let headers = headers_of(&response);
    let read = response.bytes().await;
    let body = read.map_err(|error| refused(&error))?.to_vec();
    Ok(abi::encode(&http::Response {
        status,
        headers,
        body,
    }))
}

pub(crate) async fn opened(
    pool: &Pool,
    payload: &[u8],
    streams: &Streams,
) -> Result<Vec<u8>, Refusal> {
    let response = sent(pool, payload).await?;
    let status = response.status().as_u16();
    let headers = headers_of(&response);
    let stream = streams.opened.fetch_add(1, Ordering::AcqRel);
    streams
        .held()
        .insert(stream, Arc::new(tokio::sync::Mutex::new(response)));
    Ok(abi::encode(&http::Opened {
        status,
        headers,
        stream,
    }))
}

pub(crate) async fn next_chunk(payload: &[u8], streams: &Streams) -> Result<Vec<u8>, Refusal> {
    let stream: u64 = abi::decode(payload)?;
    let Some(response) = streams.held().get(&stream).cloned() else {
        return Err(Refusal::new(
            reason::NOT_FOUND,
            format!("no stream {stream} is open: it ended, or was never opened"),
        ));
    };
    let chunk = response.lock().await.chunk().await;
    match chunk {
        Ok(Some(chunk)) => Ok(abi::encode(&Some(chunk.to_vec()))),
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

#[cfg(test)]
mod tests;
