//! The halo's place in the mesh: halo started on its key, the member and attached tunnels its
//! computer's programs reach the network through, the members it seats as the chain last named
//! them, and the relays it has known, kept in its book and proven against its light node.
pub(crate) mod book;
#[cfg(test)]
mod companion;
#[cfg(test)]
mod tests;
pub(crate) mod vouched;

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;

use abi::Roles;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use futures::{Stream, StreamExt};
use halo::{Class, Halo, Seat};
use node_client::wire::{Head, Pushed};
use node_client::{Client, roles_the_seating_reads, seating};
use tokio::sync::watch;

use crate::tunnel::{Tunnel, Way, ways};
use crate::{Error, LightNode, Reach, Reaching, Result};
use book::Book;

pub(crate) const TARGET: &str = "ducktape::halo";
const UNLINKED: &str = "the halo holds no link to any member of its network";

pub(crate) struct LocalRoute {
    pub(crate) key: PublicKey,
    pub(crate) address: String,
}

pub(crate) struct Mesh {
    pub(crate) halo: Halo,
    pub(crate) light: Option<Arc<LightNode>>,
    key: PrivateKey,
    book: Book,
    peers: Vec<String>,
    local: Option<LocalRoute>,
    dialing: watch::Sender<Vec<PublicKey>>,
    through: watch::Receiver<Option<PublicKey>>,
    linked: watch::Receiver<Vec<Way>>,
    chain: Option<Vec<halo::Lane>>,
    seated: Option<Vec<Seat>>,
    moving: Arc<watch::Sender<u64>>,
}

/// A halo node punches to every key a coordinator introduces, as it takes any key's direct link.
pub(crate) struct Introduced;

impl halo::Admission for Introduced {
    fn admits(
        &self,
        _key: PublicKey,
        _proof: Option<Vec<u8>>,
    ) -> futures::future::BoxFuture<'static, bool> {
        Box::pin(futures::future::ready(true))
    }

    fn strangers(&self) -> bool {
        true
    }
}

impl Mesh {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn join<E: commonware_runtime::Metrics>(
        context: &E,
        key: PrivateKey,
        book: Book,
        udp: std::net::UdpSocket,
        peers: Vec<String>,
        local: Option<LocalRoute>,
        chain_id: String,
        light: Option<Arc<LightNode>>,
        tunnels: [Tunnel; 2],
        moving: watch::Sender<u64>,
        reach: &Reaching,
    ) -> Result<Mesh> {
        let config = halo::Config {
            chain: chain_id,
            egress_bytes_per_sec: None,
            udp: udp.into(),
            queues: halo::Queues::default(),
            reach: halo::Https::shared(),
            admission: Some(Arc::new(Introduced)),
        };
        let halo = Halo::start(context, key.clone(), config)
            .map_err(|error| node_home::Error::Address(format!("--halo: {error}")))?;
        let (dialing, dial_order) = watch::channel(Vec::new());
        let (linking, linked) = watch::channel(Vec::new());
        let moving = Arc::new(moving);
        tokio::spawn(ways_linked(
            halo.peering(),
            dial_order,
            linking,
            moving.clone(),
        ));
        let [member, attached] = tunnels;
        let through = member.serve(halo.plane().clone(), linked.clone())?;
        attached.serve(halo.plane().clone(), linked.clone())?;
        let mut mesh = Mesh {
            halo,
            light,
            key,
            book,
            peers,
            local,
            dialing,
            through,
            linked,
            chain: None,
            seated: None,
            moving,
        };
        mesh.halo.coordinate(mesh.book.coordinators());
        if let Some(entry) = mesh.book.entry() {
            mesh.halo.prove(&entry.key, entry.proof);
        }
        let relay = match mesh.first_peer().await {
            Ok(relay) => relay,
            Err(unreached) => mesh.network_back(unreached, reach).await?,
        };
        mesh.halo.seat(mesh.seats());
        let lanes = joined_lanes(mesh.halo.told_lanes(&relay), mesh.book.lanes()).await?;
        mesh.book.keep_lanes(&lanes);
        mesh.halo.plane().lanes(lanes);
        mesh.dialing.send_replace(vec![relay]);
        Ok(mesh)
    }

    pub(crate) async fn keep(
        mut self,
        client: Client,
        mut heads: Option<watch::Receiver<Option<Head>>>,
    ) -> Result<()> {
        let mut failed_rounds: u64 = 0;
        loop {
            let way = way_of(&self.linked.borrow_and_update());
            let mut told = way.as_ref().map(|way| self.halo.told_lanes(way));
            self.serve();
            if let Some(heads) = heads.as_mut() {
                heads.borrow_and_update();
            }
            let Round {
                mut written,
                failed,
            } = self.round(&client).await;
            let next_head = match failed {
                None => {
                    if failed_rounds > 0 {
                        self.moving.send_modify(|moves| *moves += 1);
                    }
                    failed_rounds = 0;
                    None
                }
                Some(error) => {
                    failed_rounds += 1;
                    if failed_rounds.is_power_of_two() {
                        tracing::info!(
                            target: TARGET,
                            event = "halo_round_failed",
                            %error,
                            failed_rounds,
                            "the halo could not refresh its relays; it tries again on the next head it hears, once the chain writes what the round read, or once its way moves or tells new lanes"
                        );
                    }
                    heads.as_mut()
                }
            };
            next_round(&mut written, next_head, told.as_mut(), &mut self.linked).await;
        }
    }

    async fn round(&mut self, client: &Client) -> Round {
        let mut written = Written::new();
        let refreshed = self.refresh(client, &mut written).await;
        Round {
            written,
            failed: refreshed.err(),
        }
    }

    async fn refresh(&mut self, client: &Client, written: &mut Written) -> Result<()> {
        let status = client.status().await?;
        seating_written(client, &status.roles, written).await?;
        match seating(client, &self.key, &status).await {
            Ok(seating) => {
                if let Some(coordinators) = seating.coordinators {
                    self.book.keep_coordinators(&coordinators);
                    self.halo.coordinate(coordinators);
                }
                self.book.add(seating.seats.clone());
                self.seated = Some(seating.seats);
                self.chain = Some(seating.lanes);
            }
            Err(error) => {
                tracing::debug!(
                    target: TARGET,
                    event = "halo_seating_unread",
                    %error,
                    "the halo could not read the chain's members or lanes; it dials the relays it knows"
                );
            }
        };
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
        if let Some(relay) = self.through.borrow().clone() {
            self.book.served(&relay);
        }
        Ok(())
    }

    fn serve(&mut self) {
        let chain = self.chain.clone().or_else(|| self.book.lanes());
        let lanes = {
            let ways = self.linked.borrow();
            lanes_to_serve(
                &ways,
                |way| self.halo.told_lanes(way).borrow().clone(),
                chain,
            )
        };
        let Some(lanes) = lanes else {
            return;
        };
        self.book.keep_lanes(&lanes);
        self.halo.plane().lanes(lanes);
    }

    fn seats(&self) -> Vec<Seat> {
        seats_dialed(self.seated.as_deref(), &self.book, self.local.as_ref())
    }

    async fn proven_members(&self, seated: &[PublicKey]) -> Result<Option<Vec<Vec<u8>>>> {
        let Some(light) = &self.light else {
            return Ok(None);
        };
        let mut proven = light.trusted().map_err(Error::Setup)?.validators;
        let unproven: Vec<PublicKey> = seated
            .iter()
            .filter(|key| !proven.iter().any(|known| known.as_slice() == key.as_ref()))
            .cloned()
            .collect();
        match vouched::members(light, &unproven).await {
            Ok(members) => proven.extend(members),
            Err(why) => tracing::info!(
                target: TARGET,
                event = "halo_members_unproven",
                %why,
                "the halo relays through the validators it proved alone"
            ),
        }
        Ok(Some(proven))
    }

    pub(crate) fn ways(&self) -> watch::Receiver<Vec<Way>> {
        self.linked.clone()
    }

    async fn network_back(&self, unreached: Error, reach: &Reaching) -> Result<PublicKey> {
        let trusted = match &self.light {
            Some(light) => Some(light.trusted().map_err(Error::Setup)?.validators),
            None => None,
        };
        let seats = self.seats();
        let entry = self.book.entry().map(|entry| entry.key);
        let awaited = relays_awaited(&seats, trusted.as_deref(), entry.as_ref(), self.halo.me());
        let nothing_to_wait_for = awaited.is_empty();
        if nothing_to_wait_for {
            return Err(unreached);
        }
        tracing::info!(
            target: TARGET,
            event = "halo_network_away",
            why = %unreached,
            members = awaited.len(),
            "the halo reached none of its peers; it keeps links to the members its book trusts and goes on through the first that opens"
        );
        reach(Reach::Away(unreached.to_string()));
        self.halo.seat(seats);
        let halo = &self.halo;
        let linked = |member: PublicKey| async move { halo.linked(&member).await };
        let Some(relay) = first_linked(awaited, linked).await else {
            return Err(unreached);
        };
        tracing::info!(
            target: TARGET,
            event = "halo_network_back",
            %relay,
            "a link to a member the halo trusts opened; it goes on through it"
        );
        Ok(relay)
    }

    async fn first_peer(&mut self) -> Result<PublicKey> {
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
        if asked.is_empty() {
            return Err(Error::Setup(
                "no peer to reach the network through: give --peers or write peers in halo-node.toml"
                    .to_owned(),
            ));
        }
        let halo = &self.halo;
        let light = self.light.as_deref();
        let beside = self.local.as_ref().map(|route| &route.key);
        let mut introductions: futures::stream::FuturesUnordered<_> = asked
            .iter()
            .map(|peer| async move { (peer, introduced(halo, peer, light, beside).await) })
            .collect();
        let mut unreached = Vec::new();
        while let Some((peer, answered)) = introductions.next().await {
            match answered {
                Ok(key) => {
                    record_peer(&mut self.book, self.local.as_ref(), &key, peer);
                    return Ok(key);
                }
                Err(why) => unreached.push(format!("{peer}: {why}")),
            }
        }
        Err(Error::Setup(format!(
            "the halo reached none of its peers [{}]",
            unreached.join("; ")
        )))
    }
}

pub(crate) async fn reach_told(
    mut ways: watch::Receiver<Vec<Way>>,
    reach: Reaching,
) -> Result<()> {
    loop {
        if ways.wait_for(|ways| !ways.is_empty()).await.is_err() {
            return std::future::pending().await;
        }
        reach(Reach::Reached);
        if ways.wait_for(|ways| ways.is_empty()).await.is_err() {
            return std::future::pending().await;
        }
        reach(Reach::Away(UNLINKED.to_owned()));
    }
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

fn seats_dialed(seated: Option<&[Seat]>, book: &Book, local: Option<&LocalRoute>) -> Vec<Seat> {
    let named = seated.map_or_else(|| book.seats(), <[Seat]>::to_vec);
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

async fn introduced(
    halo: &Halo,
    peer: &str,
    light: Option<&LightNode>,
    beside: Option<&PublicKey>,
) -> std::result::Result<PublicKey, String> {
    let key = halo
        .introduce(peer)
        .await
        .map_err(|unintroduced| unintroduced.to_string())?;
    let this_computers_own = Some(&key) == beside;
    if this_computers_own {
        return Ok(key);
    }
    let Some(light) = light else {
        return Ok(key);
    };
    let trusted = light.trusted()?;
    let validator = trusted
        .validators
        .iter()
        .any(|validator| validator.as_slice() == key.as_ref());
    match validator {
        true => Ok(key),
        false => Err(format!(
            "its key {} is no validator its light node trusts",
            hex::encode(key.as_ref())
        )),
    }
}

fn relays_awaited(
    seats: &[Seat],
    trusted: Option<&[Vec<u8>]>,
    entry: Option<&PublicKey>,
    me: &PublicKey,
) -> Vec<PublicKey> {
    let is_trusted = |key: &PublicKey| match trusted {
        None => true,
        Some(validators) => {
            let validates = validators
                .iter()
                .any(|validator| validator.as_slice() == key.as_ref());
            validates | (Some(key) == entry)
        }
    };
    seats
        .iter()
        .map(|seat| seat.key.clone())
        .filter(|key| key != me)
        .filter(is_trusted)
        .collect()
}

async fn first_linked<F>(
    awaited: Vec<PublicKey>,
    linked: impl Fn(PublicKey) -> F,
) -> Option<PublicKey>
where
    F: std::future::Future<Output = ()>,
{
    let mut links: futures::stream::FuturesUnordered<_> = awaited
        .into_iter()
        .map(|member| {
            let link = linked(member.clone());
            async move {
                link.await;
                member
            }
        })
        .collect();
    links.next().await
}

async fn ways_linked(
    peering: halo::Peering,
    mut dialing: watch::Receiver<Vec<PublicKey>>,
    linking: watch::Sender<Vec<Way>>,
    moving: Arc<watch::Sender<u64>>,
) {
    loop {
        let members = dialing.borrow_and_update().clone();
        let mut changes: Vec<_> = members
            .iter()
            .map(|member| peering.link_changes(member))
            .collect();
        let linked = ways(&members, &peering.connected());
        let moved = linking.send_if_modified(|held| {
            let moved = *held != linked;
            if moved {
                *held = linked;
            }
            moved
        });
        if moved {
            moving.send_modify(|moves| *moves += 1);
        }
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

type Written = Vec<Writes>;

/// What a round read of the chain, and why it did not refresh the relays if it did not.
struct Round {
    written: Written,
    failed: Option<Error>,
}

async fn seating_written(client: &Client, roles: &Roles, written: &mut Written) -> Result<()> {
    let [validators, halo] = roles_the_seating_reads();
    for role in [abi::role::PROGRAMS, validators, halo] {
        written.push(writes(client, roles, role).await?);
    }
    Ok(())
}

async fn writes(client: &Client, roles: &Roles, role: &str) -> Result<Writes> {
    let Some(program) = roles.get(role) else {
        return Err(Error::Unrelayed(format!(
            "the network binds no program to the {role} role the seating reads"
        )));
    };
    let writes: Writes = Box::pin(client.written(program).await?);
    Ok(writes)
}

async fn next_round(
    written: &mut Written,
    next_head: Option<&mut watch::Receiver<Option<Head>>>,
    told: Option<&mut watch::Receiver<Option<HashMap<String, halo::LaneId>>>>,
    ways: &mut watch::Receiver<Vec<Way>>,
) {
    tokio::select! {
        () = chain_written(written) => {}
        () = changed(next_head) => {}
        () = changed(told) => {}
        () = changed(Some(ways)) => {}
    }
}

async fn chain_written(written: &mut Written) {
    let nothing_read = written.is_empty();
    if nothing_read {
        return std::future::pending().await;
    }
    let _ = futures::future::select_all(written.iter_mut().map(StreamExt::next)).await;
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
