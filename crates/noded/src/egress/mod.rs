//! The member's side of egress: it calls nothing itself. It reads, after each applied block, what
//! the program bound to the egress role assigned each halo node it relays, and pools the frames
//! they sign. `lane.rs` is the relay and `read.rs` hands shared reads on.
pub use node_home::egress as config;
pub mod lane;
mod member;
pub(crate) mod read;

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use abi::role::egress::{Query, Reply, RequestRow};
use abi::role::scheduler;
use abi::{BlobId, Origin, ProgramId, Refusal, reason, role};
use egress_lane::Verdict;
use host::{Layer, Tip};
use node::Taken;

use self::config::{Peer, Refused};
use crate::{Context, Daemon, Error, Result, Workspace};

const TARGET: &str = "ducktape::egress";

pub struct Egress {
    workspace: Workspace,
    crosspond: RwLock<Arc<BTreeMap<String, Peer>>>,
    beside: std::sync::OnceLock<crate::Client>,
    reloads: tokio::sync::watch::Sender<u64>,
}

impl Egress {
    pub(crate) fn open(workspace: Workspace) -> std::result::Result<Self, Refused> {
        let crosspond = workspace.egress()?.crosspond;
        Ok(Self {
            workspace,
            crosspond: RwLock::new(Arc::new(crosspond)),
            beside: std::sync::OnceLock::new(),
            reloads: tokio::sync::watch::channel(0).0,
        })
    }

    pub(crate) fn crosspond(&self) -> Arc<BTreeMap<String, Peer>> {
        self.crosspond
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn reload(&self) -> std::result::Result<(), Refused> {
        self.refresh()?;
        self.reloads.send_modify(|count| *count += 1);
        Ok(())
    }

    pub(crate) fn beside(&self) -> Option<crate::Client> {
        self.beside.get().cloned()
    }

    pub(crate) fn run_beside(&self, http: String) -> tokio::sync::watch::Receiver<u64> {
        self.beside.get_or_init(|| crate::Client::new(http));
        self.reloads.subscribe()
    }

    pub(crate) fn refresh(&self) -> std::result::Result<(), Refused> {
        let crosspond = self.workspace.egress()?.crosspond;
        *self
            .crosspond
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(crosspond);
        Ok(())
    }

    pub(crate) fn grants(&self) -> std::io::Result<Vec<Vec<u8>>> {
        self.workspace.egress_grants()
    }

    pub(crate) fn operator(&self) -> std::io::Result<Option<Vec<u8>>> {
        self.workspace.operator()
    }
}

async fn expiry_height<E: Context>(daemon: &Arc<Daemon<E>>, id: scheduler::EntryId) -> Option<u64> {
    let view = daemon.view().ok()?;
    let source = view.source();
    let scheduler = source.roles().get(role::SCHEDULER).cloned()?;
    let query = abi::encode(&scheduler::Query::Entry { id });
    let now = daemon.now();
    let answer = source
        .query(Layer::Confirmed, now, Origin::System, &scheduler, query)
        .await
        .ok()?
        .ok()?;
    match abi::decode(&answer).ok()? {
        scheduler::Reply::Entry(entry) => entry.map(|entry| entry.height),
        scheduler::Reply::Due { .. } => None,
    }
}

pub(crate) struct Reading {
    pub assigned: Vec<RequestRow>,
    pub serving: Vec<String>,
    pub member: bool,
}

fn role<E: Context>(source: &host::Source<'_, E>) -> Option<ProgramId> {
    source.roles().get(role::EGRESS).cloned()
}

async fn ask<E: Context>(
    daemon: &Daemon<E>,
    source: &host::Source<'_, E>,
    role: &ProgramId,
    query: &Query,
) -> Result<Reply> {
    let now = daemon.now();
    let answer = source
        .query(
            Layer::Confirmed,
            now,
            Origin::System,
            role,
            abi::encode(query),
        )
        .await?
        .map_err(Error::Refused)?;
    abi::decode(&answer).map_err(Error::Decode)
}

async fn requests<E: Context>(
    daemon: &Daemon<E>,
    source: &host::Source<'_, E>,
    role: &ProgramId,
    query: &Query,
) -> Result<Vec<RequestRow>> {
    match ask(daemon, source, role, query).await? {
        Reply::Requests(rows) => Ok(rows),
        _ => Err(Error::Corrupt(
            "the egress program answered a request listing with something else".into(),
        )),
    }
}

async fn read_for<E: Context>(
    daemon: &Daemon<E>,
    key: Vec<u8>,
) -> Result<Option<(ProgramId, Tip, Reading)>> {
    let view = daemon.view()?;
    let source = view.source();
    let Some(role) = role(&source) else {
        return Ok(None);
    };
    let assigned = requests(
        daemon,
        &source,
        &role,
        &Query::Assigned { key: key.clone() },
    )
    .await?;
    let Reply::Node(row) = ask(daemon, &source, &role, &Query::Node { key: key.clone() }).await?
    else {
        return Err(Error::Corrupt(
            "the egress program answered a node with something else".into(),
        ));
    };
    let epoch = daemon.network.epoch_after(view.tip().height);
    let member = source
        .epoch_members(epoch)?
        .is_some_and(|members| members.iter().any(|member| member.key == key));
    let mut serving = row.map(|row| row.services).unwrap_or_default();
    serving.sort();
    let reading = Reading {
        assigned,
        serving,
        member,
    };
    Ok(Some((role, view.tip(), reading)))
}

fn taken<E: Context>(
    daemon: &Daemon<E>,
    taken: Result<std::result::Result<Taken, Refusal>>,
    frame: Vec<u8>,
) -> Verdict {
    match taken {
        Ok(Ok(Taken::New(_))) => {
            daemon.relay.send([frame.as_slice()]);
            Verdict::Pending
        }
        Ok(Ok(Taken::Held(_))) => Verdict::Pending,
        Ok(Err(refusal)) => match refusal.reason.as_str() {
            reason::ANCHOR => Verdict::Stale,
            reason::DUPLICATE => Verdict::Carried,
            _ => Verdict::Refused(refusal),
        },
        Err(error) => {
            tracing::warn!(
                target: TARGET,
                event = "egress_unsubmitted",
                reason = "node_failed",
                %error,
                "the node failed to take a halo node's egress frame; it is sent again next block"
            );
            Verdict::Untaken
        }
    }
}

fn stored<E: Context>(
    daemon: &Daemon<E>,
    parts: &[BlobId],
) -> std::result::Result<Vec<u8>, String> {
    let mut body = Vec::new();
    for part in parts {
        let blob = daemon
            .blobs
            .store()
            .get(part)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("part {} is not on this node", abi::hex(part.digest())))?;
        body.extend(blob.body);
    }
    Ok(body)
}
