//! The halo node as a process, `halo serve` and `halo run`: each starts the runtime with its
//! workspace's log and runs until a signal stops it, and says why it ended in a sentence.
use std::net::{SocketAddr, TcpListener, UdpSocket};

use commonware_runtime::Runner as _;
use commonware_runtime::tokio::{Config, Runner};
use node_home::{HaloNode, Logs, Page, Settings, Workspace};

#[derive(Clone, Debug, Default)]
pub struct Bootstrap {
    pub peers: Option<Vec<String>>,
    pub chain_id: Option<String>,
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
        let peers = self
            .peers
            .clone()
            .or(kept.map(|kept| kept.peers))
            .unwrap_or_default();
        Ok(HaloNode { chain_id, peers })
    }
}

fn said(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn runtime(workspace: &Workspace) -> Config {
    Config::new().with_storage_directory(workspace.runtime_dir())
}

pub fn serve(workspace: Workspace, halo: SocketAddr, bootstrap: &Bootstrap) -> Result<(), String> {
    let halo_node = bootstrap.over(workspace.halo_node().map_err(said)?)?;
    let udp = UdpSocket::bind(halo).map_err(said)?;
    let log = workspace.settings().map_err(said)?.log;
    let log = log.unwrap_or_else(|| node_home::DEFAULT_LOG.to_string());
    Runner::new(runtime(&workspace)).start(|context| async move {
        Logs::install(&log)?;
        let signalled = node_home::signalled().map_err(said)?;
        let serving = crate::serve_halo_node(
            &context,
            workspace,
            udp,
            halo_node.peers,
            halo_node.chain_id,
        );
        tokio::select! {
            served = serving => served.map_err(said),
            () = signalled => Ok(()),
        }
    })
}

pub fn run(
    workspace: &Workspace,
    page: Option<&Page>,
    flags: &Settings,
    bootstrap: &Bootstrap,
    http: Option<TcpListener>,
) -> Result<(), String> {
    let halo_node = bootstrap.over(workspace.halo_node().map_err(said)?)?;
    let (at, halo) = node_home::settle_sockets(workspace, flags).map_err(said)?;
    let http = match http {
        Some(http) => http,
        None => TcpListener::bind(at).map_err(said)?,
    };
    let udp = UdpSocket::bind(halo).map_err(said)?;
    let address = format!("http://{}", http.local_addr().map_err(said)?);
    let log = flags
        .log
        .clone()
        .or(workspace.settings().map_err(said)?.log);
    let log = log.unwrap_or_else(|| node_home::DEFAULT_LOG.to_string());
    let workspace = workspace.clone();
    Runner::new(runtime(&workspace)).start(|context| async move {
        Logs::install(&log)?;
        let signalled = node_home::signalled().map_err(said)?;
        if let Some(page) = page
            && let Err(error) = node_home::place_page(&workspace, page).await
        {
            tracing::warn!(%error, "the web app is not placed, so the halo node serves what it held");
        }
        println!("http {address}");
        let running = crate::run_halo_node(&context, workspace, halo_node, http, udp, None);
        tokio::select! {
            ran = running => ran.map_err(said),
            () = signalled => Ok(()),
        }
    })
}
