//! Off-chain reads of a shared egress service: a call signed under `ducktape:egress-read` names a
//! service, a path and a byte range, and the node serving it answers the GET's bytes, nothing on
//! chain. `called` is the client's end, `hopped` a member's and `relayed` a halo node's.
use std::sync::Arc;
use std::time::Duration;

use abi::role::egress::{DEFAULT_WAIT, Query, Reply};
use abi::{Refusal, reason};
use commonware_codec::DecodeExt as _;
use commonware_cryptography::ed25519::PublicKey;
use halo::{Class, Inbound, Links, Streams};
use host::Submission;
use tokio::io::{AsyncRead, AsyncWrite};

use super::TARGET;
use crate::wire::{Fetched, ReadAsk};
use crate::{Context, Daemon};
use egress_lane::shared::{Hop, Onward, received, told};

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

async fn handed<E: Context>(
    daemon: &Daemon<E>,
    from: &PublicKey,
    meta: &[u8],
) -> Result<Fetched, Refusal> {
    let from_a_member = daemon.halo.members().seated(from);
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
    let members = members(daemon)?;
    let hop = Hop {
        frame: frame.to_vec(),
        onward: Onward::ToHaloNodes,
        wait_ms: u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
    };
    let to_halo_nodes = matches!(onward, Onward::ToHaloNodes);
    let mut tried = vec![daemon.identity.clone()];
    let mut refusals = Vec::new();
    let mut after = None;
    loop {
        let (servers, next) = serving_page(daemon, service, after).await?;
        for key in servers {
            let passed = tried.contains(&key) || (to_halo_nodes && members.contains(&key));
            if passed {
                continue;
            }
            match hand_to(daemon, &key, &hop, ask.limit, wait).await {
                Ok(fetched) => return Ok(fetched),
                Err(refused) => refusals.push(refused),
            }
            tried.push(key);
        }
        match next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    if !to_halo_nodes {
        for member in members.iter().filter(|member| !tried.contains(*member)) {
            match hand_to(daemon, member, &hop, ask.limit, wait).await {
                Ok(fetched) => return Ok(fetched),
                Err(refused) => refusals.push(refused),
            }
        }
    }
    Err(unserved(service, &refusals))
}

async fn hand_to<E: Context>(
    daemon: &Daemon<E>,
    key: &[u8],
    hop: &Hop,
    limit: u64,
    wait: Duration,
) -> Result<Fetched, String> {
    let handed = handed_to(&daemon.egress_lane, key, hop, limit);
    match tokio::time::timeout(wait, handed).await {
        Ok(Ok(fetched)) => Ok(fetched),
        Ok(Err(refusal)) => Err(refusal.sentence),
        Err(_) => Err(format!(
            "{} gave no answer in {}ms",
            hex::encode(key),
            wait.as_millis()
        )),
    }
}

async fn serving_page<E: Context>(
    daemon: &Daemon<E>,
    service: &str,
    after: Option<Vec<u8>>,
) -> Result<(Vec<Vec<u8>>, Option<Vec<u8>>), Refusal> {
    let view = daemon.view().map_err(unread)?;
    let source = view.source();
    let Some(role) = super::role(&source) else {
        return Err(Refusal::new(
            reason::UNSUPPORTED,
            "no program fills the egress role",
        ));
    };
    let query = Query::ServingPage {
        service: service.to_owned(),
        after,
        limit: None,
    };
    match super::ask(daemon, &source, &role, &query)
        .await
        .map_err(unread)?
    {
        Reply::ServingPage { keys, next, .. } => Ok((keys, next)),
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
