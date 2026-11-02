//! The `ducktape/egress` lane: a key with no node of its own serves egress through relay
//! nodes. The relay streams it the tip, its assigned requests and their bodies, and pools the
//! frames it signs; `serve_halo_node` is the far end, run by `ducktape egress serve` and by `run`
//! on a workspace set up as a halo node.
use std::collections::{BTreeSet, HashMap};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use abi::role::egress::{Answer, DEFAULT_WAIT, Op, RequestRow};
use abi::role::{self, validators};
use abi::{BlobId, ProgramId, Refusal};
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::DecodeExt as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use futures::channel::{mpsc, oneshot};
use futures::{Stream, StreamExt as _};
use halo::{Class, Halo, Lane, Seat};
use host::{Layer, RECENT, Tip};
use node::{BLOCK_BYTES, Frame, Preconfirm, Source};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinSet};

use crate::egress::call::{self, Blocks, Caller};
use crate::egress::calls::Calls;
use crate::egress::desk::{Called, Desk, Reading, Sent, Step};
use crate::egress::station::Serving;
use crate::egress::{Station, TARGET, Window, execute};
use crate::wire::Status;
use crate::{Client, Context, Daemon, Error, LightNode, Result, Workspace};

mod vouched;

pub const LANE: &str = "ducktape/egress";

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum ToBox {
    Hello {
        network: String,
        block_time_ms: u64,
    },
    Body {
        id: u64,
        body: std::result::Result<Vec<u8>, String>,
    },
    Read {
        tip: Tip,
        role: ProgramId,
        assigned: Vec<RequestRow>,
        expiries: Vec<(u64, u64)>,
        serving: Vec<String>,
        member: bool,
    },
    Unbound,
    Taken {
        tag: u64,
        verdict: Verdict,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum ToNode {
    Frame { tag: u64, frame: Vec<u8> },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Verdict {
    Pending,
    Stale,
    Carried,
    Untaken,
    Refused(Refusal),
}

impl Verdict {
    fn of(sent: &Sent) -> Verdict {
        match sent {
            Sent::Pending(_) => Verdict::Pending,
            Sent::Stale => Verdict::Stale,
            Sent::Carried => Verdict::Carried,
            Sent::Untaken => Verdict::Untaken,
            Sent::Refused(refusal) => Verdict::Refused(refusal.clone()),
        }
    }

    fn sent(self, frame: Vec<u8>) -> Sent {
        match self {
            Verdict::Pending => Sent::Pending(frame),
            Verdict::Stale => Sent::Stale,
            Verdict::Carried => Sent::Carried,
            Verdict::Untaken => Sent::Untaken,
            Verdict::Refused(refusal) => Sent::Refused(refusal),
        }
    }
}

fn with_causes(error: &std::io::Error) -> String {
    let mut said = error.to_string();
    let mut cause = std::error::Error::source(error);
    while let Some(underneath) = cause {
        said.push_str(": ");
        said.push_str(&underneath.to_string());
        cause = underneath.source();
    }
    said
}

pub async fn write<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &impl BorshSerialize,
) -> std::io::Result<()> {
    let bytes = borsh::to_vec(message)?;
    let len = u32::try_from(bytes.len()).map_err(std::io::Error::other)?;
    writer.write_all(&len.to_le_bytes()).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await
}

pub async fn read<R: AsyncRead + Unpin, M: BorshDeserialize>(
    reader: &mut R,
    most: usize,
) -> std::io::Result<M> {
    let mut len = [0u8; 4];
    reader.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    if len > most {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("a message of {len} bytes is past the {most} this side reads"),
        ));
    }
    let mut bytes = Vec::new();
    reader.take(len as u64).read_to_end(&mut bytes).await?;
    if bytes.len() != len {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    borsh::from_slice(&bytes)
}

fn frame_message_most() -> std::io::Result<usize> {
    let empty = ToNode::Frame {
        tag: 0,
        frame: Vec::new(),
    };
    Ok(BLOCK_BYTES + borsh::to_vec(&empty)?.len())
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn bind(
    halo: &Halo,
    backlog: NonZeroUsize,
) -> Result<Arc<halo::Streams<Arc<halo::Links>>>> {
    Ok(Arc::new(halo.plane().streams(LANE, backlog.get())?))
}

pub(crate) fn spawn<E: Context>(daemon: Arc<Daemon<E>>, rpc: tokio::runtime::Handle) {
    let streams = daemon.egress_lane.clone();
    let sessions = rpc.clone();
    rpc.spawn(async move {
        while let Some(inbound) = streams.accept().await {
            let opens_a_session = inbound.meta.is_empty();
            match opens_a_session {
                true => sessions.spawn(relay(daemon.clone(), inbound.from, inbound.stream)),
                false => sessions.spawn(crate::egress::read::hopped(daemon.clone(), inbound)),
            };
        }
    });
}

enum Gone {
    Read(std::io::Error),
    Write(std::io::Error),
    TipsClosed,
}

impl Gone {
    fn reason(&self) -> &'static str {
        match self {
            Gone::Read(_) => "read_failed",
            Gone::Write(_) => "write_failed",
            Gone::TipsClosed => "tips_closed",
        }
    }

    fn error(&self) -> Option<&std::io::Error> {
        match self {
            Gone::Read(error) | Gone::Write(error) => Some(error),
            Gone::TipsClosed => None,
        }
    }
}

async fn relay<E: Context, S: AsyncRead + AsyncWrite + Send + 'static>(
    daemon: Arc<Daemon<E>>,
    from: PublicKey,
    stream: S,
) {
    let key = from.as_ref().to_vec();
    let (reader, writer) = tokio::io::split(stream);
    let writer = tokio::sync::Mutex::new(writer);
    let gone = tokio::select! {
        gone = push(&daemon, key, &writer) => gone,
        gone = take(&daemon, reader, &writer) => gone,
    };
    let error = gone.error().map(with_causes);
    tracing::info!(
        target: TARGET,
        event = "egress_halo_node_gone",
        was = "egress_box_gone",
        %from,
        reason = gone.reason(),
        error = error.as_deref(),
        "a halo node serving egress over the lane left this node"
    );
}

async fn push<E: Context, W: AsyncWrite + Unpin>(
    daemon: &Arc<Daemon<E>>,
    key: Vec<u8>,
    writer: &tokio::sync::Mutex<W>,
) -> Gone {
    let hello = ToBox::Hello {
        network: daemon.descriptor.network.clone(),
        block_time_ms: daemon.descriptor.block_time_ms,
    };
    if let Err(error) = write(&mut *writer.lock().await, &hello).await {
        return Gone::Write(error);
    }
    let mut tips = daemon.tips.subscribe();
    let mut bodied = BTreeSet::new();
    let mut fetching: HashMap<u64, AbortHandle> = HashMap::new();
    let mut fetches = JoinSet::new();
    loop {
        let message = match super::read_for(daemon, key.clone()).await {
            Ok(Some((role, tip, reading))) => {
                let assigned: BTreeSet<u64> = reading.assigned.iter().map(|row| row.id).collect();
                bodied.retain(|id| assigned.contains(id));
                fetching.retain(|id, fetch| {
                    let kept = assigned.contains(id);
                    if !kept {
                        fetch.abort();
                    }
                    kept
                });
                for row in &reading.assigned {
                    if bodied.contains(&row.id) || fetching.contains_key(&row.id) {
                        continue;
                    }
                    let id = row.id;
                    let daemon = daemon.clone();
                    let parts = row.request.parts().to_vec();
                    let fetch = fetches.spawn(async move { (id, sought(&daemon, &parts).await) });
                    fetching.insert(id, fetch);
                }
                let assigned: Vec<RequestRow> = reading
                    .assigned
                    .into_iter()
                    .filter(|row| bodied.contains(&row.id))
                    .collect();
                let mut expiries = Vec::new();
                for row in &assigned {
                    if let Some(height) = super::expiry_height(daemon, row.expiry).await {
                        expiries.push((row.id, height));
                    }
                }
                Some(ToBox::Read {
                    tip,
                    expiries,
                    role,
                    assigned,
                    serving: reading.serving,
                    member: reading.member,
                })
            }
            Ok(None) => Some(ToBox::Unbound),
            Err(error) => {
                tracing::debug!(
                    target: TARGET,
                    event = "egress_lane_unread",
                    reason = "egress_query_failed",
                    %error,
                    "the node could not read the egress program for a halo node"
                );
                None
            }
        };
        if let Some(message) = message
            && let Err(error) = write(&mut *writer.lock().await, &message).await
        {
            return Gone::Write(error);
        }
        tokio::select! {
            changed = tips.changed() => {
                if changed.is_err() {
                    return Gone::TipsClosed;
                }
            }
            Some(done) = fetches.join_next() => {
                let mut done = Some(done);
                while let Some(fetched) = done {
                    if let Ok((id, body)) = fetched
                        && fetching.remove(&id).is_some()
                    {
                        bodied.insert(id);
                        let message = ToBox::Body { id, body };
                        if let Err(error) = write(&mut *writer.lock().await, &message).await {
                            return Gone::Write(error);
                        }
                    }
                    done = fetches.try_join_next();
                }
            }
        }
    }
}

async fn sought<E: Context>(
    daemon: &Daemon<E>,
    parts: &[BlobId],
) -> std::result::Result<Vec<u8>, String> {
    for part in parts {
        let held = daemon.blobs.store().has(part) || daemon.blobs.seek(*part).await;
        if !held {
            return Err(format!(
                "the relay node does not hold part {} yet; no member gave it",
                abi::hex(part.digest())
            ));
        }
    }
    super::stored(daemon, parts)
}

async fn take<E: Context, R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    daemon: &Daemon<E>,
    mut reader: R,
    writer: &tokio::sync::Mutex<W>,
) -> Gone {
    let most = match frame_message_most() {
        Ok(most) => most,
        Err(error) => return Gone::Read(error),
    };
    loop {
        let ToNode::Frame { tag, frame } = match read(&mut reader, most).await {
            Ok(message) => message,
            Err(error) => return Gone::Read(error),
        };
        let taken = daemon
            .submit(frame.clone(), Source::Client, Preconfirm::Off)
            .await;
        let verdict = Verdict::of(&super::taken(daemon, taken, frame));
        if let Err(error) = write(&mut *writer.lock().await, &ToBox::Taken { tag, verdict }).await {
            return Gone::Write(error);
        }
    }
}

pub struct Seating {
    pub seats: Vec<Seat>,
    pub lanes: Vec<Lane>,
}

pub async fn seating(client: &Client, key: &PrivateKey, status: &Status) -> Result<Seating> {
    let ask = |program: &ProgramId, query: Vec<u8>| {
        Frame::sign_query(
            key,
            status.network.as_bytes(),
            status.anchor(),
            program,
            query,
        )
        .encode()
    };
    let named = |name: &str| status.roles.bound(name).cloned().map_err(Error::Refused);
    let valset = named(role::VALIDATORS)?;
    let members = client
        .query(
            Layer::Confirmed,
            ask(&valset, abi::encode(&validators::Query::Members)),
        )
        .await?;
    let validators::Reply::Members(members) = abi::decode(&members).map_err(Error::Decode)? else {
        return Err(Error::Corrupt(
            "the validators program answered Members with another reply".into(),
        ));
    };
    let validators = client
        .query(
            Layer::Confirmed,
            ask(&valset, abi::encode(&validators::Query::Validators)),
        )
        .await?;
    let validators::Reply::Validators(validators) =
        abi::decode(&validators).map_err(Error::Decode)?
    else {
        return Err(Error::Corrupt(
            "the validators program answered Validators with another reply".into(),
        ));
    };
    let cleared = client
        .query(
            Layer::Confirmed,
            ask(&valset, abi::encode(&validators::Query::HaloCleared)),
        )
        .await;
    let cleared = match cleared {
        Ok(answer) => Ok(answer),
        Err(Error::Refused(refusal)) => Err(refusal),
        Err(error) => return Err(error),
    };
    let cleared = crate::run::halo_cleared(cleared)?;
    let halo = named(role::HALO)?;
    let lanes = client
        .query(
            Layer::Confirmed,
            ask(&halo, abi::encode(&abi::role::halo::Query::Lanes)),
        )
        .await?;
    let abi::role::halo::Reply::Lanes(lanes) = abi::decode(&lanes).map_err(Error::Decode)? else {
        return Err(Error::Corrupt(
            "the halo program answered Lanes with another reply".into(),
        ));
    };
    Ok(Seating {
        seats: crate::run::seats(&members, &validators, &cleared),
        lanes,
    })
}

async fn next_block(client: &Client) -> Result<()> {
    let mut blocks = client.changes(RECENT).await?;
    blocks.next().await.ok_or(Error::Closed)??;
    Ok(())
}

pub async fn serve_halo_node<E: commonware_runtime::Metrics>(
    context: &E,
    workspace: Workspace,
    client: &Client,
    udp: std::net::UdpSocket,
    relay_key: &[u8],
    relay_halo: String,
) -> Result<()> {
    let key = workspace.identity()?;
    let upstream = Upstream::of(&workspace, client)?;
    let station = Arc::new(Station::open(workspace)?);
    serve_as_halo_node(context, key, station, upstream, udp, relay_key, relay_halo).await
}

pub struct Upstream {
    client: Client,
    light: Option<Arc<LightNode>>,
}

impl Upstream {
    pub fn of(workspace: &Workspace, client: &Client) -> Result<Upstream> {
        let opened = workspace
            .settings()?
            .light
            .map(|settings| LightNode::open(workspace, &settings, client))
            .transpose()
            .map_err(|reason| Error::Settings {
                path: workspace.settings_file(),
                reason,
            })?;
        Ok(Upstream {
            client: client.clone(),
            light: opened.map(Arc::new),
        })
    }

    fn sources(&self) -> Vec<Client> {
        match &self.light {
            Some(light) => light.sources().to_vec(),
            None => vec![self.client.clone()],
        }
    }
}

pub async fn serve_as_halo_node<E: commonware_runtime::Metrics>(
    context: &E,
    key: PrivateKey,
    station: Arc<Station>,
    upstream: Upstream,
    udp: std::net::UdpSocket,
    relay_key: &[u8],
    relay_halo: String,
) -> Result<()> {
    let relay = PublicKey::decode(relay_key)
        .map_err(|error| Error::Address(format!("--relay-key: {error}")))?;
    let config = halo::Config {
        egress_bytes_per_sec: None,
        udp: udp.into(),
        queues: halo::Queues::default(),
        reach: halo::Https::shared(),
    };
    let halo = Halo::start(context, key.clone(), config)
        .map_err(|error| Error::Address(format!("--halo: {error}")))?;
    let streams = Arc::new(halo.plane().streams(LANE, 0)?);
    tokio::spawn(crate::egress::read::relayed(
        streams.clone(),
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
    let mut linked = halo.link_changes(&relay);
    halo.seat([Seat {
        key: relay,
        halo: Some(relay_halo),
        https: None,
        validator: true,
    }]);
    let mut block_time = None;
    let mut lost: u64 = 0;
    let mut attempts: u64 = 0;
    loop {
        let client = &sources[attempts as usize % sources.len()];
        let heard = server.heard.clone();
        let round = serve_round(
            &halo,
            &streams,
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
        match block_time {
            Some(block_time) => {
                let backoff = block_time.saturating_mul(blocks_before_the_next_round(attempts));
                tokio::select! {
                    () = tokio::time::sleep(backoff) => {}
                    _ = linked.changed() => {}
                }
            }
            None => {
                let _ = linked.changed().await;
            }
        }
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
        Err(error) => error,
    }
}

async fn silent<T, S: Stream<Item = Result<T>> + Unpin>(
    mut blocks: S,
    heard: &AtomicU64,
    wait: u64,
) -> Error {
    let mut last = heard.load(Ordering::Relaxed);
    let mut quiet = 0;
    while let Some(block) = blocks.next().await {
        if let Err(error) = block {
            return error;
        }
        let now = heard.load(Ordering::Relaxed);
        quiet = if now == last { quiet + 1 } else { 0 };
        last = now;
        if quiet >= wait {
            return Error::Silent(quiet);
        }
    }
    Error::Closed
}

async fn serve_round(
    halo: &Halo,
    streams: &halo::Streams<Arc<halo::Links>>,
    server: &mut Server,
    client: &Client,
    block_time: &mut Option<Duration>,
    lost: &mut u64,
) -> Result<()> {
    let status = client.status().await?;
    *block_time = Some(Duration::from_millis(status.block_time_ms));
    let listing = status
        .roles
        .bound(role::HALO)
        .cloned()
        .map_err(Error::Refused)?;
    let mut relisted = client.changes(&listing).await?;
    let seating = seating(client, &server.key, &status).await?;
    let proven = server.proven_validators()?;
    let relays: Vec<PublicKey> = seating
        .seats
        .iter()
        .filter(|seat| seat.validator)
        .filter(|seat| vouched::relayable(proven.as_deref(), &server.distrusted, &seat.key))
        .map(|seat| seat.key.clone())
        .collect();
    halo.seat(seating.seats);
    halo.plane().lanes(seating.lanes);
    let order: Vec<PublicKey> = halo
        .members()
        .candidates(halo.me(), None, false)
        .into_iter()
        .filter(|key| relays.contains(key))
        .collect();
    let mut served = false;
    let mut unlisted = false;
    let mut unreached = Vec::new();
    for relay in order {
        let stream = match streams.open(&relay, Class::Member, &[]).await {
            Ok(stream) => stream,
            Err(error) => {
                unlisted = matches!(error, halo::Error::NoLane(_));
                let reason = if unlisted { "no_lane" } else { "unreachable" };
                tracing::debug!(
                    target: TARGET,
                    event = "egress_relay_unreached",
                    %relay,
                    %error,
                    reason,
                    "the halo node could not open the egress lane to a relay node"
                );
                if unlisted {
                    break;
                }
                unreached.push(format!("{relay}: {error}"));
                continue;
            }
        };
        server.relay = Some(relay.clone());
        let heard = server.session(stream).await;
        *lost = if server.took { 1 } else { *lost + 1 };
        if lost.is_power_of_two() {
            tracing::info!(
                target: TARGET,
                event = "egress_relay_lost",
                %relay,
                heard,
                attempts = *lost,
                "the halo node lost its relay node; it tries the next"
            );
        }
        served |= heard;
    }
    if unlisted {
        let _ = relisted.next().await;
        return Ok(());
    }
    drop(relisted);
    if !served {
        return Err(Error::Unrelayed(unreached.join("; ")));
    }
    next_block(client).await
}

struct Server {
    key: PrivateKey,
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
}

impl Server {
    fn new(key: PrivateKey, station: Arc<Station>) -> Server {
        let (answers, answered) = mpsc::unbounded();
        let (forged, forgeries) = mpsc::unbounded();
        let reloads = station.subscribe();
        let desk = Desk::new(station.current().served());
        Server {
            key,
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
        }
    }

    fn proven_validators(&self) -> Result<Option<Vec<Vec<u8>>>> {
        let trusted = self.light.as_ref().map(|light| light.trusted());
        let trusted = trusted.transpose().map_err(Error::Setup)?;
        Ok(trusted.map(|trust| trust.validators))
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
                        let served = self.reloads.borrow_and_update().served();
                        self.desk.want(served);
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
                member,
            } => {
                if self.role.as_ref() != Some(&role) {
                    let served = self.station.current().served();
                    self.calls.renew(&mut self.desk, served);
                    self.role = Some(role);
                }
                self.clock.send_replace(Clock {
                    tip: tip.height,
                    expiries: expiries.into_iter().collect(),
                });
                self.tip = Some(tip);
                let steps = self.desk.read(Reading {
                    assigned,
                    serving,
                    member,
                });
                self.steps(steps, link).await;
                locked(&self.bodies).clear();
            }
            ToBox::Unbound => {
                if self.role.take().is_some() {
                    let served = self.station.current().served();
                    self.calls.renew(&mut self.desk, served);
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
            role,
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
    role: &'a ProgramId,
}

impl<W: AsyncWrite + Unpin + Send> Window for Remote<'_, W> {
    type Call = AbortHandle;

    fn call(&self, row: RequestRow) -> AbortHandle {
        let relayed = locked(self.bodies).remove(&row.id);
        let light = self.light.cloned();
        let vouching = self.vouchers.zip(self.relay);
        let vouching = vouching.map(|(vouchers, relay)| (vouchers, relay.clone(), row.clone()));
        let serving = self.serving.clone();
        let answers = self.answers.clone();
        let network = self.network.to_owned();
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
                heard: self.light.map_or(0, |light| light.tip()),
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
        if let Err(refusal) = node::admissible(frame.clone(), self.network.as_bytes()) {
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
            Ok(verdict) => verdict.sent(frame),
            Err(_) => Sent::Untaken,
        }
    }
}

#[cfg(test)]
mod tests;
