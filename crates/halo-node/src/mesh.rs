//! The halo's place in the mesh: halo started on its key, the member and attached tunnels its
//! computer's programs reach the network through, and the relays it dials, kept in its book and
//! proven against its light node.
pub(crate) mod book;
#[cfg(test)]
mod tests;
pub(crate) mod vouched;

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;

use abi::Roles;
use abi::chain::RECENT;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use futures::{Stream, StreamExt};
use halo::{Class, Halo, Seat};
use halo_lane::LANE as HALO_LANE;
use node_client::wire::Change;
use node_client::{Client, roles_the_seating_reads, seating};
use tokio::sync::watch;

use crate::tunnel::Tunnel;
use crate::{Error, LightNode, Result};
use book::Book;

pub(crate) const TARGET: &str = "ducktape::halo";

pub(crate) struct Mesh {
    pub(crate) halo: Halo,
    pub(crate) light: Option<Arc<LightNode>>,
    key: PrivateKey,
    book: Book,
    peers: Vec<String>,
    dialing: watch::Sender<Vec<PublicKey>>,
    through: watch::Receiver<Option<PublicKey>>,
    chain: Option<Vec<halo::Lane>>,
}

impl Mesh {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn join<E: commonware_runtime::Metrics>(
        context: &E,
        key: PrivateKey,
        book: Book,
        udp: std::net::UdpSocket,
        peers: Vec<String>,
        chain_id: String,
        light: Option<Arc<LightNode>>,
        tunnels: [Tunnel; 2],
    ) -> Result<Mesh> {
        let config = halo::Config {
            chain: chain_id,
            egress_bytes_per_sec: None,
            udp: udp.into(),
            queues: halo::Queues::default(),
            reach: halo::Https::shared(),
        };
        let halo = Halo::start(context, key.clone(), config)
            .map_err(|error| node_home::Error::Address(format!("--halo: {error}")))?;
        let streams = Arc::new(halo.plane().streams(HALO_LANE, 0)?);
        let (dialing, dial_order) = watch::channel(Vec::new());
        let (back, way_back) = watch::channel(0);
        tokio::spawn(ways_back(halo.peering(), dial_order.clone(), back));
        let [member, attached] = tunnels;
        let through = member.serve(streams.clone(), dial_order.clone(), way_back.clone())?;
        attached.serve(streams, dial_order, way_back)?;
        let mut mesh = Mesh {
            halo,
            light,
            key,
            book,
            peers,
            dialing,
            through,
            chain: None,
        };
        let relay = match mesh.first_peer().await {
            Ok(relay) => relay,
            Err(unreached) => mesh.network_back(unreached).await?,
        };
        mesh.halo.seat(mesh.seats());
        let lanes = match (told_lanes(&mesh.halo, &relay).await, mesh.book.lanes()) {
            (Ok(told), kept) => serving(&told, kept.as_deref()),
            (Err(_), Some(kept)) => kept,
            (Err(error), None) => return Err(error),
        };
        mesh.book.keep_lanes(&lanes);
        mesh.halo.plane().lanes(lanes);
        mesh.dialing.send_replace(vec![relay]);
        Ok(mesh)
    }

    pub(crate) async fn keep(mut self, client: Client) -> Result<()> {
        let mut failed_rounds: u64 = 0;
        loop {
            let relay = self.through.borrow().clone();
            let mut linked = relay.as_ref().map(|relay| self.halo.link_changes(relay));
            let mut told = relay.as_ref().map(|relay| self.halo.told_lanes(relay));
            let mut written = match self.round(&client).await {
                Ok(Round::Seated(written)) => {
                    failed_rounds = 0;
                    Some(written)
                }
                Ok(Round::Unread) => {
                    failed_rounds = 0;
                    None
                }
                Err(error) => {
                    failed_rounds += 1;
                    if failed_rounds.is_power_of_two() {
                        tracing::info!(
                            target: TARGET,
                            event = "halo_round_failed",
                            %error,
                            failed_rounds,
                            "the halo could not refresh its relays; it tries again"
                        );
                    }
                    self.rejoin().await;
                    None
                }
            };
            tokio::select! {
                () = next_round(&client, written.as_mut(), failed_rounds) => {}
                _ = changed(linked.as_mut()) => {}
                _ = told_changed(told.as_mut()) => {}
                _ = self.through.changed() => {}
            }
            self.serve();
        }
    }

    async fn round(&mut self, client: &Client) -> Result<Round> {
        let status = client.status().await?;
        let written = seating_written(client, &status.roles).await?;
        let round = match seating(client, &self.key, &status).await {
            Ok(seating) => {
                self.book.add(seating.seats);
                self.chain = Some(seating.lanes);
                Round::Seated(written)
            }
            Err(error) => {
                tracing::debug!(
                    target: TARGET,
                    event = "halo_seating_unread",
                    %error,
                    "the halo could not read the chain's members or lanes; it dials the relays it knows"
                );
                Round::Unread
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
        Ok(round)
    }

    fn serve(&mut self) {
        let relay = self.through.borrow().clone();
        let told = relay.and_then(|relay| self.halo.told_lanes(&relay).borrow().clone());
        let chain = self.chain.clone().or_else(|| self.book.lanes());
        let lanes = match (told, chain) {
            (Some(told), chain) => serving(&told, chain.as_deref()),
            (None, Some(chain)) => chain,
            (None, None) => return,
        };
        self.book.keep_lanes(&lanes);
        self.halo.plane().lanes(lanes);
    }

    async fn rejoin(&mut self) {
        match self.first_peer().await {
            Ok(relay) => {
                self.halo.seat(self.seats());
                self.dialing.send_replace(vec![relay]);
            }
            Err(error) => tracing::info!(
                target: TARGET,
                event = "halo_peers_unreached",
                %error,
                "the halo reached none of the relays its book and its peers name; it tries again"
            ),
        }
    }

    fn seats(&self) -> Vec<Seat> {
        seats_dialed_from_this_host(self.book.seats(), &self.book.on_this_host())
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

    async fn network_back(&self, unreached: Error) -> Result<PublicKey> {
        let trusted = match &self.light {
            Some(light) => Some(light.trusted().map_err(Error::Setup)?.validators),
            None => None,
        };
        let seats = self.seats();
        let awaited = relays_awaited(&seats, trusted.as_deref(), self.halo.me());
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
        for at in kept.chain(self.peers.iter().cloned()) {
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
        let mut introductions: futures::stream::FuturesUnordered<_> = asked
            .iter()
            .map(|peer| async move { (peer, introduced(halo, peer, light).await) })
            .collect();
        let mut unreached = Vec::new();
        while let Some((peer, answered)) = introductions.next().await {
            match answered {
                Ok(key) => {
                    self.book.add([seat_answered_at(key.clone(), peer)]);
                    if is_loopback(peer) {
                        self.book.answered_on_this_host(&key, peer);
                    }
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
) -> std::result::Result<PublicKey, String> {
    let key = halo
        .introduce(peer)
        .await
        .map_err(|unintroduced| unintroduced.to_string())?;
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

fn relays_awaited(seats: &[Seat], trusted: Option<&[Vec<u8>]>, me: &PublicKey) -> Vec<PublicKey> {
    let is_trusted = |key: &PublicKey| match trusted {
        None => true,
        Some(validators) => validators
            .iter()
            .any(|validator| validator.as_slice() == key.as_ref()),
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

async fn ways_back(
    peering: halo::Peering,
    mut dialing: watch::Receiver<Vec<PublicKey>>,
    back: watch::Sender<u64>,
) {
    let mut seen = 0;
    loop {
        let members = dialing.borrow_and_update().clone();
        let mut changes: Vec<_> = members
            .iter()
            .map(|member| peering.link_changes(member))
            .collect();
        let newest = peering
            .connected()
            .into_iter()
            .filter(|link| members.contains(&link.key))
            .map(|link| link.since_ms)
            .max()
            .unwrap_or(0);
        if newest > seen {
            seen = newest;
            back.send_modify(|way| *way += 1);
        }
        let linked = async {
            match changes.is_empty() {
                true => std::future::pending::<()>().await,
                false => {
                    let changed = changes.iter_mut().map(|change| Box::pin(change.changed()));
                    let _ = futures::future::select_all(changed).await;
                }
            }
        };
        tokio::select! {
            () = linked => {}
            moved = dialing.changed() => {
                if moved.is_err() {
                    return;
                }
                back.send_modify(|way| *way += 1);
            }
        }
    }
}

type Writes = Pin<Box<dyn Stream<Item = node_client::Result<Change>> + Send>>;

type Written = [Writes; 3];

enum Round {
    Seated(Written),
    Unread,
}

async fn seating_written(client: &Client, roles: &Roles) -> Result<Written> {
    let [validators, halo] = roles_the_seating_reads();
    let bindings = writes(client, roles, abi::role::PROGRAMS).await?;
    let validators = writes(client, roles, validators).await?;
    let halo = writes(client, roles, halo).await?;
    Ok([bindings, validators, halo])
}

async fn writes(client: &Client, roles: &Roles, role: &str) -> Result<Writes> {
    let Some(program) = roles.get(role) else {
        return Err(Error::Unrelayed(format!(
            "the network binds no program to the {role} role the seating reads"
        )));
    };
    let writes: Writes = Box::pin(client.changes(program).await?);
    Ok(writes)
}

async fn next_round(client: &Client, written: Option<&mut Written>, failed_rounds: u64) {
    match written {
        Some(written) => {
            let _ = futures::future::select_all(written.iter_mut().map(StreamExt::next)).await;
        }
        None => {
            let waited = blocks_before_the_next_round(failed_rounds);
            blocks(client, u64::from(waited)).await;
        }
    }
}

async fn blocks(client: &Client, count: u64) {
    let Ok(mut changes) = client.changes(RECENT).await else {
        return;
    };
    for _ in 0..count {
        if changes.next().await.is_none() {
            return;
        }
    }
}

async fn changed<T>(watched: Option<&mut watch::Receiver<T>>) {
    match watched {
        Some(watched) => {
            let _ = watched.changed().await;
        }
        None => std::future::pending().await,
    }
}

async fn told_changed(told: Option<&mut watch::Receiver<Option<HashMap<String, halo::LaneId>>>>) {
    changed(told).await;
}

const LONGEST_ROUND_WAIT: u64 = 64;

fn blocks_before_the_next_round(failed_rounds: u64) -> u32 {
    let doublings = u32::try_from(failed_rounds.saturating_sub(1)).unwrap_or(u32::MAX);
    let doubled = 2u64.saturating_pow(doublings).min(LONGEST_ROUND_WAIT);
    u32::try_from(doubled).unwrap_or(u32::MAX)
}

async fn told_lanes(halo: &Halo, relay: &PublicKey) -> Result<HashMap<String, halo::LaneId>> {
    let mut told = halo.told_lanes(relay);
    let waited = tokio::time::timeout(halo::quic::IDLE, told.wait_for(Option::is_some)).await;
    let Ok(Ok(lanes)) = waited else {
        return Err(Error::Unrelayed(format!(
            "{relay} told no lanes within a link's idle timeout"
        )));
    };
    let told = lanes
        .iter()
        .flatten()
        .map(|(name, id)| (name.clone(), *id))
        .collect();
    Ok(told)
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

fn agrees(told: &HashMap<String, halo::LaneId>, chain: &[halo::Lane]) -> bool {
    let enabled: Vec<&halo::Lane> = chain.iter().filter(|lane| lane.enabled).collect();
    let same_count = enabled.len() == told.len();
    let same_ids = enabled
        .iter()
        .all(|lane| told.get(&lane.name) == Some(&lane.id));
    same_count && same_ids
}

fn serving(told: &HashMap<String, halo::LaneId>, chain: Option<&[halo::Lane]>) -> Vec<halo::Lane> {
    let agreed = chain.filter(|chain| agrees(told, chain));
    agreed.map_or_else(|| lanes_of(told), <[halo::Lane]>::to_vec)
}

pub(crate) fn tunnels(dir: &std::path::Path) -> Result<[Tunnel; 2]> {
    let member = Tunnel::bind(&dir.join(crate::tunnel::MEMBER), Class::Member)?;
    let attached = Tunnel::bind(&dir.join(crate::tunnel::ATTACHED), Class::Client)?;
    Ok([member, attached])
}
