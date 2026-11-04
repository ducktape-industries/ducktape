//! The halo node as a process, `halo serve` and `halo run`: each starts the runtime with its
//! workspace's log and runs until a signal stops it, and says why it ended in a sentence.
use std::net::{SocketAddr, TcpListener, UdpSocket};

use commonware_runtime::Runner as _;
use commonware_runtime::tokio::{Config, Runner};
use noded::{Client, Logs, Page, Settings, Workspace};

fn said(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn runtime(workspace: &Workspace) -> Config {
    Config::new().with_storage_directory(workspace.runtime_dir())
}

pub fn serve(
    workspace: Workspace,
    source: Client,
    halo: SocketAddr,
    relay_key: &str,
    relay_halo: String,
) -> Result<(), String> {
    let relay_key = hex::decode(relay_key).map_err(said)?;
    let udp = UdpSocket::bind(halo).map_err(said)?;
    let log = workspace.settings().map_err(said)?.log;
    let log = log.unwrap_or_else(|| noded::DEFAULT_LOG.to_string());
    Runner::new(runtime(&workspace)).start(|context| async move {
        Logs::install(&log)?;
        let signalled = noded::signalled().map_err(said)?;
        let serving =
            crate::serve_halo_node(&context, workspace, &source, udp, &relay_key, relay_halo);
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
    http: Option<TcpListener>,
) -> Result<(), String> {
    let Some(halo_node) = workspace.halo_node().map_err(said)? else {
        return Err("this workspace joined no network as a halo node".to_owned());
    };
    let (at, halo) = noded::settle_sockets(workspace, flags).map_err(said)?;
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
    let log = log.unwrap_or_else(|| noded::DEFAULT_LOG.to_string());
    let workspace = workspace.clone();
    Runner::new(runtime(&workspace)).start(|context| async move {
        Logs::install(&log)?;
        let signalled = noded::signalled().map_err(said)?;
        if let Some(page) = page
            && let Err(error) = noded::place_page(&workspace, page).await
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
