//! The halo node's end of the `ducktape/egress` lane: a key with no node of its own serves egress
//! through a member relaying it. The relay streams it the tip, its assigned requests and their
//! bodies, and pools the frames it signs; `serve_as_halo_node` runs it.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use abi::ProgramId;
use abi::chain::{RECENT, Tip};
use abi::role::egress::{Answer, Capability, DEFAULT_WAIT, Op, RequestRow};
use chain_frame::frame::Frame;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use futures::channel::{mpsc, oneshot};
use futures::{Stream, StreamExt as _};
use halo::{Class, Halo, Seat};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tokio::task::AbortHandle;

use crate::egress::call::{self, Blocks, Caller};
use crate::egress::calls::Calls;
use crate::egress::desk::{Called, Desk, Reading, Sent, Step};
use crate::egress::station::Serving;
use crate::egress::{Station, TARGET, Window, execute};
use crate::{Error, Result};
use egress_lane::{ToBox, ToNode, Verdict, locked, read, with_causes, write};
use halo_lane::LANE as HALO_LANE;
use node_client::{Client, seating};
use node_home::Workspace;

use crate::LightNode;
use crate::tunnel::Tunnel;

const OWN_WINDOW: usize = 1 << 20;

pub(crate) mod book;
pub(crate) mod own;
pub(crate) mod vouched;

use book::Book;

use crate::egress::wasm::Runner;

async fn next_block(client: &Client) -> Result<()> {
    let mut blocks = client.changes(RECENT).await?;
    blocks.next().await.ok_or(node_client::Error::Closed)??;
    Ok(())
}

pub async fn serve_halo_node<E: commonware_runtime::Metrics>(
    context: &E,
    workspace: Workspace,
    udp: std::net::UdpSocket,
    peers: Vec<String>,
    chain_id: String,
) -> Result<()> {
    let key = workspace.identity()?;
    let tunnel = Tunnel::bind(&workspace.dir().join(crate::tunnel::MEMBER), Class::Member)?;
    let client = tunnel.client()?.asking_as(key.clone());
    let upstream = Upstream::of(&workspace, &client)?;
    let station =
        Arc::new(Station::open(workspace).map_err(|refused| Error::Setup(refused.to_string()))?);
    serve_as_halo_node(
        context, key, station, upstream, udp, peers, chain_id, tunnel, None,
    )
    .await
}

pub struct Upstream {
    client: Client,
    light: Option<Arc<LightNode>>,
    key: PrivateKey,
}

impl Upstream {
    pub fn of(workspace: &Workspace, client: &Client) -> Result<Upstream> {
        let opened = workspace
            .settings()?
            .light
            .map(|settings| LightNode::open(workspace, &settings, client))
            .transpose()
            .map_err(|reason| node_home::Error::Settings {
                path: workspace.settings_file(),
                reason,
            })?;
        let key = workspace.identity()?;
        Ok(Upstream {
            client: client.clone(),
            light: opened.map(Arc::new),
            key,
        })
    }

    fn sources(&self) -> Vec<Client> {
        let sources = match &self.light {
            Some(light) => light.sources().to_vec(),
            None => vec![self.client.clone()],
        };
        sources
            .into_iter()
            .map(|source| source.asking_as(self.key.clone()))
            .collect()
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn serve_as_halo_node<E: commonware_runtime::Metrics>(
    context: &E,
    key: PrivateKey,
    station: Arc<Station>,
    upstream: Upstream,
    udp: std::net::UdpSocket,
    peers: Vec<String>,
    chain_id: String,
    tunnel: Tunnel,
    attached: Option<Tunnel>,
) -> Result<()> {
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
    let through = tunnel.serve(streams.clone(), dial_order.clone())?;
    if let Some(attached) = attached {
        attached.serve(streams.clone(), dial_order)?;
    }
    tokio::spawn(crate::egress::read::relayed(
        Arc::new(halo.plane().streams(egress_lane::LANE, 0)?),
        halo.members().clone(),
        station.clone(),
    ));
    let mut server = Server::new(key, station);
    server.light = upstream.light.clone();
    if let Some(light) = upstream.light.clone() {
        let (vouchers, calls) = mpsc::unbounded();
        server.vouchers = Some(vouchers);
        tokio::spawn(vouched::vouch(light.clone(), calls, server.forged.clone()));
        tokio::spawn(async move {
            if let Err(why) = light.follow().await {
                tracing::warn!(
                    target: TARGET,
                    event = "egress_light_stopped",
                    %why,
                    "the halo node's light node stopped following epoch closes"
                );
            }
        });
    }
    let sources = upstream.sources();
    server.wasm = Arc::new(Runner::new(sources.clone(), upstream.light.clone()));
    let light = server.light.clone();
    let relay = first_peer(&halo, &mut server.book, &peers, light.as_deref()).await?;
    let mut linked = halo.link_changes(&relay);
    halo.seat(server.book.seats());
    let lanes = match (told_lanes(&halo, &relay).await, server.book.lanes()) {
        (Ok(told), Some(kept)) => retold(&told, &kept).unwrap_or(kept),
        (Ok(told), None) => lanes_of(&told),
        (Err(_), Some(kept)) => kept,
        (Err(error), None) => return Err(error),
    };
    server.book.keep_lanes(&lanes);
    halo.plane().lanes(lanes);
    let mut told = halo.told_lanes(&relay);
    dialing.send_replace(vec![relay.clone()]);
    let mut block_time = None;
    let mut lost: u64 = 0;
    let mut attempts: u64 = 0;
    loop {
        let client = &sources[attempts as usize % sources.len()];
        let heard = server.heard.clone();
        let round = serve_round(
            &halo,
            &dialing,
            &through,
            &mut server,
            client,
            &mut block_time,
            &mut lost,
        );
        let round = tokio::select! {
            round = round => round,
            silent = silence(client, &heard) => Err(silent),
        };
        let Err(error) = round else {
            attempts = 0;
            continue;
        };
        let relays_told_nothing = matches!(error, Error::Silent(_));
        if relays_told_nothing {
            for member in halo.members().candidates(halo.me(), None, false) {
                halo.unlink(&member);
            }
        }
        attempts += 1;
        if attempts.is_power_of_two() {
            tracing::info!(
                target: TARGET,
                event = "egress_node_lost",
                %error,
                attempts,
                "the halo node could not read its node or reach a relay; it tries again"
            );
        }
        if let Err(error) = moved_to_a_fresh_port(&halo) {
            tracing::info!(
                target: TARGET,
                event = "egress_halo_node_unmoved",
                was = "egress_box_unmoved",
                %error,
                "the halo node could not move halo to a fresh UDP port; it tries again from the one it has"
            );
        }
        match first_peer(&halo, &mut server.book, &peers, light.as_deref()).await {
            Ok(relay) => {
                linked = halo.link_changes(&relay);
                told = halo.told_lanes(&relay);
                adopt_told(&halo, &mut server.book, &mut told);
                dialing.send_replace(vec![relay.clone()]);
            }
            Err(error) => tracing::info!(
                target: TARGET,
                event = "egress_peers_unreached",
                %error,
                "the halo node reached none of the relays its book and its peers name; it tries again"
            ),
        }
        match block_time {
            Some(block_time) => {
                let backoff = block_time.saturating_mul(blocks_before_the_next_round(attempts));
                tokio::select! {
                    () = tokio::time::sleep(backoff) => {}
                    _ = linked.changed() => {}
                    _ = told.changed() => {}
                }
            }
            None => {
                tokio::select! {
                    _ = linked.changed() => {}
                    _ = told.changed() => {}
                }
            }
        }
        adopt_told(&halo, &mut server.book, &mut told);
    }
}

async fn first_peer(
    halo: &Halo,
    book: &mut Book,
    peers: &[String],
    light: Option<&LightNode>,
) -> Result<PublicKey> {
    let seats = book.seats();
    let kept = book.by_last_served().into_iter().filter_map(|key| {
        let seat = seats.iter().find(|seat| seat.key == key)?;
        seat.halo.clone().or_else(|| seat.https.clone())
    });
    let mut asked: Vec<String> = Vec::new();
    for at in kept.chain(peers.iter().cloned()) {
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
    let mut introductions: futures::stream::FuturesUnordered<_> = asked
        .iter()
        .map(|peer| async move { (peer, introduced(halo, peer, light).await) })
        .collect();
    let mut unreached = Vec::new();
    while let Some((peer, answered)) = introductions.next().await {
        match answered {
            Ok(key) => {
                let web = peer.starts_with("wss://") || peer.starts_with("ws://");
                book.add([Seat {
                    key: key.clone(),
                    halo: (!web).then(|| peer.clone()),
                    https: web.then(|| peer.clone()),
                    validator: true,
                }]);
                return Ok(key);
            }
            Err(why) => unreached.push(format!("{peer}: {why}")),
        }
    }
    Err(Error::Setup(format!(
        "the halo node reached none of its peers [{}]",
        unreached.join("; ")
    )))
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

fn blocks_before_the_next_round(failed_rounds: u64) -> u32 {
    let doublings = u32::try_from(failed_rounds.saturating_sub(1)).unwrap_or(u32::MAX);
    let doubled = 2u64.saturating_pow(doublings).min(DEFAULT_WAIT);
    u32::try_from(doubled).unwrap_or(u32::MAX)
}

fn moved_to_a_fresh_port(halo: &Halo) -> std::io::Result<std::net::SocketAddr> {
    let bound = halo.udp()?;
    let fresh = std::net::UdpSocket::bind(std::net::SocketAddr::new(bound.ip(), 0))?;
    halo.rebind(fresh)?;
    halo.udp()
}

async fn silence(client: &Client, heard: &AtomicU64) -> Error {
    match client.changes(RECENT).await {
        Ok(blocks) => silent(blocks, heard, DEFAULT_WAIT).await,
        Err(error) => error.into(),
    }
}

async fn silent<T, E: Into<Error>, S: Stream<Item = std::result::Result<T, E>> + Unpin>(
    mut blocks: S,
    heard: &AtomicU64,
    wait: u64,
) -> Error {
    let mut last = heard.load(Ordering::Relaxed);
    let mut quiet = 0;
    while let Some(block) = blocks.next().await {
        if let Err(error) = block {
            return error.into();
        }
        let now = heard.load(Ordering::Relaxed);
        quiet = if now == last { quiet + 1 } else { 0 };
        last = now;
        if quiet >= wait {
            return Error::Silent(quiet);
        }
    }
    Error::Client(node_client::Error::Closed)
}

async fn serve_round(
    halo: &Halo,
    dialing: &watch::Sender<Vec<PublicKey>>,
    through: &watch::Receiver<Option<PublicKey>>,
    server: &mut Server,
    client: &Client,
    block_time: &mut Option<Duration>,
    lost: &mut u64,
) -> Result<()> {
    let status = client.status().await?;
    *block_time = Some(Duration::from_millis(status.block_time_ms));
    match seating(client, &server.key, &status).await {
        Ok(seating) => {
            server.book.add(seating.seats);
            server.book.keep_lanes(&seating.lanes);
        }
        Err(error) => tracing::debug!(
            target: TARGET,
            event = "egress_seating_unread",
            %error,
            "the halo node could not read the chain's members or lanes; it dials the relays it knows"
        ),
    }
    let seats = server.book.seats();
    let seated: Vec<PublicKey> = seats.iter().map(|seat| seat.key.clone()).collect();
    let proven = server.proven_members(&seated).await?;
    let relays: Vec<PublicKey> = seated
        .into_iter()
        .filter(|key| vouched::relayable(proven.as_deref(), &server.distrusted, key))
        .collect();
    halo.seat(seats);
    if let Some(lanes) = server.book.lanes() {
        halo.plane().lanes(lanes);
    }
    let order: Vec<PublicKey> = server
        .book
        .by_last_served()
        .into_iter()
        .filter(|key| key != halo.me())
        .filter(|key| relays.contains(key))
        .collect();
    if order.is_empty() {
        return Err(Error::Unrelayed(
            "the halo node knows no relay it trusts".into(),
        ));
    }
    dialing.send_replace(order);
    server.relay = through.borrow().clone();
    let (near, far) = tokio::io::duplex(OWN_WINDOW);
    let own = tokio::spawn(own::serve(client.clone(), server.key.clone(), far));
    let heard = server.session(near).await;
    own.abort();
    let passed = through.borrow().clone();
    let served_through = heard.then_some(passed).flatten();
    if let Some(relay) = &served_through {
        server.book.served(relay);
    }
    *lost = if server.took { 1 } else { *lost + 1 };
    if lost.is_power_of_two() {
        tracing::info!(
            target: TARGET,
            event = "egress_relay_lost",
            heard,
            attempts = *lost,
            "the halo node lost its reading through its relay; it reads again"
        );
    }
    if !heard {
        return Err(Error::Unrelayed(
            "no relay answered the halo node's reads".into(),
        ));
    }
    next_block(client).await
}

async fn told_lanes(halo: &Halo, relay: &PublicKey) -> Result<HashMap<String, halo::LaneId>> {
    let mut told = halo.told_lanes(relay);
    let waited = tokio::time::timeout(halo::quic::IDLE, told.wait_for(Option::is_some)).await;
    let Ok(Ok(lanes)) = waited else {
        return Err(Error::Unrelayed(format!(
            "{relay} told no lanes within a link's idle timeout: a member built before core #661 \
             serves no halo node"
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

fn retold(told: &HashMap<String, halo::LaneId>, kept: &[halo::Lane]) -> Option<Vec<halo::Lane>> {
    let enabled: Vec<&halo::Lane> = kept.iter().filter(|lane| lane.enabled).collect();
    let same = enabled.len() == told.len()
        && enabled
            .iter()
            .all(|lane| told.get(&lane.name) == Some(&lane.id));
    (!same).then(|| lanes_of(told))
}

fn adopt_told(
    halo: &Halo,
    book: &mut Book,
    told: &mut watch::Receiver<Option<HashMap<String, halo::LaneId>>>,
) {
    let Some(theirs) = told.borrow_and_update().clone() else {
        return;
    };
    let fresh = match book.lanes() {
        Some(kept) => retold(&theirs, &kept),
        None => Some(lanes_of(&theirs)),
    };
    if let Some(lanes) = fresh {
        book.keep_lanes(&lanes);
        halo.plane().lanes(lanes);
    }
}

struct Server {
    key: PrivateKey,
    book: Book,
    station: Arc<Station>,
    reloads: watch::Receiver<Arc<Serving>>,
    desk: Desk,
    role: Option<ProgramId>,
    tip: Option<Tip>,
    network: Option<String>,
    block_time_ms: Option<u64>,
    clock: watch::Sender<Clock>,
    took: bool,
    heard: Arc<AtomicU64>,
    answers: mpsc::UnboundedSender<(u64, Called)>,
    answered: mpsc::UnboundedReceiver<(u64, Called)>,
    calls: Calls<AbortHandle>,
    bodies: Mutex<HashMap<u64, std::result::Result<Vec<u8>, String>>>,
    light: Option<Arc<LightNode>>,
    relay: Option<PublicKey>,
    distrusted: Vec<PublicKey>,
    forged: mpsc::UnboundedSender<PublicKey>,
    forgeries: mpsc::UnboundedReceiver<PublicKey>,
    vouchers: Option<mpsc::UnboundedSender<vouched::Called>>,
    wasm: Arc<Runner>,
    offers: mpsc::UnboundedSender<std::result::Result<Vec<Capability>, String>>,
    offered: mpsc::UnboundedReceiver<std::result::Result<Vec<Capability>, String>>,
}

fn offering(serving: &Serving) -> Vec<Capability> {
    serving
        .config
        .wasm
        .as_ref()
        .map(|wasm| wasm.offer.clone())
        .unwrap_or_default()
}

impl Server {
    fn renew(&mut self) {
        let current = self.station.current();
        self.calls.renew(&mut self.desk, current.served());
        self.desk.offer(offering(&current));
    }

    fn ask_offered(&mut self) {
        let Some(role) = self.role.clone() else {
            return;
        };
        if !self.desk.ask_offered() {
            return;
        }
        let (wasm, offers) = (self.wasm.clone(), self.offers.clone());
        let key = self.key.public_key().as_ref().to_vec();
        tokio::spawn(async move {
            let _ = offers.unbounded_send(wasm.capabilities(&role, key).await);
        });
    }

    fn new(key: PrivateKey, station: Arc<Station>) -> Server {
        let (answers, answered) = mpsc::unbounded();
        let (forged, forgeries) = mpsc::unbounded();
        let (offers, offered) = mpsc::unbounded();
        let reloads = station.subscribe();
        let mut desk = Desk::new(station.current().served());
        desk.offer(offering(&station.current()));
        Server {
            key,
            book: Book::open(&station.dir()),
            station,
            reloads,
            desk,
            role: None,
            tip: None,
            network: None,
            block_time_ms: None,
            clock: watch::channel(Clock::default()).0,
            took: false,
            heard: Arc::new(AtomicU64::new(0)),
            answers,
            answered,
            calls: Calls::default(),
            bodies: Mutex::new(HashMap::new()),
            light: None,
            relay: None,
            distrusted: Vec::new(),
            forged,
            forgeries,
            vouchers: None,
            wasm: Arc::new(Runner::new(Vec::new(), None)),
            offers,
            offered,
        }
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
                event = "egress_members_unproven",
                %why,
                "the halo node relays through the validators it proved alone"
            ),
        }
        Ok(Some(proven))
    }

    async fn session<S: AsyncRead + AsyncWrite + Send>(&mut self, stream: S) -> bool {
        self.desk.reconnected();
        let (mut reader, writer) = tokio::io::split(stream);
        let link = Link {
            writer: tokio::sync::Mutex::new(writer),
            waiting: Mutex::new(Some(HashMap::new())),
            tags: AtomicU64::new(0),
            took: AtomicBool::new(false),
        };
        let (heard, mut hearing) = mpsc::unbounded();
        let count = self.heard.clone();
        let reading = async {
            loop {
                let message = match read::<_, ToBox>(&mut reader, u32::MAX as usize).await {
                    Ok(message) => message,
                    Err(error) => {
                        tracing::info!(
                            target: TARGET,
                            event = "egress_relay_unread",
                            error = %with_causes(&error),
                            "the halo node's stream from its relay node ended"
                        );
                        break;
                    }
                };
                count.fetch_add(1, Ordering::Relaxed);
                if let ToBox::Taken { tag, verdict } = message {
                    link.took.store(true, Ordering::Relaxed);
                    let waiter = locked(&link.waiting)
                        .as_mut()
                        .and_then(|waiting| waiting.remove(&tag));
                    if let Some(waiter) = waiter {
                        let _ = waiter.send(verdict);
                    }
                    continue;
                }
                if heard.unbounded_send(message).is_err() {
                    break;
                }
            }
            locked(&link.waiting).take();
        };
        let mut served = false;
        let serving = async {
            loop {
                tokio::select! {
                    message = hearing.next() => {
                        let Some(message) = message else {
                            return;
                        };
                        served = true;
                        self.heard(message, &link).await;
                    }
                    Some((id, called)) = self.answered.next() => {
                        self.desk.called(id, called);
                        while let Ok((id, called)) = self.answered.try_recv() {
                            self.desk.called(id, called);
                        }
                        let steps = self.desk.launch();
                        self.steps(steps, &link).await;
                    }
                    changed = self.reloads.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let current = self.reloads.borrow_and_update().clone();
                        self.desk.want(current.served());
                        self.desk.offer(offering(&current));
                    }
                    Some(read) = self.offered.next() => {
                        if let Err(why) = &read {
                            tracing::warn!(
                                target: TARGET,
                                event = "egress_offer_unread",
                                %why,
                                "the halo node could not read the capabilities the chain holds for it"
                            );
                        }
                        let steps = self.desk.offered(read);
                        self.steps(steps, &link).await;
                    }
                    Some(relay) = self.forgeries.next() => {
                        let current = self.relay.as_ref() == Some(&relay);
                        if !self.distrusted.contains(&relay) {
                            self.distrusted.push(relay);
                        }
                        if current {
                            return;
                        }
                    }
                }
            }
        };
        tokio::select! {
            _ = reading => {}
            _ = serving => {}
        }
        self.took = link.took.load(Ordering::Relaxed);
        served
    }

    async fn heard<W: AsyncWrite + Unpin + Send>(&mut self, message: ToBox, link: &Link<W>) {
        match message {
            ToBox::Hello {
                network,
                block_time_ms,
            } => {
                self.network = Some(network);
                self.block_time_ms = Some(block_time_ms);
            }
            ToBox::Body { id, body } => {
                locked(&self.bodies).insert(id, body);
            }
            ToBox::Read {
                tip,
                role,
                assigned,
                expiries,
                serving,
                open,
                member: _,
            } => {
                if self.role.as_ref() != Some(&role) {
                    self.renew();
                    self.role = Some(role);
                }
                self.clock.send_replace(Clock {
                    tip: tip.height,
                    expiries: expiries.into_iter().collect(),
                });
                self.tip = Some(tip);
                self.station
                    .current()
                    .local
                    .assigned(open.into_iter().collect());
                let steps = self.desk.read(Reading { assigned, serving });
                self.steps(steps, link).await;
                locked(&self.bodies).clear();
                self.ask_offered();
            }
            ToBox::Unbound => {
                if self.role.take().is_some() {
                    self.renew();
                }
            }
            ToBox::Taken { .. } => {}
        }
    }

    async fn steps<W: AsyncWrite + Unpin + Send>(&mut self, steps: Vec<Step>, link: &Link<W>) {
        let (Some(role), Some(tip), Some(network), Some(block_time_ms)) =
            (&self.role, self.tip, &self.network, self.block_time_ms)
        else {
            return;
        };
        let remote = Remote {
            key: &self.key,
            network,
            tip,
            block_time_ms,
            clock: &self.clock,
            serving: self.station.current(),
            answers: &self.answers,
            bodies: &self.bodies,
            link,
            light: self.light.as_ref(),
            relay: self.relay.as_ref(),
            vouchers: self.vouchers.as_ref(),
            forged: &self.forged,
            role,
            wasm: &self.wasm,
        };
        let (sends, starts): (Vec<Step>, Vec<Step>) = steps
            .into_iter()
            .partition(|step| matches!(step, Step::Send(_)));
        for step in starts.into_iter().chain(sends) {
            execute(&remote, &mut self.desk, &mut self.calls, step, role).await;
        }
    }
}

struct Link<W> {
    writer: tokio::sync::Mutex<W>,
    waiting: Mutex<Option<HashMap<u64, oneshot::Sender<Verdict>>>>,
    tags: AtomicU64,
    took: AtomicBool,
}

#[derive(Clone, Default)]
struct Clock {
    tip: u64,
    expiries: HashMap<u64, u64>,
}

struct RemoteBlocks {
    clock: watch::Receiver<Clock>,
    id: u64,
    block_time_ms: u64,
}

impl Blocks for RemoteBlocks {
    fn block_time_ms(&self) -> Option<u64> {
        Some(self.block_time_ms)
    }

    fn tip(&mut self) -> u64 {
        self.clock.borrow_and_update().tip
    }

    async fn expiry(&mut self) -> Option<u64> {
        self.clock.borrow().expiries.get(&self.id).copied()
    }

    async fn changed(&mut self) -> bool {
        self.clock.changed().await.is_ok()
    }
}

struct Remote<'a, W> {
    key: &'a PrivateKey,
    network: &'a str,
    tip: Tip,
    block_time_ms: u64,
    clock: &'a watch::Sender<Clock>,
    serving: Arc<Serving>,
    answers: &'a mpsc::UnboundedSender<(u64, Called)>,
    bodies: &'a Mutex<HashMap<u64, std::result::Result<Vec<u8>, String>>>,
    link: &'a Link<W>,
    light: Option<&'a Arc<LightNode>>,
    relay: Option<&'a PublicKey>,
    vouchers: Option<&'a mpsc::UnboundedSender<vouched::Called>>,
    forged: &'a mpsc::UnboundedSender<PublicKey>,
    role: &'a ProgramId,
    wasm: &'a Arc<Runner>,
}

impl<W: AsyncWrite + Unpin + Send> Window for Remote<'_, W> {
    type Call = AbortHandle;

    fn call(&self, row: RequestRow) -> AbortHandle {
        let relayed = locked(self.bodies).remove(&row.id);
        let light = self.light.cloned();
        let before = light.as_ref().is_some_and(|light| light.stamps());
        let heard = light.as_ref().map_or(0, |light| light.tip()).max(row.made);
        let relay = self.relay.cloned();
        let forged = self.forged.clone();
        let vouching = self.vouchers.zip(self.relay).filter(|_| !before);
        let vouching = vouching.map(|(vouchers, relay)| (vouchers, relay.clone(), row.clone()));
        let serving = self.serving.clone();
        let answers = self.answers.clone();
        let network = self.network.to_owned();
        let wasm = self.wasm.clone();
        let role = self.role.clone();
        let mut blocks = RemoteBlocks {
            clock: self.clock.subscribe(),
            id: row.id,
            block_time_ms: self.block_time_ms,
        };
        let started = std::time::Instant::now();
        let call = tokio::spawn(async move {
            let id = row.id;
            let mut first_ms = None;
            let event = |data: Vec<u8>| {
                first_ms.get_or_insert_with(|| started.elapsed().as_millis() as u64);
                let _ = answers.unbounded_send((id, Called::Event(data)));
            };
            if let Some(light) = light.as_ref().filter(|_| before) {
                let checked =
                    vouched::before_call(light, &role, &row, heard, relay.as_ref(), &forged).await;
                if let Err(why) = checked {
                    let _ = answers.unbounded_send((id, Called::Whole(Answer::Failed(why))));
                    return;
                }
            }
            let body = match &light {
                Some(light) => Some(vouched::verified_body(light, row.request.parts()).await),
                None => relayed,
            };
            let called = match body {
                Some(Ok(body)) => {
                    let caller = Caller {
                        chain: &network,
                        program: &row.requester,
                        id,
                    };
                    let service = row.request.service();
                    let runs_wasm = serving
                        .config
                        .wasm
                        .as_ref()
                        .is_some_and(|wasm| wasm.services.contains(service));
                    let endpoint = match runs_wasm {
                        true => wasm.endpoint(&role, service).await,
                        false => Ok(None),
                    };
                    let upstream = serving.config.services.contains_key(service);
                    match endpoint {
                        Ok(Some(endpoint)) => {
                            let serving = serving.as_ref();
                            wasm.run(
                                serving,
                                &caller,
                                &row,
                                body,
                                endpoint,
                                &mut blocks,
                                &answers,
                            )
                            .await
                        }
                        Ok(None) if runs_wasm && !upstream => Called::Whole(Answer::Declined(
                            format!("{service} names no endpoint wasm"),
                        )),
                        Ok(None) => {
                            let request = &row.request;
                            let delivery = &row.delivery;
                            call::answer(
                                serving.as_ref(),
                                &caller,
                                request,
                                delivery,
                                body,
                                &mut blocks,
                                event,
                            )
                            .await
                        }
                        Err(why) => Called::Whole(Answer::Failed(why)),
                    }
                }
                Some(Err(reason)) => Called::Whole(Answer::Failed(reason)),
                None => Called::Whole(Answer::Failed(
                    "the relay node sent no body for this request".into(),
                )),
            };
            tracing::debug!(
                target: TARGET,
                event = "egress_called",
                id,
                ending = called.ending(),
                call_ms = started.elapsed().as_millis() as u64,
                ?first_ms,
                served_by = "halo node",
            );
            let _ = answers.unbounded_send((id, called));
        });
        let handle = call.abort_handle();
        if let Some((vouchers, relay, row)) = vouching {
            let _ = vouchers.unbounded_send(vouched::Called {
                relay,
                role: self.role.clone(),
                row,
                heard,
                call: handle.clone(),
            });
        }
        handle
    }

    fn sign(&self, op: &Op, role: &ProgramId) -> Result<Vec<u8>> {
        let frame = Frame::sign(
            self.key,
            self.network.as_bytes(),
            self.tip,
            None,
            role,
            abi::encode(op),
        );
        Ok(frame.encode())
    }

    async fn submit(&self, frame: Vec<u8>) -> Sent {
        if let Err(refusal) = chain_frame::admissible(frame.clone(), self.network.as_bytes()) {
            return Sent::Refused(refusal);
        }
        let tag = self.link.tags.fetch_add(1, Ordering::Relaxed);
        let (waiter, verdict) = oneshot::channel();
        {
            let mut waiting = locked(&self.link.waiting);
            let Some(waiting) = waiting.as_mut() else {
                return Sent::Untaken;
            };
            waiting.insert(tag, waiter);
        }
        let message = ToNode::Frame {
            tag,
            frame: frame.clone(),
        };
        let written = write(&mut *self.link.writer.lock().await, &message).await;
        if written.is_err() {
            return Sent::Untaken;
        }
        match verdict.await {
            Ok(verdict) => sent(verdict, frame),
            Err(_) => Sent::Untaken,
        }
    }
}

#[cfg(test)]
mod tests;

fn sent(verdict: Verdict, frame: Vec<u8>) -> Sent {
    match verdict {
        Verdict::Pending => Sent::Pending(frame),
        Verdict::Stale => Sent::Stale,
        Verdict::Carried => Sent::Carried,
        Verdict::Untaken => Sent::Untaken,
        Verdict::Refused(refusal) => Sent::Refused(refusal),
    }
}
