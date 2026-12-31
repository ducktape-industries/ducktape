//! The halo: a key with no node of its own that reaches the network through a member at the chain's
//! present, checks what it is told against the chain, serves its computer's programs the node API, and
//! runs the approved code placed on it, within the grants its computer accepts and its owner allows.
mod admission;
mod attached;
mod by_link;
mod cpus;
mod freed;
pub mod introducing;
mod join;
mod light;
mod members;
mod mesh;
mod placed;
pub mod process;
mod reach;
pub mod renewing;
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

pub use by_link::{Taken, joins_by_link};
pub use join::LocalMember;
pub use light::{LightNode, Seek, Sought};
pub use members::{Ask, Members};
pub use node_client::wire::HaloStands;
pub use reach::{Holds, Kept, Reached, Source, Unread, Vouch, lanes_told_by, reached_any};

pub const LISTED: &str = node_client::wire::route::LISTED;
pub const HALO_STANDS: &str = node_client::wire::route::HALO_STANDS;
pub const TAKEN_OFF: &str = "the network took this halo off its list: start it again to ask once more, under a new identity.key if its owner had claimed it";
pub const GONE: &str = "the network took this computer off its list, so nothing runs here: add it again with a new invite, by `halo join`, or in the app where one runs it";
/// The newest protocol version this halo's light node executes.
pub const EXECUTES: u64 = host::protocol::CURRENT;
pub use placed::{
    Doors, FILE_CHILD, KEEP, Namespaces, Registration, adopted_last, anchor, answer_confined,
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
    #[error("{0}")]
    Setup(String),
    #[error("{0}")]
    Unreached(String),
    #[error("the node stopped")]
    Stopped,
    #[error("no relay serves this halo: {0}")]
    Unrelayed(String),
    #[error("the halo's QUIC endpoint stopped taking links")]
    EndpointLost,
    #[error("the network adopted a core, which this workspace now holds")]
    Outdated,
    /// The network does not list this halo, and why: it runs again only once it joins anew.
    #[error("{0}")]
    Unlisted(String),
    #[error("its owner asked this computer to start again")]
    AskedAgain {
        /// The height it was asked at, which the next run has met.
        at: u64,
    },
}

pub type Result<T> = std::result::Result<T, Error>;

/// The grants this computer can do, by its operator's settings. A list that names any has `Counts` too, named
/// there or not: the halo counts for itself, so what the list keeps of the computer is no part of it. One that names
/// a grant has the parts of it that have a name of their own.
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
    let named = named.iter().map(grant).collect::<Result<Vec<_>>>()?;
    let mut accepts = placed::with_their_parts(named);
    let runs_programs = !accepts.is_empty();
    let left_out = !accepts.contains(&Capability::Counts);
    let is_added = runs_programs && left_out;
    if is_added {
        accepts.push(Capability::Counts);
    }
    Ok(accepts)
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
    /// Whether this process is the app of the person at this computer.
    in_app: bool,
    ends_once_off_the_list: bool,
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
            in_app: false,
            ends_once_off_the_list: false,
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
    web: node_home::Web,
    reach: Reaching,
    doors: Doors,
    stopped: impl Future<Output = ()>,
) -> Result<()> {
    let key = workspace.identity()?;
    let [member, attached] = mesh::tunnels(workspace.dir())?;
    let (moving, way_moves) = tokio::sync::watch::channel(0);
    let client = member.client_of_ways(way_moves.clone())?;
    let client = client.asking_as(key.clone());
    let Service {
        joined: halo_node,
        accepts,
        opens,
        run_cpus,
        local,
        moves,
        in_app,
        ends_once_off_the_list,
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
    let listing = Listing {
        registration: registration.subscribe(),
        key: key.public_key().as_ref().to_vec(),
        ends_once_off_the_list,
        hosts: light.is_some(),
        lacks: tokio::sync::watch::Sender::new(None),
    };
    let lacks = listing.lacks.clone();
    let claiming = registration.subscribe();
    let home = std::path::absolute(workspace.dir())?;
    let lender = Arc::new(attached::lent::Lender::new(key.clone(), home));
    let own_door = attached.client_of_ways(way_moves.clone())?;
    let routes = attached::routes(own_door, lender.clone())
        .merge(listed_routes(listing))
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
    let door = halo::door::beside(udp.local_addr()?)?.map(halo::Door::from);
    let joining = mesh::Mesh::join(
        context,
        key.clone(),
        client.clone(),
        book,
        udp.into(),
        door,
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
    let named = hex::encode(key.public_key().as_ref());
    let ready = tokio::select! {
        ready = placed::checked(opens, workspace.dir(), &named) => ready,
        () = &mut stopped => {
            peering.hang_up().await;
            return Ok(());
        }
    };
    let host = light.map(|light| {
        placed::Host::new(
            placed::NodeApi {
                round_trip: Arc::new(mesh.round_trip_in()),
                client: client.clone(),
                own: attached::OwnApi::new(bound, lender, mesh.path_in()),
                blobs: placed::blobs::Blobs::kept_in(workspace.dir(), room),
            },
            light,
            key,
            network,
            halo_node.owner,
            halo_node.invited.clone(),
            workspace.dir().to_path_buf(),
            &mesh.halo,
            ready,
            run_cpus,
            registration,
            accepts,
            way_moves,
            doors,
            moves,
            in_app,
            ends_once_off_the_list,
            placed::again::Again {
                members: mesh.ways(),
                way_in: mesh.way_in(),
                met: asked_at,
            },
        )
    });
    let heads = host.as_ref().map(placed::Host::heads);
    lacks.send_replace(Some(
        host.as_ref().map(placed::Host::lacks).unwrap_or_default(),
    ));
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
    key: Vec<u8>,
    ends_once_off_the_list: bool,
    hosts: bool,
    lacks: tokio::sync::watch::Sender<Option<Vec<(String, String)>>>,
}

fn listed_routes(listing: Listing) -> Router {
    Router::new()
        .route(LISTED, axum::routing::get(answered_listed))
        .route(HALO_STANDS, axum::routing::get(answered_stands))
        .with_state(listing)
}

async fn answered_stands(
    axum::extract::State(mut listing): axum::extract::State<Listing>,
) -> (axum::http::StatusCode, Vec<u8>) {
    if !listing.hosts {
        let why = HOSTS_NOTHING.as_bytes().to_vec();
        return (axum::http::StatusCode::SERVICE_UNAVAILABLE, why);
    }
    let mut tried = listing.lacks.subscribe();
    let lacks = tried
        .wait_for(Option::is_some)
        .await
        .ok()
        .and_then(|told| told.clone());
    let owned = listing
        .registration
        .wait_for(|at| at.is_listed())
        .await
        .map(|at| *at == Registration::Held);
    match (lacks, owned) {
        (Some(lacks), Ok(owned)) => {
            let stands = HaloStands {
                key: listing.key,
                owned,
                lacks,
            };
            (axum::http::StatusCode::OK, abi::encode(&stands))
        }
        _ => cut_by_the_end_of_this_run().await,
    }
}

const HOSTS_NOTHING: &str = "this halo hosts no placements, so it never lists itself";

/// A run that is over answers nobody: its end cuts what it was asked, and the run that follows answers whoever asks again.
async fn cut_by_the_end_of_this_run<T>() -> T {
    std::future::pending().await
}

async fn answered_listed(
    axum::extract::State(mut listing): axum::extract::State<Listing>,
) -> (axum::http::StatusCode, String) {
    let is_not = |why: &str| (axum::http::StatusCode::SERVICE_UNAVAILABLE, why.to_owned());
    if !listing.hosts {
        return is_not(HOSTS_NOTHING);
    }
    let settled = listing
        .registration
        .wait_for(|at| *at != Registration::Unasked);
    match settled.await.map(|at| *at) {
        Ok(Registration::Asked | Registration::Held) => {
            let listed = node_client::wire::listed_as(&listing.key);
            (axum::http::StatusCode::OK, listed)
        }
        Ok(Registration::TakenOff) if !listing.ends_once_off_the_list => is_not(TAKEN_OFF),
        Ok(Registration::TakenOff | Registration::Unasked) | Err(_) => {
            cut_by_the_end_of_this_run().await
        }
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
