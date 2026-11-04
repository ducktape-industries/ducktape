//! The `ducktape/egress` lane: a key with no node of its own serves egress through relay
//! nodes. The relay streams it the tip, its assigned requests and their bodies, and pools the
//! frames it signs; halo-node's `serve_halo_node` is the far end, run by `halo serve`, `halo run`
//! and the founder's `ducktape run`.
use std::collections::{BTreeSet, HashMap};
use std::num::NonZeroUsize;
use std::sync::Arc;

use abi::role::egress::RequestRow;
use abi::role::{self, validators};
use abi::{BlobId, ProgramId};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use egress_lane::{LANE, ToBox, ToNode, frame_message_most, read, with_causes, write};
use halo::{Halo, Lane, Seat};
use host::Layer;
use node::{Frame, Preconfirm, Source};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::task::{AbortHandle, JoinSet};

use crate::egress::TARGET;
use crate::wire::Status;
use crate::{Client, Context, Daemon, Error, Result};

pub(crate) fn bind(
    halo: &Halo,
    backlog: NonZeroUsize,
) -> Result<Arc<halo::Streams<Arc<halo::Links>>>> {
    Ok(Arc::new(halo.plane().streams(LANE, backlog.get())?))
}

pub(crate) fn spawn<E: Context>(daemon: Arc<Daemon<E>>, rpc: tokio::runtime::Handle) {
    let streams = daemon.egress_lane.clone();
    let sessions = rpc.clone();
    rpc.spawn(async move {
        while let Some(inbound) = streams.accept().await {
            let opens_a_session = inbound.meta.is_empty();
            let call = egress_lane::member::Call::of(&inbound.meta);
            match (opens_a_session, call) {
                (true, _) => sessions.spawn(relay(daemon.clone(), inbound.from, inbound.stream)),
                (false, Some(call)) => sessions.spawn(crate::egress::member::answer(
                    daemon.clone(),
                    call,
                    inbound.stream,
                )),
                (false, None) => {
                    sessions.spawn(crate::egress::read::hopped(daemon.clone(), inbound))
                }
            };
        }
    });
}

enum Gone {
    Read(std::io::Error),
    Write(std::io::Error),
    TipsClosed,
}

impl Gone {
    fn reason(&self) -> &'static str {
        match self {
            Gone::Read(_) => "read_failed",
            Gone::Write(_) => "write_failed",
            Gone::TipsClosed => "tips_closed",
        }
    }

    fn error(&self) -> Option<&std::io::Error> {
        match self {
            Gone::Read(error) | Gone::Write(error) => Some(error),
            Gone::TipsClosed => None,
        }
    }
}

async fn relay<E: Context, S: AsyncRead + AsyncWrite + Send + 'static>(
    daemon: Arc<Daemon<E>>,
    from: PublicKey,
    stream: S,
) {
    let key = from.as_ref().to_vec();
    let (reader, writer) = tokio::io::split(stream);
    let writer = tokio::sync::Mutex::new(writer);
    let gone = tokio::select! {
        gone = push(&daemon, key, &writer) => gone,
        gone = take(&daemon, reader, &writer) => gone,
    };
    let error = gone.error().map(with_causes);
    tracing::info!(
        target: TARGET,
        event = "egress_halo_node_gone",
        was = "egress_box_gone",
        %from,
        reason = gone.reason(),
        error = error.as_deref(),
        "a halo node serving egress over the lane left this node"
    );
}

async fn push<E: Context, W: AsyncWrite + Unpin>(
    daemon: &Arc<Daemon<E>>,
    key: Vec<u8>,
    writer: &tokio::sync::Mutex<W>,
) -> Gone {
    let hello = ToBox::Hello {
        network: daemon.descriptor.network.clone(),
        block_time_ms: daemon.descriptor.block_time_ms,
    };
    if let Err(error) = write(&mut *writer.lock().await, &hello).await {
        return Gone::Write(error);
    }
    let mut tips = daemon.tips.subscribe();
    let mut bodied = BTreeSet::new();
    let mut fetching: HashMap<u64, AbortHandle> = HashMap::new();
    let mut fetches = JoinSet::new();
    loop {
        let message = match super::read_for(daemon, key.clone()).await {
            Ok(Some((role, tip, reading))) => {
                let assigned: BTreeSet<u64> = reading.assigned.iter().map(|row| row.id).collect();
                bodied.retain(|id| assigned.contains(id));
                fetching.retain(|id, fetch| {
                    let kept = assigned.contains(id);
                    if !kept {
                        fetch.abort();
                    }
                    kept
                });
                for row in &reading.assigned {
                    if bodied.contains(&row.id) || fetching.contains_key(&row.id) {
                        continue;
                    }
                    let id = row.id;
                    let daemon = daemon.clone();
                    let parts = row.request.parts().to_vec();
                    let fetch = fetches.spawn(async move { (id, sought(&daemon, &parts).await) });
                    fetching.insert(id, fetch);
                }
                let open: Vec<u64> = assigned.iter().copied().collect();
                let assigned: Vec<RequestRow> = reading
                    .assigned
                    .into_iter()
                    .filter(|row| bodied.contains(&row.id))
                    .collect();
                let mut expiries = Vec::new();
                for row in &assigned {
                    if let Some(height) = super::expiry_height(daemon, row.expiry).await {
                        expiries.push((row.id, height));
                    }
                }
                Some(ToBox::Read {
                    tip,
                    expiries,
                    role,
                    assigned,
                    open,
                    serving: reading.serving,
                    member: reading.member,
                })
            }
            Ok(None) => Some(ToBox::Unbound),
            Err(error) => {
                tracing::debug!(
                    target: TARGET,
                    event = "egress_lane_unread",
                    reason = "egress_query_failed",
                    %error,
                    "the node could not read the egress program for a halo node"
                );
                None
            }
        };
        if let Some(message) = message
            && let Err(error) = write(&mut *writer.lock().await, &message).await
        {
            return Gone::Write(error);
        }
        tokio::select! {
            changed = tips.changed() => {
                if changed.is_err() {
                    return Gone::TipsClosed;
                }
            }
            Some(done) = fetches.join_next() => {
                let mut done = Some(done);
                while let Some(fetched) = done {
                    if let Ok((id, body)) = fetched
                        && fetching.remove(&id).is_some()
                    {
                        bodied.insert(id);
                        let message = ToBox::Body { id, body };
                        if let Err(error) = write(&mut *writer.lock().await, &message).await {
                            return Gone::Write(error);
                        }
                    }
                    done = fetches.try_join_next();
                }
            }
        }
    }
}

async fn sought<E: Context>(
    daemon: &Daemon<E>,
    parts: &[BlobId],
) -> std::result::Result<Vec<u8>, String> {
    for part in parts {
        let held = daemon.blobs.store().has(part) || daemon.blobs.seek(*part).await;
        if !held {
            return Err(format!(
                "the relay node does not hold part {} yet; no member gave it",
                abi::hex(part.digest())
            ));
        }
    }
    super::stored(daemon, parts)
}

async fn take<E: Context, R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    daemon: &Daemon<E>,
    mut reader: R,
    writer: &tokio::sync::Mutex<W>,
) -> Gone {
    let most = match frame_message_most() {
        Ok(most) => most,
        Err(error) => return Gone::Read(error),
    };
    loop {
        let ToNode::Frame { tag, frame } = match read(&mut reader, most).await {
            Ok(message) => message,
            Err(error) => return Gone::Read(error),
        };
        let taken = daemon
            .submit(frame.clone(), Source::Client, Preconfirm::Off)
            .await;
        let verdict = super::taken(daemon, taken, frame);
        if let Err(error) = write(&mut *writer.lock().await, &ToBox::Taken { tag, verdict }).await {
            return Gone::Write(error);
        }
    }
}

pub struct Seating {
    pub seats: Vec<Seat>,
    pub lanes: Vec<Lane>,
}

pub async fn seating(client: &Client, key: &PrivateKey, status: &Status) -> Result<Seating> {
    let ask = |program: &ProgramId, query: Vec<u8>| {
        Frame::sign_query(
            key,
            status.network.as_bytes(),
            status.anchor(),
            program,
            query,
        )
        .encode()
    };
    let named = |name: &str| status.roles.bound(name).cloned().map_err(Error::Refused);
    let valset = named(role::VALIDATORS)?;
    let members = client
        .query(
            Layer::Confirmed,
            ask(&valset, abi::encode(&validators::Query::Members)),
        )
        .await?;
    let validators::Reply::Members(members) = abi::decode(&members).map_err(Error::Decode)? else {
        return Err(Error::Corrupt(
            "the validators program answered Members with another reply".into(),
        ));
    };
    let validators = client
        .query(
            Layer::Confirmed,
            ask(&valset, abi::encode(&validators::Query::Validators)),
        )
        .await?;
    let validators::Reply::Validators(validators) =
        abi::decode(&validators).map_err(Error::Decode)?
    else {
        return Err(Error::Corrupt(
            "the validators program answered Validators with another reply".into(),
        ));
    };
    let cleared = client
        .query(
            Layer::Confirmed,
            ask(&valset, abi::encode(&validators::Query::HaloCleared)),
        )
        .await;
    let cleared = match cleared {
        Ok(answer) => Ok(answer),
        Err(Error::Refused(refusal)) => Err(refusal),
        Err(error) => return Err(error),
    };
    let cleared = crate::run::halo_cleared(cleared)?;
    let halo = named(role::HALO)?;
    let lanes = client
        .query(
            Layer::Confirmed,
            ask(&halo, abi::encode(&abi::role::halo::Query::Lanes)),
        )
        .await?;
    let abi::role::halo::Reply::Lanes(lanes) = abi::decode(&lanes).map_err(Error::Decode)? else {
        return Err(Error::Corrupt(
            "the halo program answered Lanes with another reply".into(),
        ));
    };
    Ok(Seating {
        seats: crate::run::seats(&members, &validators, &cleared),
        lanes,
    })
}
