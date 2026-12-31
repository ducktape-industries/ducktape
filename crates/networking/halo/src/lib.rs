//! halo: the network between members, off consensus. It carries lanes over QUIC to and from any
//! key that links, a lane capped `Critical` from seated members alone, keeping links to seated
//! members, held peers and coordinators; a key a coordinator introduces that it keeps no link to is
//! dialed once the host's `Admission` lets it in. A `Coordinator` serves introductions, no lane, and
//! as an introducer finds networks and carries a link to a computer that does not know its key yet.

mod asking;
#[cfg(feature = "browsers")]
pub mod browsers;
pub mod class;
mod control;
pub mod door;
pub mod introducer;
pub mod links;
mod lookup;
pub mod members;
#[cfg(feature = "sim")]
pub mod nat;
pub mod pacer;
pub mod plane;
pub mod quic;
pub mod reach;
pub mod relay;
#[cfg(feature = "http")]
pub mod served;
#[cfg(feature = "sim")]
pub mod sim;
mod traffic;
pub mod transport;
pub use traffic::{Traffic, TrafficKey, TrafficPage, TrafficRow};

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_runtime::Metrics;
use connections::{Connections, Held};
use finding::{Answer, Ask, Offered, Sought, Turned};

pub use abi::role::halo::{Lane, LaneId, UNNUMBERED};
pub use asking::{Asking, Unasked};
#[cfg(feature = "browsers")]
pub use browsers::{Browser, Offering, Unmet as BrowserUnmet};
pub use class::Class;
pub use door::Door;
use introducer::{Budget, Desk};
pub use introducer::{Carries, Introducer, Keep, KeepSpent, Spent};
pub use links::{Carried, Linked, Links, Old, Older, Path, Queues, Unintroduced, Unmet};
pub use lookup::{Located, Unfound};
pub use members::{Members, Seat, Seated};
pub use pacer::{Paced, Pacer};
pub use plane::{Datagrams, Inbound, Plane, Refusal, Streams, Taken, tells};
pub use quic::{Routes, Udp};
pub use reach::{Https, RELAY_ROUTE, Reach, Reached, SEEN_ROUTE};
pub use relay::Pipe;
#[cfg(feature = "http")]
pub use served::Relaying;
pub use transport::{Ends, Error, Medium, Transport};

const EGRESS_BURST: u64 = 256 << 10;

type StartPlane = fn(Arc<Arc<Links>>, Arc<Members>, Pacer) -> Plane<Arc<Links>>;

pub struct Config {
    pub egress_bytes_per_sec: Option<u64>,
    pub udp: Udp,
    pub door: Option<Door>,
    /// Every connection to this computer, this halo's links among them.
    pub connections: Arc<Connections>,
    pub queues: Queues,
    pub reach: Arc<dyn Reach>,
    pub admission: Option<Arc<dyn Admission>>,
    /// The table this halo starts with, or `None` where it is told later (`Plane::lanes`): until one
    /// is, it opens and takes no stream.
    pub lanes: Option<Vec<Lane>>,
}

/// Whom this node knows: asked of a key it keeps no link to, with the proof it gave if any, as a
/// coordinator introduces it and as it links in. Only a key let in is told where this node is.
pub trait Admission: Send + Sync {
    fn admits(
        &self,
        key: PublicKey,
        proof: Option<Vec<u8>>,
    ) -> futures::future::BoxFuture<'static, Verdict>;

    fn strangers(&self) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The host knows the key, so it is dialed wherever it says it is.
    Admitted,
    Refused,
    Unread,
}

/// Makes keys reachable as peers, for a binding that does not own the halo.
#[derive(Clone)]
pub struct Peering<T: Medium = Arc<Links>> {
    links: Arc<T>,
    members: Arc<Members>,
}

pub struct Peers<T: Medium = Arc<Links>> {
    holder: u64,
    links: Arc<T>,
    members: Arc<Members>,
}

impl<T: Medium> Peers<T> {
    pub fn peer(&self, peers: impl IntoIterator<Item = Seat>) {
        let changed = self.members.peer(self.holder, peers);
        self.links.peered(changed);
    }

    pub fn peer_at(&self, key: &PublicKey, at: Vec<String>) {
        let changed = self.members.peer_at(self.holder, key, at);
        self.links.peered(changed.into_iter().collect());
    }

    pub fn hold(
        &self,
        peers: impl IntoIterator<Item = Seat>,
        coordinators: impl IntoIterator<Item = Seat>,
    ) {
        let changed = self.members.hold(self.holder, peers, coordinators);
        self.links.seated(changed);
    }

    /// Until this holder is dropped, a key the admission does not know is let in all the same, and
    /// dialed only where a coordinator saw it.
    pub fn welcome_strangers(&self) {
        self.members.welcome_strangers(self.holder);
    }

    /// Whom this holder alone made reachable is so no more, as once it is dropped.
    pub fn let_go(&self) {
        let gone = self.members.let_go(self.holder);
        self.links.unpeered(gone);
    }
}

impl<T: Medium> Drop for Peers<T> {
    fn drop(&mut self) {
        self.let_go();
    }
}

impl Peering {
    pub fn peers(&self) -> Peers {
        Peers {
            holder: self.members.holder(),
            links: self.links.clone(),
            members: self.members.clone(),
        }
    }

    pub async fn hang_up(&self) {
        self.links.hang_up().await;
    }

    pub fn connected(&self) -> Vec<Linked> {
        self.links.connected()
    }

    pub fn links_ended(&self) -> u64 {
        self.links.links_ended()
    }

    pub fn links_broken(&self) -> u64 {
        self.links.links_broken()
    }

    pub fn link_changes(&self, key: &PublicKey) -> tokio::sync::watch::Receiver<()> {
        self.links.link_changes(key)
    }

    /// The addresses the network's own coordinators see this node at, which no other key may name.
    pub fn seen_by_coordinators(&self) -> Vec<IpAddr> {
        self.links.seen_by_coordinators()
    }

    /// Fires whenever `seen_by_coordinators` may answer another address.
    pub fn sighted(&self) -> tokio::sync::watch::Receiver<()> {
        self.links.sighted()
    }
}

/// Where this computer is reached: `inside` by the devices on a network of its own, `outside` by any.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Here {
    pub inside: Vec<SocketAddr>,
    pub outside: Vec<SocketAddr>,
}

pub struct Halo<T: Medium = Arc<Links>> {
    links: Arc<T>,
    members: Arc<Members>,
    plane: Plane<T>,
    peers: Peers<T>,
    me: PublicKey,
    membership: tokio::sync::watch::Sender<()>,
}

impl Halo {
    pub fn start<E: Metrics>(
        context: &E,
        identity: PrivateKey,
        config: Config,
    ) -> Result<Halo, quic::Error> {
        Halo::started(context, identity, config, Plane::new)
    }

    pub fn holding<E: Metrics>(
        context: &E,
        identity: PrivateKey,
        config: Config,
    ) -> Result<Halo, quic::Error> {
        Halo::started(context, identity, config, Plane::holding)
    }

    fn started<E: Metrics>(
        context: &E,
        identity: PrivateKey,
        config: Config,
        plane: StartPlane,
    ) -> Result<Halo, quic::Error> {
        let me = identity.public_key();
        let members = Arc::new(Members::default());
        let links = Arc::new(Links::start(
            context,
            identity,
            members.clone(),
            config.udp,
            config.door,
            config.queues,
            config.reach,
            config.admission,
            config.connections,
        )?);
        let pacer = match config.egress_bytes_per_sec {
            Some(rate) => Pacer::new(rate, EGRESS_BURST),
            None => Pacer::unlimited(),
        };
        let plane = plane(links.clone(), members.clone(), pacer);
        if let Some(lanes) = config.lanes {
            plane.lanes(lanes);
        }
        Ok(Halo::over(links, members, plane, me))
    }

    pub async fn hang_up(&self) {
        self.links.hang_up().await;
    }

    pub async fn stopped(self) {
        self.hang_up().await;
    }

    /// Where this computer is now, which only a key that is let in may learn.
    pub fn here(&self) -> Here {
        self.links.here()
    }

    pub fn coordinate(&self, coordinators: impl IntoIterator<Item = Seat>) {
        let changed = self.members.coordinate(coordinators);
        self.links.coordinated(changed);
    }

    pub fn prove(&self, key: &PublicKey, proof: Option<Vec<u8>>) {
        self.links.prove(key, proof);
    }

    /// Has each key this one is linked with ask again whom it is, as once an account holds it, and asks
    /// anew for each that turned it down.
    pub fn names_itself(&self) {
        self.links.names_itself();
    }

    /// What browsers offer this node from now on, as its introducers bring it: each to be met or
    /// refused by whoever takes it.
    #[cfg(feature = "browsers")]
    pub fn offers(&self) -> tokio::sync::mpsc::UnboundedReceiver<Offering> {
        self.links.offers()
    }

    /// Answers a browser, signed by this node's own key, and goes toward it. The answer says where this
    /// node is, so whoever asks has let the browser in.
    #[cfg(feature = "browsers")]
    pub async fn meets(
        &self,
        offering: Offering,
        identity: &PrivateKey,
    ) -> Result<Browser, BrowserUnmet> {
        offering.met(&self.links, identity).await
    }

    pub fn peering(&self) -> Peering {
        Peering {
            links: self.links.clone(),
            members: self.members.clone(),
        }
    }

    /// Every key this node holds an open link to now, members and halo clients alike.
    pub fn connected(&self) -> Vec<Linked> {
        self.links.connected()
    }

    pub async fn direct(&self, member: &PublicKey) {
        self.links.direct(member).await;
    }

    pub async fn sought(&self, key: &PublicKey) -> Result<(), Vec<(PublicKey, Unmet)>> {
        self.links.sought(key).await
    }

    pub async fn sought_directly(&self, key: &PublicKey) -> Result<(), Vec<(PublicKey, Unmet)>> {
        self.links.sought_directly(key).await
    }

    pub async fn strayed(&self, key: &PublicKey) {
        self.links.strayed(key).await;
    }

    pub fn path(&self, member: &PublicKey) -> Option<Path> {
        self.links.path(member)
    }

    pub fn round_trip(&self, member: &PublicKey) -> Option<Duration> {
        self.links.round_trip(member)
    }

    pub fn paths(&self, member: &PublicKey) -> Vec<Path> {
        self.links.paths(member)
    }

    pub fn outside(&self) -> tokio::sync::watch::Receiver<Vec<IpAddr>> {
        self.links.seen_outside()
    }

    #[cfg(feature = "sim")]
    pub fn standing(&self, key: &PublicKey) -> Option<SocketAddr> {
        self.links.standing(key)
    }

    #[cfg(feature = "sim")]
    pub fn reached_at(&self) -> tokio::sync::watch::Receiver<Vec<SocketAddr>> {
        self.links.reached_at()
    }

    pub async fn relayed(
        &self,
        pipe: Pipe,
        held: Held,
        from: Option<IpAddr>,
    ) -> Result<PublicKey, quic::Error> {
        self.links.relayed(pipe, held, from).await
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

    /// A stream to one of this node's coordinators, to ask it things over.
    pub async fn asking(&self, introducer: &PublicKey) -> Result<Asking, Unasked> {
        self.links.asking(introducer).await
    }

    /// Asks each of `introducers` at once for the network `sought` names, and answers with the first
    /// one whose card opens it, else with what became of the ask at each.
    pub async fn look_up(
        &self,
        introducers: &[PublicKey],
        sought: &Sought,
    ) -> Result<Located, Vec<(PublicKey, Unfound)>> {
        lookup::look_up(&self.links, introducers, sought).await
    }

    /// Links to a computer of `network` over the introducer it handed its card to
    /// ([`Links::introduced_by`]).
    pub async fn introduced_by(
        &self,
        introducer: &PublicKey,
        network: [u8; 32],
        computer: &PublicKey,
    ) -> Result<(), Unasked> {
        self.links
            .introduced_by(introducer, network, computer)
            .await
    }

    /// Brings what a browser offers to the computer of a network that was looked up, through the
    /// introducer that named it, and answers with what that computer says back to the browser.
    pub async fn brings(&self, to: &Located, offered: &Offered) -> Result<String, Unasked> {
        let mut asking = self.asking(&to.introducer).await?;
        let meet = Ask::Meet {
            network: to.known.card.founding.genesis(),
            computer: to.computer.as_ref().to_vec(),
            offered: offered.clone(),
        };
        match asking.ask(&meet).await? {
            Answer::Met(met) if met.is_by(&to.computer, &offered.offer) => Ok(met.answer),
            Answer::Met(_) => {
                let why = "its answer is not signed by the computer its network names";
                Err(Turned::Unmet(why.to_owned()).into())
            }
            Answer::Not(turned) => Err(turned.into()),
            _ => Err(Unasked::Older),
        }
    }

    pub async fn introduce(&self, at: &str) -> Result<PublicKey, Unintroduced> {
        self.links.key_at(at).await
    }

    pub async fn dial_self(&self, at: &str) -> Result<(), &'static str> {
        self.links.dial_self(at).await
    }
}

pub struct Coordinator {
    links: Arc<Links>,
    serving: tokio::task::JoinHandle<()>,
}

impl Drop for Coordinator {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

impl Coordinator {
    pub fn start<E: Metrics>(
        context: &E,
        identity: PrivateKey,
        udp: Udp,
        introducer: Introducer,
    ) -> Result<Coordinator, quic::Error> {
        let Introducer {
            registry,
            keep,
            carries,
            spent,
            keep_spent,
            older,
        } = introducer;
        let links = Links::coordinate(
            context,
            identity,
            udp,
            carries.at_once,
            Https::shared(),
            older,
        )?;
        let day = Budget::of(carries.bytes_a_day, spent, keep_spent);
        let desk = Desk::at(&links, registry, keep, carries, day);
        let serving = tokio::spawn(desk.serving(links.clone()));
        Ok(Coordinator { links, serving })
    }

    pub fn udp(&self) -> std::io::Result<SocketAddr> {
        self.links.udp()
    }

    pub fn connected(&self) -> Vec<Linked> {
        self.links.connected()
    }

    /// Closes its links and ends once each close is sent, so whoever held one links anew at once.
    pub async fn stopped(self) {
        self.links.hang_up().await;
    }

    pub fn endpoint_lost(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        self.links.endpoint_lost()
    }
}

impl<T: Medium> Halo<T> {
    fn over(links: Arc<T>, members: Arc<Members>, plane: Plane<T>, me: PublicKey) -> Halo<T> {
        let peers = Peers {
            holder: members.holder(),
            links: links.clone(),
            members: members.clone(),
        };
        Halo {
            links,
            members,
            plane,
            peers,
            me,
            membership: tokio::sync::watch::channel(()).0,
        }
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
        self.peers.peer(peers);
    }

    /// Peers `key` at each of the addresses `at`, tried all at once beside whatever is told of it, until
    /// others are given. Where coordinators introduce it, the dial there goes out before they do, as some
    /// carriers need, and [`Halo::sought`] waits on it only until one of them has told of `key`.
    pub fn peer_at(&self, key: &PublicKey, at: Vec<String>) {
        self.peers.peer_at(key, at);
    }

    /// Whether this node holds an open link to `key` now.
    pub fn holds_link(&self, key: &PublicKey) -> bool {
        self.links.holds_link(key)
    }

    pub async fn linked(&self, member: &PublicKey) {
        self.links.linked(member).await;
    }

    pub async fn unlinked(&self, key: &PublicKey) {
        self.links.unlinked(key).await;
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

    /// Every connection to this computer, its own links among them.
    pub fn connections(&self) -> &Arc<Connections> {
        self.links.connections()
    }

    pub fn members(&self) -> &Arc<Members> {
        &self.members
    }

    pub fn me(&self) -> &PublicKey {
        &self.me
    }

    pub fn plane(&self) -> &Plane<T> {
        &self.plane
    }
}
