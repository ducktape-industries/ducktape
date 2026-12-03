//! The halo as a process, `halo run`: its workspace's key and halo-node.toml, the node API on its
//! HTTP port, until a signal stops it, and why it ended in a sentence.
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::sync::Arc;

use commonware_runtime::Runner as _;
use commonware_runtime::tokio::{Config, Runner};
use node_home::{HaloNode, Logs, Page, Settings, Workspace};

#[derive(Clone, Debug, Default)]
pub struct Bootstrap {
    pub peers: Option<Vec<String>>,
    pub chain_id: Option<String>,
    pub owner: Option<u64>,
}

impl Bootstrap {
    pub fn over(&self, kept: Option<HaloNode>) -> Result<HaloNode, String> {
        let chain_id = self
            .chain_id
            .clone()
            .or(kept.as_ref().map(|kept| kept.chain_id.clone()));
        let Some(chain_id) = chain_id else {
            return Err(
                "no chain id: give --chain-id or write chain_id in halo-node.toml".to_owned(),
            );
        };
        let owner = self.owner.or(kept.as_ref().map(|kept| kept.owner));
        let Some(owner) = owner else {
            return Err("no owner: give --owner or write owner in halo-node.toml".to_owned());
        };
        let evict = kept.as_ref().is_none_or(|kept| kept.evict);
        let accepts = kept.as_ref().and_then(|kept| kept.accepts.clone());
        let peers = self
            .peers
            .clone()
            .or(kept.map(|kept| kept.peers))
            .unwrap_or_default();
        Ok(HaloNode {
            chain_id,
            peers,
            owner,
            evict,
            accepts,
        })
    }
}

pub fn join(workspace: &Workspace, node: String, owner: u64) -> Result<HaloNode, String> {
    let hold = workspace.hold().map_err(said)?;
    let workspace = workspace.clone();
    let runtime = Config::new().with_storage_directory(workspace.runtime_dir());
    Runner::new(runtime).start(|mut context| async move {
        let key = workspace.identity_or_create(&mut context).map_err(said)?;
        crate::join::joined(&workspace, &key, node, owner, &hold)
            .await
            .map_err(said)
    })
}

fn said(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub fn run(
    workspace: &Workspace,
    page: Option<&Page>,
    flags: &Settings,
    bootstrap: &Bootstrap,
    http: Option<TcpListener>,
    relay: Option<SocketAddr>,
    desktop: Option<Arc<dyn crate::Desktop>>,
) -> Result<(), String> {
    let hold = workspace.hold().map_err(said)?;
    let halo_node = bootstrap.over(workspace.halo_node().map_err(said)?)?;
    let (at, halo) = node_home::settle_sockets(workspace, flags).map_err(said)?;
    let http = match http {
        Some(http) => http,
        None => TcpListener::bind(at).map_err(said)?,
    };
    let udp = UdpSocket::bind(halo).map_err(said)?;
    let relay = relay.map(TcpListener::bind).transpose().map_err(said)?;
    let address = format!("http://{}", http.local_addr().map_err(said)?);
    let log = flags
        .log
        .clone()
        .or(workspace.settings().map_err(said)?.log);
    let log = log.unwrap_or_else(|| node_home::DEFAULT_LOG.to_string());
    let workspace = workspace.clone();
    let runtime = Config::new().with_storage_directory(workspace.runtime_dir());
    Runner::new(runtime).start(|context| async move {
        Logs::install(&log)?;
        let signalled = node_home::signalled().map_err(said)?;
        if let Some(page) = page {
            let placed = node_home::place_page(&workspace, page).await;
            if let Err(error) = placed {
                tracing::warn!(%error, "the web app is not placed, so the halo serves what it held");
            }
        }
        println!("http {address}");
        let running = crate::serve(
            &context,
            workspace,
            halo_node,
            http,
            relay,
            udp,
            tokio::sync::watch::Sender::new(false),
            hold,
            desktop,
        );
        tokio::select! {
            ran = running => ran.map_err(said),
            () = signalled => Ok(()),
        }
    })
}
