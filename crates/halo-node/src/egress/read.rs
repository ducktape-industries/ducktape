//! The halo node's end of an off-chain read of a shared egress service: a member hands it a call
//! signed under `ducktape:egress-read` (a service, a path and a byte range) over
//! `ducktape/egress`, and it answers the GET's bytes from its own egress.toml, nothing on chain.
use std::sync::Arc;
use std::time::Duration;

use abi::BLOCK_BYTES;
use abi::{Refusal, reason};
use commonware_cryptography::ed25519::PublicKey;
use halo::{Inbound, Links, Members, Streams};
use tokio::io::{AsyncRead, AsyncWrite};

use super::TARGET;
use super::station::{Serving, Station};
use egress_lane::shared::{Fetched, Hop, ReadAsk, told};

const READER: &str = "ducktape-reader";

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
    let from_a_relay = members.seated(from);
    if !from_a_relay {
        return Err(Refusal::new(
            reason::UNAUTHORIZED,
            "only a member hands this halo node a read",
        ));
    }
    let hop: Hop = abi::decode(meta)?;
    let frame = chain_frame::frame::Frame::decode(&hop.frame)?;
    let ask: ReadAsk = abi::decode(&frame.body.payload)?;
    let serving = station.current();
    let wait = Duration::from_millis(hop.wait_ms);
    fetch(&serving, &frame.body.target, &ask, &frame.body.signer, wait).await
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

fn unshared(service: &str) -> Refusal {
    Refusal::new(
        reason::NOT_FOUND,
        format!("this halo node shares no service named {service} for reading"),
    )
}
