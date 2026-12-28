//! A placement shares one HTTP client across whole and streamed requests. They go to public URLs, none of
//! them this computer's or its network's, and, by a grant of its own, to servers on this computer's
//! loopback. Response streams belong to the run that opened them. One not sent is told from one cut.
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use abi::role::halo::{Capability, http};
use abi::{Refusal, reason};
use node_client::Keepalive;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect;
use url::Url;

type Held = Arc<tokio::sync::Mutex<reqwest::Response>>;

/// The addresses this computer is seen at from outside: its router's, where one stands before it.
pub(crate) type SeenAt = Arc<dyn Fn() -> Vec<IpAddr> + Send + Sync>;

pub(crate) struct Pool {
    beyond: Beyond,
    client: tokio::sync::OnceCell<reqwest::Client>,
}

impl Pool {
    pub(crate) fn new(seen_at: SeenAt) -> Pool {
        Pool {
            beyond: Beyond { seen_at },
            client: tokio::sync::OnceCell::new(),
        }
    }

    async fn client(&self) -> Result<&reqwest::Client, Refusal> {
        let built = || async {
            let client = builder(self.beyond.clone()).build();
            client.map_err(|error| refused(&error))
        };
        self.client.get_or_try_init(built).await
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

#[derive(Debug, thiserror::Error)]
#[error("{0} has no public address outside this computer's own network")]
struct NotBeyond(String);

/// The internet past this computer and the network it stands in.
#[derive(Clone)]
struct Beyond {
    seen_at: SeenAt,
}

impl Beyond {
    fn holds(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        let carried = carried_v4(ip).map(IpAddr::V4);
        let mut ends = std::iter::once(ip).chain(carried);
        ends.all(|ip| public(ip) && !self.is_here(ip))
    }

    fn is_here(&self, ip: IpAddr) -> bool {
        let any: IpAddr = match ip {
            IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
            IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
        };
        let left_from = routes::leaves(any, SocketAddr::new(ip, DISCARD));
        let on_this_network = left_from.is_some_and(|own| one_network(own, ip));
        on_this_network || (self.seen_at)().contains(&ip)
    }
}

impl Resolve for Beyond {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let beyond = self.clone();
        Box::pin(async move {
            let found = tokio::net::lookup_host((host.as_str(), 0)).await?;
            let there: Vec<SocketAddr> = found.filter(|at| beyond.holds(at.ip())).collect();
            if there.is_empty() {
                return Err(Box::new(NotBeyond(host)) as Box<dyn std::error::Error + Send + Sync>);
            }
            let addresses: Addrs = Box::new(there.into_iter());
            Ok(addresses)
        })
    }
}

const DISCARD: u16 = 9;
const SIX_TO_FOUR: u16 = 0x2002;
const TEREDO: [u16; 2] = [0x2001, 0];
const NAT64: [u16; 6] = [0x64, 0xff9b, 0, 0, 0, 0];

fn carried_v4(ip: IpAddr) -> Option<Ipv4Addr> {
    let IpAddr::V6(ip) = ip else {
        return None;
    };
    let parts = ip.segments();
    let [first, second, third, .., seventh, eighth] = parts;
    let (high, low) = match first {
        SIX_TO_FOUR => (second, third),
        _ if parts.starts_with(&TEREDO) => (!seventh, !eighth),
        _ if parts.starts_with(&NAT64) => (seventh, eighth),
        _ => return None,
    };
    Some(Ipv4Addr::from_bits(u32::from(high) << 16 | u32::from(low)))
}

fn one_network(own: IpAddr, ip: IpAddr) -> bool {
    match (own, ip) {
        (IpAddr::V6(own), IpAddr::V6(ip)) => own.segments()[..4] == ip.segments()[..4],
        _ => own == ip,
    }
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => public_v6(ip),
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
    let parts = ip.segments();
    let given_out = parts[0] & 0xe000 == 0x2000;
    given_out || parts.starts_with(&NAT64)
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

const HTTP2_PING_AFTER_SILENCE: Duration = Duration::from_secs(30);
const HTTP2_PING_ANSWERED_WITHIN: Duration = Duration::from_secs(15);

fn builder(beyond: Beyond) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder()
        .redirect(redirect::Policy::none())
        .no_proxy()
        .dns_resolver(Arc::new(beyond))
        .tcp_keepalive(Keepalive::CHROMIUM.idle)
        .tcp_keepalive_interval(Keepalive::CHROMIUM.interval)
        .tcp_keepalive_retries(None::<u32>)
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

pub(crate) async fn fetched(pool: &Pool, reach: Reach, payload: &[u8]) -> Result<Vec<u8>, Refusal> {
    let response = sent(pool, reach, payload).await?;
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
    reach: Reach,
    payload: &[u8],
    streams: &Streams,
) -> Result<Vec<u8>, Refusal> {
    let response = sent(pool, reach, payload).await?;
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
