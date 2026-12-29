//! The halo's place in the mesh: halo started on its key, the member and attached tunnels its
//! computer's programs reach the network through, the members it seats as the chain last named
//! them, and the relays it has known, kept in its book and proven against its light node.
pub(crate) mod book;
#[cfg(test)]
mod companion;
mod meeting;
#[cfg(test)]
mod tests;
pub(crate) mod vouched;
pub(crate) mod way_in;

use std::collections::{BTreeSet, HashMap};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use abi::{ProgramId, Roles};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use connections::Connections;
use futures::future::{BoxFuture, select_ok};
use futures::stream::FuturesUnordered;
use futures::{FutureExt as _, Stream, StreamExt};
use halo::{Class, Halo, Path, Seat};
use node_client::Client;
use node_client::wire::{Head, Pushed, Status, Whereabouts};
use seating::{Seated, laned, roles_the_seating_reads, seated};
use tokio::sync::{mpsc, watch};

use crate::admission::Known;
use crate::placed::untold;
use crate::tunnel::{CARRYING, Tunnel, Way, ways};
use crate::{Error, LightNode, Reach, Reaching, Registration, Result};
use book::Book;
use meeting::Members as _;
use way_in::{Passing, WayIn, Why};

pub(crate) const TARGET: &str = "ducktape::halo";

pub(crate) struct LocalRoute {
    pub(crate) key: PublicKey,
    pub(crate) address: String,
}

/// An address asked for its node's key, and what answered there.
type Introduction = (String, std::result::Result<PublicKey, String>);

pub(crate) struct Mesh {
    pub(crate) halo: Arc<Halo>,
    pub(crate) light: Option<Arc<LightNode>>,
    key: PrivateKey,
    book: Book,
    peers: Vec<String>,
    local: Option<LocalRoute>,
    carrying: std::path::PathBuf,
    dialing: watch::Sender<Vec<PublicKey>>,
    way_in: watch::Receiver<WayIn>,
    linked: watch::Receiver<Vec<Way>>,
    chain: Option<Vec<halo::Lane>>,
    seated: Option<Seated>,
    vouched: Vec<Vec<u8>>,
    moving: Arc<watch::Sender<u64>>,
    introducing: FuturesUnordered<BoxFuture<'static, Introduction>>,
}

impl Mesh {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn join<E: commonware_runtime::Metrics>(
        context: &E,
        key: PrivateKey,
        client: Client,
        book: Book,
        udp: halo::Udp,
        door: Option<halo::Door>,
        peers: Vec<String>,
        local: Option<LocalRoute>,
        light: Option<Arc<LightNode>>,
        tunnels: [Tunnel; 2],
        moving: watch::Sender<u64>,
        reach: &Reaching,
        connections: Arc<Connections>,
    ) -> Result<Mesh> {
        let config = halo::Config {
            egress_bytes_per_sec: None,
            udp,
            door,
            queues: halo::Queues::default(),
            reach: halo::Https::shared(),
            admission: Some(Arc::new(Known::to(client, key.clone()))),
            connections,
            lanes: None,
        };
        let halo = Halo::start(context, key.clone(), config)
            .map_err(|error| node_home::Error::Address(format!("--halo: {error}")))?;
        let halo = Arc::new(halo);
        let (dialing, dial_order) = watch::channel(Vec::new());
        let (linking, linked) = watch::channel(Vec::new());
        let (choosing, way_in) = watch::channel(WayIn::Asking);
        let (refused, refusals) = mpsc::unbounded_channel();
        let moving = Arc::new(moving);
        tokio::spawn(ways_linked(halo.peering(), dial_order, linking));
        let plane = halo.plane().clone();
        let heads = move |member| way_in::heads_of(plane.clone(), member);
        let trusting = light.clone();
        let trusted_height = move || {
            let light = trusting.as_ref();
            light.map_or(0, |light| light.first_of_the_trusted_epoch())
        };
        tokio::spawn(way_in::chosen(
            linked.clone(),
            refusals,
            heads,
            trusted_height,
            choosing,
            moving.clone(),
        ));
        let passing = Passing::to(way_in.clone(), refused);
        let [member, attached] = tunnels;
        let carrying = member.path().with_file_name(CARRYING);
        member.serve(halo.plane().clone(), passing.clone())?;
        attached.serve(halo.plane().clone(), passing)?;
        let mut mesh = Mesh {
            halo,
            light,
            key,
            book,
            peers,
            local,
            carrying,
            dialing,
            way_in,
            linked,
            chain: None,
            seated: None,
            vouched: Vec::new(),
            moving,
            introducing: FuturesUnordered::new(),
        };
        mesh.halo.coordinate(mesh.book.coordinators());
        if let Some(entry) = mesh.book.entry() {
            mesh.halo.prove(&entry.key, entry.proof);
        }
        for (member, at) in mesh.book.kept_at() {
            mesh.halo.peer_at(&member, at);
        }
        let relay = match mesh.first_peer().await {
            Ok(relay) => relay,
            Err(unreached) => {
                reach(Reach::Away(unreached.to_string()));
                meeting::met(&mut mesh, unreached).await?
            }
        };
        mesh.halo.seat(mesh.seats());
        let mut dialed = relay_first(relay, mesh.relays_known()?);
        let lanes = mesh.first_lanes(&mut dialed).await?;
        mesh.book.keep_lanes(&lanes);
        mesh.halo.plane().lanes(lanes);
        mesh.dialing.send_replace(dialed);
        Ok(mesh)
    }

    async fn first_lanes(&mut self, dialed: &mut Vec<PublicKey>) -> Result<Vec<halo::Lane>> {
        loop {
            let kept = self.book.lanes();
            let told = |relay| joined_lanes(self.halo.told_lanes(relay), kept.clone()).boxed();
            let telling: Vec<_> = dialed.iter().map(told).collect();
            tokio::select! {
                first = select_ok(telling) => return first.map(|(lanes, _)| lanes),
                Some(introduction) = self.introducing.next() => {
                    also_dialed(dialed, self.introduced(introduction));
                }
            }
        }
    }

    pub(crate) async fn keep(
        mut self,
        client: Client,
        mut heads: Option<watch::Receiver<Option<Head>>>,
        mut registration: watch::Receiver<Registration>,
    ) -> Result<()> {
        let mut failed_rounds: u64 = 0;
        let mut following = Following::nothing();
        let mut introducing = std::mem::take(&mut self.introducing);
        let naming = named_once_claimed(self.halo.clone(), registration.clone());
        tokio::pin!(naming);
        loop {
            tokio::select! {
                () = &mut naming => {}
                () = self.round(
                    &client,
                    &mut heads,
                    &mut registration,
                    &mut following,
                    &mut failed_rounds,
                ) => {}
                Some(introduction) = introducing.next() => {
                    let introduced = self.introduced(introduction);
                    self.dialing.send_if_modified(|dialed| also_dialed(dialed, introduced));
                }
            }
        }
    }

    async fn round(
        &mut self,
        client: &Client,
        heads: &mut Option<watch::Receiver<Option<Head>>>,
        registration: &mut watch::Receiver<Registration>,
        following: &mut Following,
        failed_rounds: &mut u64,
    ) {
        let way_in = self.way_in.borrow_and_update().through().cloned();
        self.linked.borrow_and_update();
        let telling = way_of(&self.telling_lanes());
        let mut told = telling.as_ref().map(|way| self.halo.told_lanes(way));
        self.serve();
        if let Some(heads) = heads.as_mut() {
            heads.borrow_and_update();
        }
        let retry = match self.refresh(client, following).await {
            Ok(()) => {
                if *failed_rounds > 0 {
                    self.moving.send_modify(|moves| *moves += 1);
                }
                *failed_rounds = 0;
                None
            }
            Err(error) => {
                *failed_rounds += 1;
                if failed_rounds.is_power_of_two() {
                    tracing::info!(
                        target: TARGET,
                        event = "halo_round_failed",
                        %error,
                        failed_rounds = *failed_rounds,
                        "the halo could not refresh its relays; it tries again on the next head it hears, or once this computer is claimed where the network refused it, once the chain writes what the round read, or once its way moves or tells new lanes"
                    );
                }
                Some(Retry::after(&error, *registration.borrow()))
            }
        };
        let retried = retried(retry, heads.as_mut(), registration);
        tokio::select! {
            () = next_round(following, retried, told.as_mut(), &mut self.linked) => {}
            () = way_moved(&mut self.way_in, way_in.as_ref()) => {}
        }
    }

    async fn refresh(&mut self, client: &Client, following: &mut Following) -> Result<()> {
        let mut followed = Ok(());
        if following.has_unread() {
            let status = client.status().await?;
            followed = following.follow(client, &status.roles).await;
            self.read(client, &status, following).await;
        }
        let seats = self.seats();
        let seated: Vec<PublicKey> = seats.iter().map(|seat| seat.key.clone()).collect();
        let proven = self.proven_members(&seated).await?;
        let relays: Vec<PublicKey> = seated
            .into_iter()
            .filter(|key| vouched::relayable(proven.as_deref(), &[], key))
            .collect();
        self.halo.seat(seats);
        self.serve();
        let order: Vec<PublicKey> = self
            .book
            .by_last_served()
            .into_iter()
            .filter(|key| key != self.halo.me())
            .filter(|key| relays.contains(key))
            .collect();
        if order.is_empty() {
            return Err(Error::Unrelayed("the halo knows no relay it trusts".into()));
        }
        self.dialing.send_replace(order);
        let through = self.way_in.borrow().through().cloned();
        if let Some(way) = through {
            self.book.served(&way.member);
        }
        followed
    }

    async fn read(&mut self, client: &Client, status: &Status, following: &mut Following) {
        for part in following.unread() {
            let read = match part {
                Part::Members => self.read_members(client, status).await,
                Part::Lanes => self.read_lanes(client, status).await,
            };
            match read {
                Ok(()) => following.took(part),
                Err(error) => tracing::debug!(
                    target: TARGET,
                    event = "halo_seating_unread",
                    ?part,
                    %error,
                    "the halo could not read the chain's members or lanes; it dials the relays it knows"
                ),
            }
        }
    }

    async fn read_members(&mut self, client: &Client, status: &Status) -> node_client::Result<()> {
        let seated = seated(client, &self.key, status).await?;
        let seats = &seated.seats;
        self.vouched
            .retain(|key| seats.iter().any(|seat| seat.key.as_ref() == key.as_slice()));
        self.book.add(seats.clone());
        self.seated = Some(seated);
        Ok(())
    }

    async fn read_lanes(&mut self, client: &Client, status: &Status) -> node_client::Result<()> {
        let laned = laned(client, &self.key, status).await?;
        self.chain = Some(laned.lanes);
        let Some(coordinators) = laned.coordinators else {
            return Ok(());
        };
        self.book.keep_coordinators(&coordinators);
        let lists_none = coordinators.is_empty();
        self.halo.coordinate(coordinators);
        match lists_none {
            true => self.read_whereabouts(client).await,
            false => self.forget_whereabouts(),
        }
        Ok(())
    }

    /// Keeps where the member that answers is, for the starts at which no coordinator says so.
    async fn read_whereabouts(&mut self, client: &Client) {
        let told = match client.whereabouts().await {
            Ok(told) => told,
            Err(error) => {
                tracing::debug!(
                    target: TARGET,
                    event = "halo_whereabouts_unread",
                    %error,
                    "a member did not say where it is; the halo keeps what it knew"
                );
                None
            }
        };
        let Some((member, at)) = told.and_then(whereabouts) else {
            return;
        };
        if self.is_on_this_host(&member) {
            return;
        }
        self.halo.peer_at(&member, at.clone());
        self.book.keep_at(&member, at);
    }

    fn forget_whereabouts(&mut self) {
        for member in self.book.forget_at() {
            self.halo.peer_at(&member, Vec::new());
        }
    }

    fn is_on_this_host(&self, member: &PublicKey) -> bool {
        let is_its_own = self
            .local
            .as_ref()
            .is_some_and(|route| route.key == *member);
        is_its_own || self.book.on_this_host().contains_key(member)
    }

    fn serve(&mut self) {
        let chain = self.chain.clone().or_else(|| self.book.lanes());
        let lanes = lanes_to_serve(
            &self.telling_lanes(),
            |way| self.halo.told_lanes(way).borrow().clone(),
            chain,
        );
        let Some(lanes) = lanes else {
            return;
        };
        self.book.keep_lanes(&lanes);
        self.halo.plane().lanes(lanes);
    }

    fn telling_lanes(&self) -> Vec<Way> {
        let through = self.way_in.borrow().through().cloned();
        let linked = self.linked.borrow().clone();
        through.into_iter().chain(linked).collect()
    }

    fn seats(&self) -> Vec<Seat> {
        seats_dialed(self.seated.as_ref(), &self.book, self.local.as_ref())
    }

    async fn proven_members(&mut self, seated: &[PublicKey]) -> Result<Option<Vec<Vec<u8>>>> {
        let Some(light) = &self.light else {
            return Ok(None);
        };
        let trusted = light.trusted().map_err(Error::Setup)?.validators;
        let known = |key: &PublicKey| {
            let is_key = |proven: &Vec<u8>| proven.as_slice() == key.as_ref();
            trusted.iter().any(is_key) || self.vouched.iter().any(is_key)
        };
        let unproven: Vec<PublicKey> = seated.iter().filter(|key| !known(key)).cloned().collect();
        match vouched::members(light, &unproven).await {
            Ok(members) => self.vouched.extend(members),
            Err(why) => tracing::info!(
                target: TARGET,
                event = "halo_members_unproven",
                %why,
                "the halo relays through the validators it proved alone"
            ),
        }
        Ok(Some([trusted, self.vouched.clone()].concat()))
    }

    /// Each member the halo dials and holds a link to, and since when.
    pub(crate) fn ways(&self) -> watch::Receiver<Vec<Way>> {
        self.linked.clone()
    }

    pub(crate) fn way_in(&self) -> watch::Receiver<WayIn> {
        self.way_in.clone()
    }

    pub(crate) fn path_in(&self) -> impl Fn() -> Option<Path> + Send + Sync + use<> {
        let (way_in, halo) = (self.way_in(), self.halo.clone());
        move || {
            let member = way_in.borrow().through()?.member.clone();
            halo.path(&member)
        }
    }

    pub(crate) fn round_trip_in(&self) -> impl Fn() -> Option<Duration> + Send + Sync + use<> {
        let (way_in, halo) = (self.way_in(), self.halo.clone());
        move || {
            let member = way_in.borrow().through()?.member.clone();
            halo.round_trip(&member)
        }
    }

    fn relays_known(&self) -> Result<Vec<PublicKey>> {
        let relays = self.relays()?;
        let known = self.known().into_iter().map(|seat| seat.key);
        Ok(known.filter(|key| relays.takes(key)).collect())
    }

    fn introductions(&self) -> FuturesUnordered<BoxFuture<'static, Introduction>> {
        let seats = self.seats();
        let kept = self.book.by_last_served().into_iter().filter_map(|key| {
            let seat = seats.iter().find(|seat| seat.key == key)?;
            seat.halo.clone().or_else(|| seat.https.clone())
        });
        let mut asked: Vec<String> = Vec::new();
        let local = self.local.iter().map(|route| route.address.clone());
        for at in local.chain(kept).chain(self.peers.iter().cloned()) {
            if !asked.contains(&at) {
                asked.push(at);
            }
        }
        let introducing = |peer: String| {
            let halo = self.halo.clone();
            async move {
                let answered = halo.introduce(&peer).await;
                (peer, answered.map_err(|why| why.to_string()))
            }
            .boxed()
        };
        asked.into_iter().map(introducing).collect()
    }

    fn relay_at(
        &mut self,
        (peer, answered): Introduction,
    ) -> std::result::Result<PublicKey, String> {
        let key = answered.map_err(|why| format!("{peer}: {why}"))?;
        record_peer(&mut self.book, self.local.as_ref(), &key, &peer);
        let relays = self.relays().map_err(|why| why.to_string())?;
        match relays.takes(&key) {
            true => Ok(key),
            false => Err(format!(
                "{peer}: its key {} is no validator its light node trusts",
                hex::encode(key.as_ref())
            )),
        }
    }

    fn introduced(&mut self, introduction: Introduction) -> Option<PublicKey> {
        let relay = self.relay_at(introduction);
        self.halo.seat(self.seats());
        relay
            .inspect_err(|why| {
                tracing::debug!(
                    target: TARGET,
                    event = "halo_peer_unmet",
                    %why,
                    "an address the halo asked at its start answered with no key it trusts, or did not answer"
                );
            })
            .ok()
    }

    async fn first_peer(&mut self) -> Result<PublicKey> {
        self.introducing = self.introductions();
        if self.introducing.is_empty() {
            return Err(Error::Setup(
                "no peer to reach the network through: give --peers or write peers in halo-node.toml"
                    .to_owned(),
            ));
        }
        let mut unreached = Vec::new();
        while let Some(introduction) = self.introducing.next().await {
            match self.relay_at(introduction) {
                Ok(relay) => return Ok(relay),
                Err(why) => unreached.push(why),
            }
        }
        Err(Error::Setup(format!(
            "the halo reached none of its peers [{}]",
            unreached.join("; ")
        )))
    }
}

pub(crate) async fn reach_told(mut way_in: watch::Receiver<WayIn>, reach: Reaching) -> Result<()> {
    let mut said = Reach::Away(Why::Unlinked.to_string());
    loop {
        let now = reach_of(&way_in.borrow_and_update());
        if let Some(now) = now.filter(|now| *now != said) {
            said = now.clone();
            reach(now);
        }
        if way_in.changed().await.is_err() {
            return std::future::pending().await;
        }
    }
}

fn reach_of(way_in: &WayIn) -> Option<Reach> {
    match way_in {
        WayIn::Through(_) => Some(Reach::Reached),
        WayIn::Asking => None,
        WayIn::Away(why) => Some(Reach::Away(why.to_string())),
    }
}

fn whereabouts(told: Whereabouts) -> Option<(PublicKey, Vec<String>)> {
    let member = PublicKey::decode(Copying(told.computer.as_slice())).ok()?;
    Some((member, [told.inside, told.outside].concat()))
}

fn record_peer(book: &mut Book, local: Option<&LocalRoute>, key: &PublicKey, peer: &str) {
    let mut seat = seat_answered_at(key.clone(), peer);
    let private = local.is_some_and(|route| route.address == peer);
    if private {
        seat.halo = None;
    }
    book.add([seat]);
    let learned_loopback = !private && is_loopback(peer);
    if learned_loopback {
        book.answered_on_this_host(key, peer);
    }
}

fn seats_dialed(seated: Option<&Seated>, book: &Book, local: Option<&LocalRoute>) -> Vec<Seat> {
    let named = match seated {
        None => book.seats(),
        Some(told) if told.keys_alone => book.known_of(&told.seats),
        Some(told) => told.seats.clone(),
    };
    let mut routes = book.on_this_host();
    if let Some(route) = local {
        routes.insert(route.key.clone(), route.address.clone());
    }
    seats_dialed_from_this_host(named, &routes)
}

fn seats_dialed_from_this_host(
    seats: Vec<Seat>,
    on_this_host: &HashMap<PublicKey, String>,
) -> Vec<Seat> {
    seats
        .into_iter()
        .map(|seat| match on_this_host.get(&seat.key) {
            Some(at) => Seat {
                halo: Some(at.clone()),
                ..seat
            },
            None => seat,
        })
        .collect()
}

fn seat_answered_at(key: PublicKey, peer: &str) -> Seat {
    let seat = seat_at(key, peer, true);
    if is_loopback(peer) {
        return Seat { halo: None, ..seat };
    }
    seat
}

pub(crate) fn seat_at(key: PublicKey, at: &str, validator: bool) -> Seat {
    let web = at.starts_with("wss://") || at.starts_with("ws://");
    Seat {
        key,
        halo: (!web).then(|| at.to_owned()),
        https: web.then(|| at.to_owned()),
        validator,
    }
}

fn is_loopback(peer: &str) -> bool {
    peer.parse::<std::net::SocketAddr>()
        .is_ok_and(|at| at.ip().is_loopback())
}

fn relay_first(relay: PublicKey, trusted: Vec<PublicKey>) -> Vec<PublicKey> {
    let mut order = trusted;
    order.retain(|key| *key != relay);
    order.insert(0, relay);
    order
}

fn also_dialed(dialed: &mut Vec<PublicKey>, relay: Option<PublicKey>) -> bool {
    let Some(undialed) = relay.filter(|key| !dialed.contains(key)) else {
        return false;
    };
    dialed.push(undialed);
    true
}

pub(crate) async fn ways_linked(
    peering: halo::Peering,
    mut dialing: watch::Receiver<Vec<PublicKey>>,
    linking: watch::Sender<Vec<Way>>,
) {
    loop {
        let members = dialing.borrow_and_update().clone();
        let mut changes: Vec<_> = members
            .iter()
            .map(|member| peering.link_changes(member))
            .collect();
        let linked = ways(&members, &peering.connected());
        linking.send_if_modified(|held| {
            let moved = *held != linked;
            if moved {
                *held = linked;
            }
            moved
        });
        let relinked = async {
            match changes.is_empty() {
                true => std::future::pending::<()>().await,
                false => {
                    let changed = changes.iter_mut().map(|change| Box::pin(change.changed()));
                    let _ = futures::future::select_all(changed).await;
                }
            }
        };
        tokio::select! {
            () = relinked => {}
            moved = dialing.changed() => {
                if moved.is_err() {
                    return;
                }
            }
        }
    }
}

type Writes = Pin<Box<dyn Stream<Item = node_client::Result<Pushed>> + Send>>;

/// What the seating is made of, each part held by one program and read again when it writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    /// Who is a member, from the validators program.
    Members,
    /// The lanes and coordinators, from the halo program.
    Lanes,
}

/// What a followed program's write leaves to be read again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wrote {
    /// Which programs are bound to the roles, from the node's status.
    Roles,
    /// One part of the seating.
    Part(Part),
}

/// The programs the seating comes from, followed between rounds, and what each wrote since read.
struct Following {
    bound: Vec<ProgramId>,
    written: Vec<(Wrote, Writes)>,
    unread_roles: bool,
    unread: BTreeSet<Part>,
}

impl Following {
    fn nothing() -> Following {
        Following {
            bound: Vec::new(),
            written: Vec::new(),
            unread_roles: true,
            unread: BTreeSet::from([Part::Members, Part::Lanes]),
        }
    }

    fn has_unread(&self) -> bool {
        self.unread_roles || !self.unread.is_empty()
    }

    fn unread(&self) -> Vec<Part> {
        self.unread.iter().copied().collect()
    }

    fn took(&mut self, part: Part) {
        self.unread.remove(&part);
    }

    async fn follow(&mut self, client: &Client, roles: &Roles) -> Result<()> {
        let [validators, halo] = roles_the_seating_reads();
        let sources = [
            (Wrote::Roles, abi::role::PROGRAMS),
            (Wrote::Part(Part::Members), validators),
            (Wrote::Part(Part::Lanes), halo),
        ];
        let bound = sources
            .iter()
            .map(|(_, role)| bound_to(roles, role))
            .collect::<Result<Vec<ProgramId>>>()?;
        if bound != self.bound {
            *self = Following::nothing();
            let mut written = Vec::with_capacity(sources.len());
            for ((wrote, _), program) in sources.iter().zip(&bound) {
                written.push((*wrote, writes(client, program).await?));
            }
            self.written = written;
            self.bound = bound;
        }
        self.unread_roles = false;
        Ok(())
    }

    async fn wrote(&mut self) {
        if self.written.is_empty() {
            return std::future::pending().await;
        }
        let nexts = self.written.iter_mut().map(|(wrote, writes)| {
            let wrote = *wrote;
            writes.next().map(move |change| (wrote, change)).boxed()
        });
        let ((wrote, change), _, _) = futures::future::select_all(nexts).await;
        self.heard(wrote, change);
        self.drain();
    }

    fn drain(&mut self) {
        let mut ready = Vec::new();
        for (wrote, writes) in &mut self.written {
            while let Some(change) = writes.next().now_or_never() {
                let ended = !matches!(change, Some(Ok(_)));
                ready.push((*wrote, change));
                if ended {
                    break;
                }
            }
        }
        for (wrote, change) in ready {
            self.heard(wrote, change);
        }
    }

    fn heard(&mut self, wrote: Wrote, change: Option<node_client::Result<Pushed>>) {
        match (change, wrote) {
            (Some(Ok(_)), Wrote::Roles) => self.unread_roles = true,
            (Some(Ok(_)), Wrote::Part(part)) => {
                self.unread.insert(part);
            }
            (Some(Err(_)) | None, _) => *self = Following::nothing(),
        }
    }
}

fn bound_to(roles: &Roles, role: &str) -> Result<ProgramId> {
    roles.get(role).cloned().ok_or_else(|| {
        Error::Unrelayed(format!(
            "the network binds no program to the {role} role the seating reads"
        ))
    })
}

async fn writes(client: &Client, program: &str) -> Result<Writes> {
    let writes: Writes = Box::pin(client.written(program).await?);
    Ok(writes)
}

/// What a failed round waits for before it is tried again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Retry {
    NextHead,
    /// The network refused this computer, as one that answers its own alone does until it is claimed.
    Claim,
}

impl Retry {
    fn after(error: &Error, registration: Registration) -> Retry {
        let refused = matches!(error, Error::Client(error) if untold(error));
        let unclaimed = refused && registration != Registration::Held;
        match unclaimed {
            true => Retry::Claim,
            false => Retry::NextHead,
        }
    }
}

async fn retried(
    retry: Option<Retry>,
    heads: Option<&mut watch::Receiver<Option<Head>>>,
    registration: &mut watch::Receiver<Registration>,
) {
    let held = |now: &Registration| *now == Registration::Held;
    let claimed = match retry {
        Some(Retry::NextHead) => return changed(heads).await,
        Some(Retry::Claim) => registration.wait_for(held).await.is_ok(),
        None => false,
    };
    if !claimed {
        std::future::pending::<()>().await;
    }
}

/// Has the keys this halo is linked with ask again whom it is once an account holds its key, for
/// what they answered before that was that nobody does. It never ends.
async fn named_once_claimed(halo: Arc<Halo>, mut registration: watch::Receiver<Registration>) {
    let held = |now: &Registration| *now == Registration::Held;
    let claimed = registration.wait_for(held).await.is_ok();
    if claimed {
        halo.names_itself();
    }
    std::future::pending().await
}

async fn next_round(
    following: &mut Following,
    retried: impl Future<Output = ()>,
    told: Option<&mut watch::Receiver<Option<HashMap<String, halo::LaneId>>>>,
    ways: &mut watch::Receiver<Vec<Way>>,
) {
    tokio::select! {
        () = following.wrote() => {}
        () = retried => {}
        () = changed(told) => {}
        () = changed(Some(ways)) => {}
    }
}

async fn way_moved(way_in: &mut watch::Receiver<WayIn>, from: Option<&Way>) {
    let goes_through_another =
        |now: &WayIn| now.through().is_some_and(|through| Some(through) != from);
    let unsent = way_in.wait_for(goes_through_another).await.is_err();
    if unsent {
        std::future::pending::<()>().await;
    }
}

async fn changed<T>(watched: Option<&mut watch::Receiver<T>>) {
    let Some(watched) = watched else {
        return std::future::pending().await;
    };
    let unsent = watched.changed().await.is_err();
    if unsent {
        std::future::pending::<()>().await;
    }
}

fn way_of(ways: &[Way]) -> Option<PublicKey> {
    ways.first().map(|way| way.member.clone())
}

fn lanes_to_serve(
    ways: &[Way],
    told_by: impl Fn(&PublicKey) -> Option<HashMap<String, halo::LaneId>>,
    chain: Option<Vec<halo::Lane>>,
) -> Option<Vec<halo::Lane>> {
    let told = way_of(ways).and_then(|way| told_by(&way));
    match (told, chain) {
        (Some(told), chain) => Some(serving(&told, chain.as_deref())),
        (None, chain) => chain,
    }
}

pub(crate) async fn joined_lanes(
    mut told: watch::Receiver<Option<HashMap<String, halo::LaneId>>>,
    kept: Option<Vec<halo::Lane>>,
) -> Result<Vec<halo::Lane>> {
    let heard = told.borrow_and_update().clone();
    match (heard, kept) {
        (Some(told), kept) => Ok(serving(&told, kept.as_deref())),
        (None, Some(kept)) => Ok(kept),
        (None, None) => {
            let telling = told.wait_for(Option::is_some).await.map_err(|_| {
                Error::Unrelayed("the relay was let go before it told its lanes".into())
            })?;
            let told: HashMap<String, halo::LaneId> = telling
                .iter()
                .flatten()
                .map(|(name, id)| (name.clone(), *id))
                .collect();
            Ok(serving(&told, None))
        }
    }
}

fn lanes_of(told: &HashMap<String, halo::LaneId>) -> Vec<halo::Lane> {
    let mut lanes: Vec<halo::Lane> = told
        .iter()
        .map(|(name, id)| halo::Lane {
            name: name.clone(),
            id: *id,
            cap: abi::role::halo::Class::Member,
            enabled: true,
            pinned: false,
            since: 0,
        })
        .collect();
    lanes.sort_by(|one, other| one.name.cmp(&other.name));
    lanes
}

fn serving(told: &HashMap<String, halo::LaneId>, chain: Option<&[halo::Lane]>) -> Vec<halo::Lane> {
    let chain = chain.unwrap_or_default();
    let tells: HashMap<String, halo::LaneId> = halo::tells(chain).into_iter().collect();
    if *told == tells {
        return chain.to_vec();
    }
    let mut lanes = lanes_of(told);
    let some_go_by_name = told.values().any(|id| *id == halo::UNNUMBERED);
    if some_go_by_name {
        let by_name = chain.iter().filter(|lane| lane.id == halo::UNNUMBERED);
        let untold = by_name.filter(|lane| !told.contains_key(&lane.name));
        lanes.extend(untold.cloned());
    }
    lanes
}

pub(crate) fn tunnels(dir: &std::path::Path) -> Result<[Tunnel; 2]> {
    let member = Tunnel::bind(&dir.join(crate::tunnel::MEMBER), Class::Member)?;
    let attached = Tunnel::bind(&dir.join(crate::tunnel::ATTACHED), Class::Client)?;
    Ok([member, attached])
}
