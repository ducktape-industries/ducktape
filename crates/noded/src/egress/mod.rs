//! The member's side of egress: it calls nothing itself. It keeps the workspace's egress config
//! (crosspond peers, grants, the halo node beside it), and `lane.rs` takes the read hops halo nodes
//! hand it, which `read.rs` answers and hands on.
pub use node_home::egress as config;
pub mod lane;
pub(crate) mod read;

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use abi::role::egress::{Query, Reply};
use abi::{Origin, ProgramId, role};
use host::Layer;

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
