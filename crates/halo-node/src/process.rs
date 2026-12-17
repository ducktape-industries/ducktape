//! The halo as a process until a signal stops it, and how it ended: `halo run`, the node API on its
//! HTTP port, or `halo coordinate`, a coordinator on its UDP port alone. It tells its runner its
//! node key on stdout, `key <hex>`, then `http <url>` or `halo <udp address>`.
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::sync::Arc;

use commonware_cryptography::Signer as _;
use commonware_runtime::Runner as _;
use commonware_runtime::tokio::{Config, Runner};
use node_home::{HaloNode, Hold, Holder, Logs, Page, Settings, Workspace};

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
        let accepts = kept.as_ref().and_then(|kept| kept.accepts.clone());
        let opens = kept
            .as_ref()
            .map(|kept| kept.opens.clone())
            .unwrap_or_default();
        let peers = self
            .peers
            .clone()
            .or(kept.map(|kept| kept.peers))
            .unwrap_or_default();
        Ok(HaloNode {
            chain_id,
            peers,
            owner,
            accepts,
            opens,
        })
    }
}

/// How a halo process ended short of a signal.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// Its QUIC endpoint stopped taking links, so whatever runs it starts it afresh.
    EndpointLost,
    /// It could not start, or stopped on an error, said in a sentence.
    Failed(String),
}

impl std::fmt::Display for Ended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Ended::EndpointLost => write!(f, "{}", crate::Error::EndpointLost),
            Ended::Failed(said) => write!(f, "{said}"),
        }
    }
}

impl From<String> for Ended {
    fn from(said: String) -> Ended {
        Ended::Failed(said)
    }
}

impl From<crate::Error> for Ended {
    fn from(error: crate::Error) -> Ended {
        match error {
            crate::Error::EndpointLost => Ended::EndpointLost,
            other => Ended::Failed(other.to_string()),
        }
    }
}

pub fn join(workspace: &Workspace, node: String, owner: u64) -> Result<HaloNode, String> {
    let hold = workspace.hold(Holder::Join).map_err(said)?;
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

#[allow(clippy::too_many_arguments)]
pub fn run(
    workspace: &Workspace,
    page: Option<&Page>,
    flags: &Settings,
    bootstrap: &Bootstrap,
    http: Option<TcpListener>,
    relay: Option<SocketAddr>,
    desktop: Option<Arc<dyn crate::Desktop>>,
    hold: &Hold,
) -> Result<(), Ended> {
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
    let pairing = node_home::Pairing::settled(workspace, flags).map_err(said)?;
    let workspace = workspace.clone();
    let runtime = Config::new().with_storage_directory(workspace.runtime_dir());
    Runner::new(runtime).start(|context| async move {
        Logs::install(&log)?;
        let signalled = node_home::signalled().map_err(said)?;
        let web = node_home::Web::start(&workspace, page, pairing);
        let key = workspace.identity().map_err(said)?;
        println!("key {}", abi::hex(key.public_key().as_ref()));
        println!("http {address}");
        hold.serving().map_err(said)?;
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
            web,
        );
        tokio::select! {
            ran = running => ran.map_err(Ended::from),
            () = signalled => Ok(()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::Ended;

    #[test]
    fn a_lost_endpoint_ends_apart_from_every_other_error() {
        assert_eq!(Ended::from(crate::Error::EndpointLost), Ended::EndpointLost);
        let stopped = Ended::from(crate::Error::Stopped);
        assert_eq!(stopped, Ended::Failed("the node stopped".to_owned()));
        let refused = Ended::from("no owner".to_owned());
        assert_eq!(refused, Ended::Failed("no owner".to_owned()));
        assert_eq!(
            Ended::EndpointLost.to_string(),
            "the halo's QUIC endpoint stopped taking links"
        );
    }
}

pub fn coordinate(workspace: &Workspace, flags: &Settings, hold: &Hold) -> Result<(), Ended> {
    let (_, halo) = node_home::settle_sockets(workspace, flags).map_err(said)?;
    let udp = UdpSocket::bind(halo).map_err(said)?;
    let log = flags
        .log
        .clone()
        .or(workspace.settings().map_err(said)?.log);
    let log = log.unwrap_or_else(|| node_home::DEFAULT_LOG.to_string());
    let workspace = workspace.clone();
    let runtime = Config::new().with_storage_directory(workspace.runtime_dir());
    Runner::new(runtime).start(|mut context| async move {
        Logs::install(&log)?;
        let signalled = node_home::signalled().map_err(said)?;
        let key = workspace.identity_or_create(&mut context).map_err(said)?;
        let coordinator =
            halo::Coordinator::start(&context, key.clone(), udp.into()).map_err(said)?;
        println!("key {}", abi::hex(key.public_key().as_ref()));
        println!("halo {}", coordinator.udp().map_err(said)?);
        hold.serving().map_err(said)?;
        tokio::select! {
            () = coordinator.endpoint_lost() => Err(Ended::EndpointLost),
            () = signalled => Ok(()),
        }
    })
}
