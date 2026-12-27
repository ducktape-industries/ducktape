//! The halo: a key with no node of its own that reaches the network through a member at the chain's
//! present, checks what it is told against the chain, serves its computer's programs the node API, and
//! runs the approved code placed on it, within the grants its computer accepts and its owner allows.
mod attached;
mod cpus;
mod join;
mod light;
mod members;
mod mesh;
mod placed;
pub mod process;
mod reach;
mod tunnel;
mod verb;

use std::future::IntoFuture as _;
use std::sync::{Arc, LazyLock};

use abi::role::halo::Capability;
use axum::Router;
use commonware_cryptography::Signer as _;
use connections::http::{Caller, Listening, Port, carried};
use connections::{Connections, Sizes};
use node_home::{CpuList, HaloNode, Workspace};

pub use join::LocalMember;
pub use light::{LightNode, Seek, Sought};
pub use members::{Ask, Members};
pub use reach::{Kept, Reached, Source, Vouch, lanes_told_by, reached};

pub const LISTED: &str = node_client::wire::route::LISTED;
pub const TAKEN_OFF: &str = "the network took this halo off its list: start it again to ask once more, under a new identity.key if its owner had claimed it";
/// The newest protocol version this halo's light node executes.
pub const EXECUTES: u64 = host::protocol::CURRENT;
pub use placed::{
    Captured, Desktop, Doors, FILE_CHILD, KEEP, Registration, adopted_last, answer_confined,
    confine, delegated, door_routes, enter, keep, lead, sealed_for, unsplit_here, value_given,
};
pub use tunnel::{Tunnel, Unopened, Way};
pub use verb::{CHILD_VERBS, child_verb};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Client(#[from] node_client::Error),
    #[error(transparent)]
    Unfollowed(#[from] node_client::Unfollowed),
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
    #[error("the network adopted a core, which this workspace now holds")]
    Outdated,
    #[error("its owner asked this computer to start again")]
    AskedAgain {
        /// The height it was asked at, which the next run has met.
        at: u64,
    },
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

/// Whether a serving halo reaches its network, told each time it changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    /// It goes through a member whose node is at the chain's present.
    Reached,
    /// It has none to go through, and why; it goes on waiting for one.
    Away(String),
}

pub type Reaching = Arc<dyn Fn(Reach) + Send + Sync>;

pub struct Service {
    joined: HaloNode,
    accepts: Vec<Capability>,
    opens: Vec<std::path::PathBuf>,
    run_cpus: Option<CpuList>,
    local: Option<mesh::LocalRoute>,
    /// Whether this process is a halo program of its own, which moves to the core its network
    /// adopts, not a part of a program that moves itself.
    moves: bool,
    /// The height the run before this one was asked to start again at, which ended it.
    asked_at: Option<u64>,
}

impl TryFrom<HaloNode> for Service {
    type Error = Error;

    fn try_from(joined: HaloNode) -> Result<Self> {
        Ok(Self {
            accepts: accepted(joined.accepts.as_deref())?,
            opens: opened(&joined.opens)?,
            run_cpus: joined.run_cpus.clone().map(cpus::permitted).transpose()?,
            joined,
            local: None,
            moves: false,
            asked_at: node_home::adopted::asked_at(),
        })
    }
}

/// Every connection to this process, whichever of its doors or halos took it, so they share one room.
/// It is sized by what a node speaks: a request's head, and the largest thing one may ask.
pub fn connections() -> Arc<Connections> {
    static OPEN: LazyLock<Arc<Connections>> = LazyLock::new(|| {
        Connections::here(Sizes {
            idle: node_client::wire::REQUEST_HEAD_BYTES as u64,
            largest: node_client::wire::SESSION_MESSAGE_BYTES as u64,
        })
    });
    OPEN.clone()
}

#[allow(clippy::too_many_arguments)]
pub async fn serve<E: commonware_runtime::Metrics>(
    context: &E,
    workspace: Workspace,
    service: Service,
    http: std::net::TcpListener,
    relay: Option<std::net::TcpListener>,
    udp: std::net::UdpSocket,
    registration: tokio::sync::watch::Sender<Registration>,
    _hold: &node_home::Hold,
    desktop: Option<Arc<dyn Desktop>>,
    web: node_home::Web,
    reach: Reaching,
    doors: Doors,
    stopped: impl Future<Output = ()>,
) -> Result<()> {
    let key = workspace.identity()?;
    let [member, attached] = mesh::tunnels(workspace.dir())?;
    let client = member.client()?.asking_as(key.clone());
    let Service {
        joined: halo_node,
        accepts,
        opens,
        run_cpus,
        local,
        moves,
        asked_at,
    } = service;
    let light = halo_node
        .trusts(workspace.settings()?.light)?
        .map(|settings| LightNode::open(&workspace, &settings, &client))
        .transpose()
        .map_err(Error::Setup)?
        .map(Arc::new);
    if let Some(light) = &light {
        tracing::info!(
            target: mesh::TARGET,
            event = "light_opened",
            verify = light.verifies(),
            "the light node reads rows through its node, proving them only when it verifies"
        );
    }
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
    let listing = registration.subscribe();
    let claiming = registration.subscribe();
    let routes = attached::routes(attached.client()?, &key)
        .merge(listed_route(listing, key.public_key().as_ref()))
        .merge(door_routes(doors.clone()));
    let tunnels = [member, attached];
    let book = mesh::book::Book::open(workspace.dir());
    let network = halo_node.chain_id.clone();
    http.set_nonblocking(true)?;
    let bound = http.local_addr()?;
    let listener = tokio::net::TcpListener::from_std(http)?;
    let app = web
        .served(Router::new().merge(routes))
        .layer(node_home::cors())
        .layer(axum::middleware::from_fn(carried));
    let connections = connections();
    let port = Port {
        listener,
        connections: connections.clone(),
    };
    let app = app.into_make_service_with_connect_info::<Caller>();
    let serving = axum::serve(Listening(port), app).into_future();
    tokio::pin!(serving, stopped);
    let room: placed::blobs::Room = match local.is_some() {
        true => placed::blobs::no_room,
        false => placed::blobs::disk_room,
    };
    let joining = mesh::Mesh::join(
        context,
        key.clone(),
        book,
        udp,
        halo_node.peers,
        local.filter(|_| light.is_some()),
        light.clone(),
        tunnels,
        moving,
        &reach,
        connections,
    );
    let mesh = tokio::select! {
        served = &mut serving => return served.map_err(Error::from),
        () = &mut stopped => return Ok(()),
        joined = joining => joined?,
    };
    let peering = mesh.halo.peering();
    let ready = tokio::select! {
        ready = placed::checked(opens) => ready,
        () = &mut stopped => {
            peering.hang_up().await;
            return Ok(());
        }
    };
    let host = light.map(|light| {
        placed::Host::new(
            placed::NodeApi {
                client: client.clone(),
                own: attached::OwnApi::new(bound, &key, mesh.path_in()),
                blobs: placed::blobs::Blobs::kept_in(workspace.dir(), room),
            },
            light,
            key,
            network,
            halo_node.owner,
            workspace.dir().to_path_buf(),
            &mesh.halo,
            ready,
            run_cpus,
            registration,
            accepts,
            desktop,
            way_moves,
            doors,
            moves,
            placed::again::Again {
                members: mesh.ways(),
                way_in: mesh.way_in(),
                met: asked_at,
            },
        )
    });
    let heads = host.as_ref().map(placed::Host::heads);
    let ended = Box::pin(async move {
        let lost = mesh.halo.endpoint_lost();
        let way_in = mesh.way_in();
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
            () = stopped => Ok(()),
            relayed = relayed(relay, relaying) => relayed,
            told = mesh::reach_told(way_in, reach) => told,
            kept = mesh.keep(client, heads, claiming) => kept,
            hosted = placed::hosted(host) => hosted,
        }
    })
    .await;
    peering.hang_up().await;
    ended
}

async fn relayed(relay: Option<std::net::TcpListener>, relaying: halo::Relaying) -> Result<()> {
    let Some(relay) = relay else {
        return std::future::pending().await;
    };
    relay.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(relay)?;
    relaying.serve(listener).await.map_err(Error::from)
}

#[derive(Clone)]
struct Listing {
    registration: tokio::sync::watch::Receiver<Registration>,
    halo: String,
}

fn listed_route(registration: tokio::sync::watch::Receiver<Registration>, halo: &[u8]) -> Router {
    let listing = Listing {
        registration,
        halo: node_client::wire::listed_as(halo),
    };
    Router::new()
        .route(LISTED, axum::routing::get(answered_listed))
        .with_state(listing)
}

async fn answered_listed(
    axum::extract::State(mut listing): axum::extract::State<Listing>,
) -> (axum::http::StatusCode, String) {
    let settled = listing
        .registration
        .wait_for(|at| *at != Registration::Unasked);
    let why = match settled.await.map(|at| *at) {
        Ok(Registration::Asked | Registration::Held) => {
            return (axum::http::StatusCode::OK, listing.halo);
        }
        Ok(Registration::TakenOff) => TAKEN_OFF,
        Ok(Registration::Unasked) | Err(_) => {
            "this halo hosts no placements, so it never lists itself"
        }
    };
    (axum::http::StatusCode::SERVICE_UNAVAILABLE, why.to_owned())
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
