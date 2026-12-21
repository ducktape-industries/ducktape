//! The halo: a key with no node of its own that reaches the network through any member, checks
//! what it is told against the chain, serves its computer's programs the node API, and runs the
//! approved code the network placed on it, within the grants its computer accepts and its owner allows.
mod attached;
mod join;
mod light;
mod mesh;
mod placed;
pub mod process;
mod tunnel;
mod verb;

use std::future::IntoFuture as _;
use std::sync::Arc;

use abi::role::halo::Capability;
use axum::Router;
use node_home::{HaloNode, Workspace};

pub use join::LocalMember;
pub use light::{LightNode, Seek, Sought};

pub const LISTED: &str = node_client::wire::route::LISTED;
pub use placed::{
    Captured, Desktop, FILE_CHILD, KEEP, answer_confined, confine, delegated, enter, keep, lead,
};
pub use tunnel::Tunnel;
pub use verb::child_verb;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Client(#[from] node_client::Error),
    #[error(transparent)]
    Home(#[from] node_home::Error),
    #[error(transparent)]
    Lane(#[from] halo::Taken),
    #[error("setup: {0}")]
    Setup(String),
    #[error("the node stopped")]
    Stopped,
    #[error("no relay serves this halo: {0}")]
    Unrelayed(String),
    #[error("the halo's QUIC endpoint stopped taking links")]
    EndpointLost,
}

pub type Result<T> = std::result::Result<T, Error>;

fn accepted(named: Option<&[String]>) -> Result<Vec<Capability>> {
    let Some(named) = named else {
        return Ok(Capability::BY_DEFAULT.to_vec());
    };
    let grant = |name: &String| {
        let found = Capability::ALL
            .into_iter()
            .find(|grant| grant.as_str() == name);
        found.ok_or_else(|| {
            Error::Setup(format!(
                "halo-node.toml accepts {name}, which names no grant"
            ))
        })
    };
    named.iter().map(grant).collect()
}

fn opened(named: &[String]) -> Result<Vec<std::path::PathBuf>> {
    let folder = |name: &String| {
        let path = std::path::PathBuf::from(name);
        match path.is_absolute() {
            true => Ok(path),
            false => Err(Error::Setup(format!(
                "halo-node.toml opens {name}, which is no absolute path"
            ))),
        }
    };
    named.iter().map(folder).collect()
}

pub struct Service {
    joined: HaloNode,
    local: Option<mesh::LocalRoute>,
}

impl From<HaloNode> for Service {
    fn from(joined: HaloNode) -> Self {
        Self {
            joined,
            local: None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn serve<E: commonware_runtime::Metrics>(
    context: &E,
    workspace: Workspace,
    service: impl Into<Service>,
    http: std::net::TcpListener,
    relay: Option<std::net::TcpListener>,
    udp: std::net::UdpSocket,
    listed: tokio::sync::watch::Sender<bool>,
    _hold: &node_home::Hold,
    desktop: Option<Arc<dyn Desktop>>,
    web: node_home::Web,
) -> Result<()> {
    let key = workspace.identity()?;
    let [member, attached] = mesh::tunnels(workspace.dir())?;
    let client = member.client()?.asking_as(key.clone());
    let light = workspace
        .settings()?
        .light
        .map(|settings| LightNode::open(&workspace, &settings, &client))
        .transpose()
        .map_err(|reason| node_home::Error::Settings {
            path: workspace.settings_file(),
            reason,
        })?
        .map(Arc::new);
    let (moving, way_moves) = tokio::sync::watch::channel(0);
    if let Some(light) = light.clone() {
        let way_moves = way_moves.clone();
        tokio::spawn(async move {
            if let Err(why) = light.follow(way_moves).await {
                tracing::warn!(
                    target: mesh::TARGET,
                    event = "halo_light_stopped",
                    %why,
                    "the halo's light node stopped following epoch closes"
                );
            }
        });
    }
    let listing = listed.subscribe();
    let doors = placed::Doors::default();
    let routes = attached::routes(attached.client()?)
        .merge(listed_route(listing))
        .merge(placed::door_routes(doors.clone()));
    let tunnels = [member, attached];
    let book = mesh::book::Book::open(workspace.dir());
    let Service {
        joined: halo_node,
        local,
    } = service.into();
    let network = halo_node.chain_id.clone();
    let mesh = mesh::Mesh::join(
        context,
        key.clone(),
        book,
        udp,
        halo_node.peers,
        local.filter(|_| light.is_some()),
        halo_node.chain_id,
        light.clone(),
        tunnels,
        moving,
    )
    .await?;
    http.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(http)?;
    let app = web
        .served(Router::new().merge(routes))
        .layer(node_home::cors());
    let serving = axum::serve(listener, app).into_future();
    let accepts = accepted(halo_node.accepts.as_deref())?;
    let ready = placed::checked(opened(&halo_node.opens)?).await;
    let host = light.map(|light| {
        placed::Host::new(
            placed::NodeApi {
                client: client.clone(),
            },
            light,
            key,
            network,
            halo_node.owner,
            workspace.dir().to_path_buf(),
            &mesh.halo,
            ready,
            listed,
            accepts,
            desktop,
            way_moves,
            doors,
        )
    });
    let heads = host.as_ref().map(placed::Host::heads);
    Box::pin(async move {
        let lost = mesh.halo.endpoint_lost();
        let relaying = mesh.halo.relaying();
        tokio::select! {
            () = lost => {
                tracing::error!(
                    target: mesh::TARGET,
                    event = "halo_endpoint_lost",
                    "the halo's QUIC endpoint stopped taking links; the halo exits so its unit starts it afresh"
                );
                Err(Error::EndpointLost)
            }
            served = serving => served.map_err(Error::from),
            relayed = relayed(relay, relaying) => relayed,
            kept = mesh.keep(client, heads) => kept,
            hosted = placed::hosted(host) => hosted,
        }
    })
    .await
}

async fn relayed(relay: Option<std::net::TcpListener>, relaying: halo::Relaying) -> Result<()> {
    let Some(relay) = relay else {
        return std::future::pending().await;
    };
    relay.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(relay)?;
    relaying.serve(listener).await.map_err(Error::from)
}

fn listed_route(listing: tokio::sync::watch::Receiver<bool>) -> Router {
    Router::new()
        .route(LISTED, axum::routing::get(answered_listed))
        .with_state(listing)
}

async fn answered_listed(
    axum::extract::State(mut listing): axum::extract::State<tokio::sync::watch::Receiver<bool>>,
) -> (axum::http::StatusCode, &'static str) {
    match listing.wait_for(|listed| *listed).await {
        Ok(_) => (axum::http::StatusCode::OK, "listed"),
        Err(_) => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "this halo hosts no placements, so it never lists itself",
        ),
    }
}

pub fn reachable_base(bound: std::net::SocketAddr) -> String {
    format!("http://{}", local_socket(bound))
}

fn local_socket(mut bound: std::net::SocketAddr) -> std::net::SocketAddr {
    let ip = match bound.ip() {
        std::net::IpAddr::V4(ip) if ip.is_unspecified() => {
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        }
        std::net::IpAddr::V6(ip) if ip.is_unspecified() => {
            std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        }
        ip => ip,
    };
    bound.set_ip(ip);
    bound
}

#[cfg(test)]
mod tests;
