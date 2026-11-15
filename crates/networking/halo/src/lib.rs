//! halo: the network between members, off consensus. It carries lanes over QUIC to and from any
//! key that links, a lane capped `Critical` from seated members alone, dialing only seated members,
//! at a class capped by who asks and by the lane. The halo role's table names lanes, ids and caps.

pub mod class;
mod control;
pub mod links;
pub mod members;
#[cfg(feature = "sim")]
pub mod nat;
pub mod pacer;
pub mod plane;
pub mod quic;
pub mod reach;
pub mod relay;
#[cfg(feature = "sim")]
pub mod sim;
mod traffic;
pub mod transport;
pub use traffic::{Traffic, TrafficKey, TrafficPage, TrafficRow};

use std::net::SocketAddr;
use std::sync::Arc;

use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_runtime::Metrics;

pub use abi::role::halo::{Lane, LaneId};
pub use class::Class;
pub use links::{Carried, Linked, Links, Path, Queues, Unintroduced};
pub use members::{Members, Seat};
pub use pacer::{Paced, Pacer};
pub use plane::{Datagrams, Inbound, Plane, Refusal, Streams, Taken};
pub use quic::Udp;
pub use reach::{Https, RELAY_ROUTE, Reach, Reached, SEEN_ROUTE};
pub use relay::Pipe;
pub use transport::{Error, Transport};

const EGRESS_BURST: u64 = 256 << 10;

pub struct Config {
    pub chain: String,
    pub egress_bytes_per_sec: Option<u64>,
    pub udp: Udp,
    pub queues: Queues,
    pub reach: Arc<dyn Reach>,
}

/// Makes keys reachable as peers, for a binding that does not own the halo.
#[derive(Clone)]
pub struct Peering {
    links: Arc<Links>,
    members: Arc<Members>,
}

impl Peering {
    pub fn peer(&self, peers: impl IntoIterator<Item = Seat>) {
        let changed = self.members.peer(peers);
        self.links.peered(changed);
    }

    pub fn connected(&self) -> Vec<Linked> {
        self.links.connected()
    }

    pub fn link_changes(&self, key: &PublicKey) -> tokio::sync::watch::Receiver<()> {
        self.links.link_changes(key)
    }
}

pub struct Halo {
    links: Arc<Links>,
    members: Arc<Members>,
    plane: Plane<Arc<Links>>,
    me: PublicKey,
    membership: tokio::sync::watch::Sender<()>,
}

impl Halo {
    pub fn start<E: Metrics>(
        context: &E,
        identity: PrivateKey,
        config: Config,
    ) -> Result<Halo, quic::Error> {
        let me = identity.public_key();
        let members = Arc::new(Members::default());
        let links = Links::start(
            context,
            identity,
            members.clone(),
            config.udp,
            config.queues,
            config.reach,
            &config.chain,
        )?;
        let pacer = match config.egress_bytes_per_sec {
            Some(rate) => Pacer::new(rate, EGRESS_BURST),
            None => Pacer::unlimited(),
        };
        let plane = Plane::new(Arc::new(links.clone()), members.clone(), pacer);
        Ok(Halo {
            links,
            members,
            plane,
            me,
            membership: tokio::sync::watch::channel(()).0,
        })
    }

    pub fn seat(&self, seats: impl IntoIterator<Item = Seat>) {
        let changed = self.members.seat(seats);
        let moved = !changed.is_empty();
        self.links.seated(changed);
        // A binding that reconciles per-peer state learns the membership moved.
        if moved {
            let _ = self.membership.send(());
        }
    }

    /// Fires whenever the seated members change, so a binding reconciles its per-peer state.
    pub fn membership_changed(&self) -> tokio::sync::watch::Receiver<()> {
        self.membership.subscribe()
    }

    pub fn peer(&self, peers: impl IntoIterator<Item = Seat>) {
        self.peering().peer(peers);
    }

    pub fn peering(&self) -> Peering {
        Peering {
            links: self.links.clone(),
            members: self.members.clone(),
        }
    }

    pub async fn linked(&self, member: &PublicKey) {
        self.links.linked(member).await;
    }

    /// Every key this node holds an open link to now, members and halo clients alike.
    pub fn connected(&self) -> Vec<Linked> {
        self.links.connected()
    }

    pub async fn direct(&self, member: &PublicKey) {
        self.links.direct(member).await;
    }

    pub async fn unlinked(&self, key: &PublicKey) {
        self.links.unlinked(key).await;
    }

    pub fn path(&self, member: &PublicKey) -> Option<Path> {
        self.links.path(member)
    }

    pub fn paths(&self, member: &PublicKey) -> Vec<Path> {
        self.links.paths(member)
    }

    pub fn link_changes(&self, member: &PublicKey) -> tokio::sync::watch::Receiver<()> {
        self.links.link_changes(member)
    }

    pub fn told_lanes(
        &self,
        key: &PublicKey,
    ) -> tokio::sync::watch::Receiver<Option<std::collections::HashMap<String, LaneId>>> {
        self.links.told_lanes(key)
    }

    pub fn reached_at(&self) -> tokio::sync::watch::Receiver<Vec<SocketAddr>> {
        self.links.reached_at()
    }

    pub async fn relayed(&self, pipe: Pipe) -> Result<PublicKey, quic::Error> {
        self.links.relayed(pipe).await
    }

    pub fn members(&self) -> &Arc<Members> {
        &self.members
    }

    pub fn me(&self) -> &PublicKey {
        &self.me
    }

    pub fn plane(&self) -> &Plane<Arc<Links>> {
        &self.plane
    }

    pub fn rebind(&self, udp: std::net::UdpSocket) -> std::io::Result<()> {
        self.links.rebind(udp)
    }

    pub fn unlink(&self, member: &PublicKey) {
        self.links.unlink(member);
    }

    pub fn udp(&self) -> std::io::Result<SocketAddr> {
        self.links.udp()
    }

    pub fn endpoint_lost(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        self.links.endpoint_lost()
    }

    pub async fn introduce(&self, at: &str) -> Result<PublicKey, Unintroduced> {
        self.links.key_at(at).await
    }

    pub async fn dial_self(&self, at: &str) -> Result<(), &'static str> {
        self.links.dial_self(at).await
    }
}
