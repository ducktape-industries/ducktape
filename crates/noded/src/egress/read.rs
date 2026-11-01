//! Off-chain reads of a shared egress service: a call signed under `ducktape:egress-read` names a
//! service, a path and a byte range, and the node serving it answers the GET's bytes, nothing on
//! chain. `called` is the client's end, `hopped` a member's and `relayed` a halo node's.
use std::sync::Arc;
use std::time::Duration;

use abi::role::egress::{DEFAULT_WAIT, Query, Reply};
use abi::{Refusal, reason};
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::DecodeExt as _;
use commonware_cryptography::ed25519::PublicKey;
use halo::{Class, Inbound, Links, Members, Streams};
use host::Submission;
use node::BLOCK_BYTES;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

use super::TARGET;
use super::lane::{read, write};
use super::station::{Serving, Station};
use crate::wire::{Fetched, ReadAsk};
use crate::{Context, Daemon};

const READER: &str = "ducktape-reader";

/// A read one node hands another over `ducktape/egress`: the caller's frame and how far it may go.
#[derive(BorshSerialize, BorshDeserialize)]
struct Hop {
    frame: Vec<u8>,
    onward: Onward,
    wait_ms: u64,
}

/// Where a node may send a read it does not serve itself.
#[derive(Clone, Copy, BorshSerialize, BorshDeserialize)]
enum Onward {
    /// To the keys serving it, then to every other member: the node the caller asked.
    ToMembers,
    /// To the keys serving it that are no member, the halo nodes it relays: a member handed it.
    ToHaloNodes,
}

/// What precedes a read's bytes on a lane stream.
#[derive(Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
struct Head {
    status: u16,
    content_type: Option<String>,
    total: Option<u64>,
    next: Option<u64>,
    len: u64,
}

pub(crate) async fn called<E: Context>(
    daemon: Arc<Daemon<E>>,
    frame: Vec<u8>,
) -> Result<Fetched, Refusal> {
    let (submission, ask) = checked(&daemon, &frame).await?;
    answer(&daemon, &frame, &submission, &ask, Onward::ToMembers).await
}

pub(crate) async fn hopped<E: Context, S>(daemon: Arc<Daemon<E>>, inbound: Inbound<S>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let fetched = handed(&daemon, &inbound.from, &inbound.meta).await;
    let mut stream = inbound.stream;
    if let Err(error) = told(&mut stream, fetched).await {
        tracing::debug!(target: TARGET, event = "egress_read_untold", from = %inbound.from, %error, "a read's answer did not reach the member that handed it");
    }
}

pub(crate) async fn relayed(
    streams: Arc<Streams<Arc<Links>>>,
    members: Arc<Members>,
    station: Arc<Station>,
) {
    while let Some(inbound) = streams.accept().await {
        tokio::spawn(answer_relay(inbound, members.clone(), station.clone()));
    }
}

async fn answer_relay<S>(inbound: Inbound<S>, members: Arc<Members>, station: Arc<Station>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let fetched = asked_by_relay(&inbound.from, &inbound.meta, &members, &station).await;
    let mut stream = inbound.stream;
    if let Err(error) = told(&mut stream, fetched).await {
        tracing::debug!(target: TARGET, event = "egress_read_untold", from = %inbound.from, %error, "a read's answer did not reach the relay that handed it");
    }
}

async fn asked_by_relay(
    from: &PublicKey,
    meta: &[u8],
    members: &Members,
    station: &Station,
) -> Result<Fetched, Refusal> {
    let from_a_relay = members.validator(from);
    if !from_a_relay {
        return Err(Refusal::new(
            reason::UNAUTHORIZED,
            "only a validator hands this halo node a read",
        ));
    }
    let hop: Hop = abi::decode(meta)?;
    let frame = node::Frame::decode(&hop.frame)?;
    let ask: ReadAsk = abi::decode(&frame.body.payload)?;
    let serving = station.current();
    let wait = Duration::from_millis(hop.wait_ms);
    fetch(&serving, &frame.body.target, &ask, &frame.body.signer, wait).await
}

async fn handed<E: Context>(
    daemon: &Daemon<E>,
    from: &PublicKey,
    meta: &[u8],
) -> Result<Fetched, Refusal> {
    let from_a_member = daemon.halo.members().validator(from);
    if !from_a_member {
        return Err(Refusal::new(
            reason::UNAUTHORIZED,
            "only a member hands this node a read",
        ));
    }
    let hop: Hop = abi::decode(meta)?;
    let (submission, ask) = checked(daemon, &hop.frame).await?;
    answer(daemon, &hop.frame, &submission, &ask, hop.onward).await
}

async fn checked<E: Context>(
    daemon: &Daemon<E>,
    frame: &[u8],
) -> Result<(Submission, ReadAsk), Refusal> {
    let submission = node::verify_egress_read(frame, &daemon.descriptor.id())?;
    let tips = daemon.tips.subscribe();
    crate::forward::fresh(&daemon.current, tips, &daemon.finalized, &submission).await?;
    let ask: ReadAsk = abi::decode(&submission.payload)?;
    let asks_nothing = ask.limit == 0;
    if asks_nothing {
        return Err(Refusal::new(
            reason::INVALID_INPUT,
            "a read asks for at least one byte",
        ));
    }
    Ok((submission, ask))
}

async fn answer<E: Context>(
    daemon: &Daemon<E>,
    frame: &[u8],
    submission: &Submission,
    ask: &ReadAsk,
    onward: Onward,
) -> Result<Fetched, Refusal> {
    let service = submission.target.as_str();
    let wait = Duration::from_millis(daemon.descriptor.block_time_ms.saturating_mul(DEFAULT_WAIT));
    let serving = daemon.egress.current();
    let shared_here = shares(&serving, service);
    if shared_here {
        return fetch(&serving, service, ask, &submission.signer, wait).await;
    }
    let me = &daemon.identity;
    let members = members(daemon)?;
    let servers = serving_keys(daemon, service).await?;
    let handed_to_keys: Vec<&Vec<u8>> = match onward {
        Onward::ToMembers => servers
            .iter()
            .chain(members.iter().filter(|member| !servers.contains(*member)))
            .filter(|key| *key != me)
            .collect(),
        Onward::ToHaloNodes => servers
            .iter()
            .filter(|key| *key != me && !members.contains(*key))
            .collect(),
    };
    let hop = Hop {
        frame: frame.to_vec(),
        onward: Onward::ToHaloNodes,
        wait_ms: u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
    };
    let mut refusals = Vec::new();
    for key in handed_to_keys {
        let handed = handed_to(&daemon.egress_lane, key, &hop, ask.limit);
        match tokio::time::timeout(wait, handed).await {
            Ok(Ok(fetched)) => return Ok(fetched),
            Ok(Err(refusal)) => refusals.push(refusal.sentence),
            Err(_) => refusals.push(format!(
                "{} gave no answer in {}ms",
                hex::encode(key),
                wait.as_millis()
            )),
        }
    }
    Err(unserved(service, &refusals))
}

fn shares(serving: &Serving, service: &str) -> bool {
    serving
        .config
        .services
        .get(service)
        .is_some_and(|upstream| upstream.shared)
}

async fn serving_keys<E: Context>(
    daemon: &Daemon<E>,
    service: &str,
) -> Result<Vec<Vec<u8>>, Refusal> {
    let view = daemon.view().map_err(unread)?;
    let source = view.source();
    let Some(role) = super::role(&source) else {
        return Err(Refusal::new(
            reason::UNSUPPORTED,
            "no program fills the egress role",
        ));
    };
    let query = Query::Serving {
        service: service.to_owned(),
    };
    match super::ask(daemon, &source, &role, &query)
        .await
        .map_err(unread)?
    {
        Reply::Serving(keys) => Ok(keys),
        _ => Err(Refusal::new(
            reason::CORRUPT,
            "the egress program answered a serving listing with something else",
        )),
    }
}

fn members<E: Context>(daemon: &Daemon<E>) -> Result<Vec<Vec<u8>>, Refusal> {
    let view = daemon.view().map_err(unread)?;
    let epoch = daemon.network.epoch_after(view.tip().height);
    let members = view.source().epoch_members(epoch).map_err(unread)?;
    Ok(members
        .unwrap_or_default()
        .into_iter()
        .map(|member| member.key)
        .collect())
}

fn unread(error: impl std::fmt::Display) -> Refusal {
    Refusal::new(
        reason::WRONG_STATE,
        format!("this node could not read the egress program: {error}"),
    )
}

fn unserved(service: &str, refusals: &[String]) -> Refusal {
    let said = match refusals.is_empty() {
        true => format!("no node shares {service} for reading"),
        false => format!(
            "no node shared {service} for this read: {}",
            refusals.join("; ")
        ),
    };
    Refusal::new(reason::NOT_FOUND, said)
}

fn unshared(service: &str) -> Refusal {
    Refusal::new(
        reason::NOT_FOUND,
        format!("this node shares no service named {service} for reading"),
    )
}

async fn handed_to(
    streams: &Streams<Arc<Links>>,
    key: &[u8],
    hop: &Hop,
    limit: u64,
) -> Result<Fetched, Refusal> {
    let to = PublicKey::decode(key)
        .map_err(|_| Refusal::new(reason::CORRUPT, "a key serving the service is no node key"))?;
    let meta = abi::encode(hop);
    let stream = streams
        .open(&to, Class::Member, &meta)
        .await
        .map_err(|error| {
            Refusal::new(
                reason::WRONG_STATE,
                format!("{to} was not reached: {error}"),
            )
        })?;
    let mut stream = Box::pin(stream);
    received(&mut stream, limit).await
}

async fn received<S: AsyncRead + Unpin>(stream: &mut S, limit: u64) -> Result<Fetched, Refusal> {
    let head: Result<Head, Refusal> = read(stream, BLOCK_BYTES).await.map_err(unheard)?;
    let head = head?;
    let past_the_ask = head.len > limit.min(BLOCK_BYTES as u64);
    if past_the_ask {
        return Err(Refusal::new(
            reason::PROTOCOL,
            "a read's answer runs past the bytes it asked for",
        ));
    }
    let mut body = vec![0; head.len as usize];
    stream.read_exact(&mut body).await.map_err(unheard)?;
    Ok(Fetched {
        status: head.status,
        content_type: head.content_type,
        total: head.total,
        body,
        next: head.next,
    })
}

fn unheard(error: std::io::Error) -> Refusal {
    Refusal::new(
        reason::WRONG_STATE,
        format!("the node serving the read gave no answer: {error}"),
    )
}

async fn told<S: AsyncWrite + Unpin>(
    stream: &mut S,
    fetched: Result<Fetched, Refusal>,
) -> std::io::Result<()> {
    let (head, body) = match fetched {
        Ok(fetched) => {
            let head = Head {
                status: fetched.status,
                content_type: fetched.content_type,
                total: fetched.total,
                next: fetched.next,
                len: fetched.body.len() as u64,
            };
            (Ok(head), fetched.body)
        }
        Err(refusal) => (Err(refusal), Vec::new()),
    };
    write(stream, &head).await?;
    stream.write_all(&body).await?;
    stream.shutdown().await
}

async fn fetch(
    serving: &Serving,
    service: &str,
    ask: &ReadAsk,
    reader: &[u8],
    wait: Duration,
) -> Result<Fetched, Refusal> {
    let Some(upstream) = serving
        .config
        .services
        .get(service)
        .filter(|upstream| upstream.shared)
    else {
        return Err(unshared(service));
    };
    let url = super::call::join(&upstream.base, &ask.path)
        .map_err(|said| Refusal::new(reason::INVALID_INPUT, said))?;
    let limit = ask.limit.min(BLOCK_BYTES as u64);
    let last = ask.offset.saturating_add(limit - 1);
    let mut request = serving
        .clients
        .services()
        .get(url)
        .timeout(wait)
        .header("range", format!("bytes={}-{last}", ask.offset))
        .header(READER, hex::encode(reader));
    for (name, value) in &upstream.secrets {
        request = request.header(name, value);
    }
    let unanswered = |error: reqwest::Error| {
        Refusal::new(
            reason::WRONG_STATE,
            format!("{service} did not answer the read: {}", error.without_url()),
        )
    };
    let response = request.send().await.map_err(unanswered)?;
    taken(response, ask.offset, limit).await.map_err(unanswered)
}

async fn taken(
    mut response: reqwest::Response,
    offset: u64,
    limit: u64,
) -> Result<Fetched, reqwest::Error> {
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let ranged = status == reqwest::StatusCode::PARTIAL_CONTENT;
    let (skip, total) = match ranged {
        true => (0, range_total(response.headers())),
        false => (offset, response.content_length()),
    };
    let mut kept = Kept::new(skip, limit);
    while let Some(chunk) = response.chunk().await? {
        match kept.take(&chunk) {
            Taking::Room => {}
            Taking::Full => break,
        }
    }
    Ok(kept.fetched(status.as_u16(), content_type, total, offset))
}

fn range_total(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let range = headers.get(reqwest::header::CONTENT_RANGE)?.to_str().ok()?;
    let (_, total) = range.rsplit_once('/')?;
    total.trim().parse().ok()
}

/// Whether a read has room for more of the service's bytes.
#[derive(Debug, PartialEq, Eq)]
enum Taking {
    /// Every byte so far fit.
    Room,
    /// The read is full and the service had more.
    Full,
}

/// The bytes a read keeps of what the service sends: past `skip`, at most `limit`.
struct Kept {
    skip: u64,
    limit: usize,
    body: Vec<u8>,
    beyond: bool,
}

impl Kept {
    fn new(skip: u64, limit: u64) -> Kept {
        Kept {
            skip,
            limit: usize::try_from(limit).unwrap_or(usize::MAX),
            body: Vec::new(),
            beyond: false,
        }
    }

    fn take(&mut self, chunk: &[u8]) -> Taking {
        let skipped = usize::try_from(self.skip)
            .unwrap_or(usize::MAX)
            .min(chunk.len());
        self.skip -= skipped as u64;
        let rest = &chunk[skipped..];
        let room = self.limit - self.body.len();
        let fits = rest.len() <= room;
        if fits {
            self.body.extend_from_slice(rest);
            return Taking::Room;
        }
        self.body.extend_from_slice(&rest[..room]);
        self.beyond = true;
        Taking::Full
    }

    fn fetched(
        self,
        status: u16,
        content_type: Option<String>,
        total: Option<u64>,
        offset: u64,
    ) -> Fetched {
        let end = offset.saturating_add(self.body.len() as u64);
        let ranged_and_filled = status == 206 && self.body.len() == self.limit;
        let next = match total {
            Some(total) => (end < total).then_some(end),
            None => (self.beyond || ranged_and_filled).then_some(end),
        };
        Fetched {
            status,
            content_type,
            total,
            body: self.body,
            next,
        }
    }
}

#[cfg(test)]
mod tests;
