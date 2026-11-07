//! The crosspond relay over halo's `ducktape/crosspond` lane. To each linked network this node
//! carries what its own network owes it (proven packets with the low-water mark and the header
//! they are proven under, proven acks), and it lands on its own chain what that network's relay carries here.
use crate::DescriptorChain as _;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use abi::role;
use abi::role::crosspond::{
    Header, Link, Op, Packet, Proven, ProvenLow, Query, Receipt, Reply, low_key, settled_key,
};
use abi::{NetworkId, Origin, ProgramId, Refusal, Scan, reason};
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::DecodeExt as _;
use commonware_cryptography::Digestible as _;
use commonware_cryptography::ed25519::PublicKey;
use commonware_runtime::Handle;
use consensus::MarshalMailbox;
use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use halo::{Carried, Class, Inbound, Links, Paced, Seat};
use host::{ANCHOR_WINDOW, Layer};
use node::{BLOCK_BYTES, Block, Frame, Preconfirm, Source};
use state::Serving;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

use crate::crosspond::{self as records, Asked, Closed, Unbuilt};
use crate::egress::config::Peer;
use crate::view::View;
use crate::wire::{TxAsk, TxRef};
use crate::{Context, Daemon, Error};

pub const LANE: &str = "ducktape/crosspond";
const BACKLOG: usize = 16;
const TARGET: &str = "ducktape::crosspond";

type Streams = halo::Streams<Arc<Links>>;
type Stream = Paced<Carried>;

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub(crate) enum Ask {
    Link,
    Outbound,
    Land(Box<Op>),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub(crate) enum Told {
    Link(Option<Link>),
    Outbound(Vec<u64>),
    Landed(Result<(), Refusal>),
}

enum Stop {
    Failed(String),
    Unreached(String),
    Unclosed(u64),
}

enum Landed {
    Applied,
    Refused(Refusal),
}

#[derive(Default)]
struct Owed {
    after: u64,
    acked_below: u64,
}

#[derive(Default)]
struct Turns {
    idle: BTreeMap<NetworkId, Owed>,
    busy: BTreeSet<NetworkId>,
}

impl Turns {
    fn take(&mut self, link: NetworkId, tip: u64) -> Option<Owed> {
        if self.busy.contains(&link) {
            return None;
        }
        let state = self.idle.remove(&link).unwrap_or_default();
        if tip < state.after {
            self.idle.insert(link, state);
            return None;
        }
        self.busy.insert(link);
        Some(state)
    }

    fn put(&mut self, link: NetworkId, state: Owed) {
        self.busy.remove(&link);
        self.idle.insert(link, state);
    }
}

struct Round {
    name: String,
    link: NetworkId,
    trusted: Vec<Vec<u8>>,
    links: Arc<[NetworkId]>,
    state: Owed,
}

pub fn spawn<E: Context>(daemon: Arc<Daemon<E>>, anchors: Option<MarshalMailbox>) -> Handle<()> {
    daemon
        .context
        .child("crosspond")
        .spawn(move |_| work(daemon, anchors))
}

async fn work<E: Context>(daemon: Arc<Daemon<E>>, anchors: Option<MarshalMailbox>) {
    let streams = match daemon.halo.plane().streams(LANE, BACKLOG) {
        Ok(streams) => streams,
        Err(taken) => {
            tracing::warn!(target: TARGET, event = "crosspond_unbound", %taken, "this node relays no crosspond packets");
            return;
        }
    };
    let mut down = daemon.shutdown.subscribe();
    let relayed = futures::future::join(
        serving(&daemon, &streams),
        relaying(&daemon, anchors.as_ref(), &streams),
    );
    tokio::select! {
        _ = relayed => {}
        _ = down.wait_for(|down| *down) => {}
    }
}

async fn relaying<E: Context>(
    daemon: &Arc<Daemon<E>>,
    anchors: Option<&MarshalMailbox>,
    streams: &Streams,
) {
    let mut tips = daemon.tips.subscribe();
    let mut turns = Turns::default();
    let mut rounds = FuturesUnordered::new();
    loop {
        tokio::select! {
            changed = tips.changed() => {
                if changed.is_err() {
                    return;
                }
                let tip = *tips.borrow_and_update();
                let peers = daemon.egress.crosspond();
                let rows = linked(daemon, &peers).await;
                daemon.halo.peer(seats(&peers, &rows));
                let Some(anchors) = anchors else {
                    continue;
                };
                let links: Arc<[NetworkId]> = peers.values().map(|peer| peer.network).collect();
                for (name, row) in rows.into_iter().filter(|(_, row)| !row.closed) {
                    let Some(peer) = peers.get(&name) else {
                        continue;
                    };
                    let Some(state) = turns.take(peer.network, tip) else {
                        continue;
                    };
                    let round = Round {
                        name,
                        link: peer.network,
                        trusted: row.validators,
                        links: links.clone(),
                        state,
                    };
                    rounds.push(relay(daemon, anchors, streams, round));
                }
            }
            Some((round, ended)) = rounds.next(), if !rounds.is_empty() => {
                let Round { name, link, mut state, .. } = round;
                match ended {
                    Ok(()) => {}
                    Err(Stop::Unclosed(height)) => state.after = height,
                    Err(Stop::Failed(reason) | Stop::Unreached(reason)) => {
                        tracing::debug!(target: TARGET, event = "crosspond_unrelayed", link = name, %reason, "the relay to a linked network did not finish; it tries again at the next block");
                    }
                }
                turns.put(link, state);
            }
        }
    }
}

async fn relay<E: Context>(
    daemon: &Arc<Daemon<E>>,
    anchors: &MarshalMailbox,
    streams: &Streams,
    mut round: Round,
) -> (Round, Result<(), Stop>) {
    let pusher = Pusher {
        daemon,
        anchors,
        streams,
        name: &round.name,
        link: round.link,
        trusted: &round.trusted,
        links: &round.links,
    };
    let ended = pusher.round(&mut round.state).await;
    (round, ended)
}

async fn linked<E: Context>(
    daemon: &Daemon<E>,
    peers: &BTreeMap<String, Peer>,
) -> BTreeMap<String, Link> {
    let mut rows = BTreeMap::new();
    for (name, peer) in peers {
        let asked = asked(
            daemon,
            &Query::Link {
                network: peer.network,
            },
        )
        .await;
        if let Ok(Reply::Link(Some(row))) = asked {
            rows.insert(name.clone(), row);
        }
    }
    rows
}

pub(crate) fn seats(peers: &BTreeMap<String, Peer>, rows: &BTreeMap<String, Link>) -> Vec<Seat> {
    let mut seats = Vec::new();
    for (name, row) in rows.iter().filter(|(_, row)| !row.closed) {
        let Some(peer) = peers.get(name) else {
            continue;
        };
        for key in &row.validators {
            let Ok(key) = PublicKey::decode(key.as_slice()) else {
                continue;
            };
            seats.push(Seat {
                key,
                halo: peer.halo.clone(),
                https: peer.https.clone(),
                validator: false,
            });
        }
    }
    seats
}

pub(crate) fn admits(row: Option<&Link>, key: &[u8]) -> bool {
    row.is_some_and(|row| !row.closed && row.validators.iter().any(|trusted| trusted == key))
}

pub(crate) fn landable(op: &Op, link: &NetworkId) -> bool {
    match op {
        Op::Header { from, .. } | Op::DeliverProven { from, .. } | Op::Acked { from, .. } => {
            from == link
        }
        Op::Open { .. }
        | Op::Repin { .. }
        | Op::Close { .. }
        | Op::Port { .. }
        | Op::Hold { .. }
        | Op::Send { .. }
        | Op::SendFor { .. } => false,
    }
}

async fn serving<E: Context>(daemon: &Arc<Daemon<E>>, streams: &Streams) {
    let mut served = tokio::task::JoinSet::new();
    while let Some(inbound) = streams.accept().await {
        while served.try_join_next().is_some() {}
        served.spawn(serve(daemon.clone(), inbound));
    }
}

async fn serve<E: Context>(daemon: Arc<Daemon<E>>, inbound: Inbound<Carried>) {
    let Inbound {
        from,
        meta,
        mut stream,
        ..
    } = inbound;
    let Ok(link) = NetworkId::try_from(meta.as_slice()) else {
        return;
    };
    let key = from.as_ref().to_vec();
    while let Ok(Some(ask)) = read::<_, Ask>(&mut stream).await {
        let Ok(Reply::Link(row)) = asked(&daemon, &Query::Link { network: link }).await else {
            return;
        };
        if !admits(row.as_ref(), &key) {
            tracing::debug!(target: TARGET, event = "crosspond_refused", %from, reason = "untrusted", "a key the link does not trust asked the crosspond lane");
            return;
        }
        let told = match ask {
            Ask::Link => Told::Link(row),
            Ask::Outbound => match asked(&daemon, &Query::Outbound { to: link, after: 0 }).await {
                Ok(Reply::Outbound(packets)) => {
                    Told::Outbound(packets.iter().map(|packet| packet.seq).collect())
                }
                _ => return,
            },
            Ask::Land(op) => Told::Landed(land(&daemon, &link, *op).await),
        };
        if write(&mut stream, &told).await.is_err() {
            return;
        }
    }
}

async fn asked<E: Context>(daemon: &Daemon<E>, query: &Query) -> Result<Reply, Refusal> {
    let view = daemon.view().map_err(unread)?;
    let program = crosspond(&view)?;
    let answer = view
        .source()
        .query(
            Layer::Confirmed,
            daemon.now(),
            Origin::System,
            &program,
            abi::encode(query),
        )
        .await
        .map_err(|error| Refusal::new(reason::UNSUPPORTED, error.to_string()))??;
    abi::decode(&answer)
}

fn crosspond<E: Context>(view: &View<E>) -> Result<ProgramId, Refusal> {
    view.source()
        .roles()
        .get(role::CROSSPOND)
        .cloned()
        .ok_or_else(|| {
            Refusal::new(
                reason::NOT_FOUND,
                format!(
                    "this network binds no program to its {} role",
                    role::CROSSPOND
                ),
            )
        })
}

async fn land<E: Context>(daemon: &Daemon<E>, link: &NetworkId, op: Op) -> Result<(), Refusal> {
    if !landable(&op, link) {
        return Err(Refusal::new(
            reason::UNAUTHORIZED,
            "a linked network's relay lands its own headers, deliveries and acks, and nothing else",
        ));
    }
    let frame = {
        let view = daemon.view().map_err(unread)?;
        let program = crosspond(&view)?;
        Frame::sign(
            &daemon.key,
            &daemon.descriptor.id(),
            view.tip(),
            None,
            &program,
            abi::encode(&op),
        )
    };
    let submission = frame.body.submission();
    let id = submission.id();
    let last = submission.anchor.height + ANCHOR_WINDOW;
    let mut tips = daemon.tips.subscribe();
    daemon
        .submit(frame.encode(), Source::Client, Preconfirm::Off)
        .await
        .map_err(unread)??;
    loop {
        let height = *tips.borrow_and_update();
        let ask = TxAsk {
            tx: TxRef::Hash(id),
            most: 0,
        };
        let receipt = daemon
            .tx(ask)
            .await
            .map_err(unread)?
            .and_then(|located| located.tx.receipt);
        if let Some(receipt) = receipt {
            return match receipt.outcome {
                abi::Outcome::Applied { .. } => Ok(()),
                abi::Outcome::Rejected(refusal) => Err(refusal),
            };
        }
        if height >= last {
            return Err(Refusal::new(
                reason::ANCHOR,
                "the relayed frame did not land before its anchor aged out",
            ));
        }
        if tips.changed().await.is_err() {
            return Err(Refusal::new(reason::UNSUPPORTED, "this node stopped"));
        }
    }
}

struct Pusher<'a, E: Context> {
    daemon: &'a Arc<Daemon<E>>,
    anchors: &'a MarshalMailbox,
    streams: &'a Streams,
    name: &'a str,
    link: NetworkId,
    trusted: &'a [Vec<u8>],
    links: &'a [NetworkId],
}

impl<E: Context> Pusher<'_, E> {
    async fn round(&self, state: &mut Owed) -> Result<(), Stop> {
        let view = self.daemon.view().map_err(stopped)?;
        let program = crosspond(&view).map_err(failed)?;
        let owed = self.owed().await?;
        let fresh = self.settled(state).await?;
        if owed.is_empty() && fresh.is_empty() {
            return Ok(());
        }
        let mut there = self.open().await?;
        let here = self.daemon.descriptor.genesis_block().digest().0;
        let row = there.link().await?;
        let lowest = owed.first().map_or(0, |packet| packet.seq);
        let next_in = row.as_ref().map_or(lowest, |row| row.next_in);
        let unsent: Vec<Packet> = owed
            .iter()
            .filter(|packet| packet.seq >= next_in)
            .cloned()
            .collect();
        let mut held = row.as_ref().and_then(|row| row.header);
        let serving = |program: &str| view.sync().serving(program).cloned();
        if !unsent.is_empty() {
            let (closed, first) = self.covering(&serving, &program, &unsent, held).await?;
            let stepping = row.as_ref().is_none_or(|row| row.trusted < closed.epoch);
            if stepping {
                self.header(&mut there, &here, row.as_ref(), &closed)
                    .await?;
            }
            let header = self.riding(&here, &closed, &first).await?;
            if header.is_none() && !stepping {
                self.header(&mut there, &here, row.as_ref(), &closed)
                    .await?;
            }
            held = Some(closed.height);
            let low = self.low(&view, &serving, &closed, &program).await?;
            let prover = Prover {
                serving: &serving,
                closed: &closed,
                program: &program,
            };
            let rest = unsent.into_iter().skip(1);
            let op = packed(self.daemon, &here, header, low, first, rest, &prover).await?;
            if let Landed::Refused(refusal) = there.land(op).await? {
                return Err(Stop::Failed(sentence(&refusal)));
            }
        }
        if !fresh.is_empty() {
            let still: BTreeSet<u64> = there.outbound().await?.into_iter().collect();
            let newest = fresh.last().copied().unwrap_or_default();
            state.acked_below = still.first().copied().unwrap_or(newest + 1);
            let seqs: Vec<u64> = fresh
                .into_iter()
                .filter(|seq| still.contains(seq))
                .collect();
            if !seqs.is_empty() {
                let rows =
                    settled_rows(&view, &program, &self.link, &seqs).map_err(Stop::Failed)?;
                let asked = Asked {
                    program: &program,
                    rows,
                };
                let acked = records::acked(&self.daemon.crosspond, &serving, asked)
                    .await
                    .map_err(|unbuilt| Stop::Failed(unbuilt.to_string()))?;
                let op = self.fitted(&here, acked)?;
                if let Landed::Refused(refusal) = there.land(op).await? {
                    return Err(Stop::Failed(sentence(&refusal)));
                }
            }
        }
        if let Some(height) = held {
            let links = self.links.iter().copied();
            if let Err(error) = self.daemon.crosspond.held(self.link, height, links) {
                tracing::warn!(target: TARGET, event = "closes_kept", height, %error, "this node keeps the close records below height {height}: dropping them failed");
            }
        }
        Ok(())
    }

    async fn open(&self) -> Result<There<'_, Stream>, Stop> {
        let mut reasons = Vec::new();
        for key in self.trusted {
            let Ok(key) = PublicKey::decode(key.as_slice()) else {
                continue;
            };
            let here = self.daemon.descriptor.genesis_block().digest().0;
            match self.streams.open(&key, Class::Member, &here).await {
                Ok(stream) => {
                    return Ok(There {
                        name: self.name,
                        stream,
                    });
                }
                Err(error) => reasons.push(format!("{key}: {error}")),
            }
        }
        Err(Stop::Unreached(format!(
            "no validator {} trusts was reached: {}",
            self.name,
            reasons.join("; ")
        )))
    }

    async fn owed(&self) -> Result<Vec<Packet>, Stop> {
        let asked = Query::Outbound {
            to: self.link,
            after: 0,
        };
        match asked_here(self.daemon, &asked).await? {
            Reply::Outbound(packets) => Ok(packets),
            _ => Err(Stop::Failed(
                "crosspond answered Outbound with something else".into(),
            )),
        }
    }

    async fn settled(&self, state: &Owed) -> Result<Vec<u64>, Stop> {
        let asked = Query::Receipts {
            from: self.link,
            after: state.acked_below.saturating_sub(1),
        };
        let receipts = match asked_here(self.daemon, &asked).await? {
            Reply::Receipts(receipts) => receipts,
            _ => {
                return Err(Stop::Failed(
                    "crosspond answered Receipts with something else".into(),
                ));
            }
        };
        Ok(fresh(&receipts, state.acked_below))
    }

    async fn low<F>(
        &self,
        view: &View<E>,
        serving: &F,
        closed: &Closed,
        program: &str,
    ) -> Result<Option<ProvenLow>, Stop>
    where
        F: Fn(&str) -> Option<Arc<Serving<E>>>,
    {
        let mut prefix = low_key(&self.link, 0);
        prefix.truncate(prefix.len() - size_of::<u64>());
        let rows = view
            .source()
            .view(Layer::Confirmed)
            .scan(program, &Scan::prefix(&prefix))
            .map_err(|error| Stop::Failed(error.to_string()))?;
        let newest = rows.iter().rev().find_map(|row| {
            let n = row.key.strip_prefix(prefix.as_slice())?;
            Some(u64::from_be_bytes(n.try_into().ok()?))
        });
        let Some(n) = newest else {
            return Ok(None);
        };
        records::low(serving, closed, program, &self.link, n)
            .await
            .map_err(|unbuilt| Stop::Failed(unbuilt.to_string()))
    }

    fn fitted(&self, here: &NetworkId, mut acked: abi::role::crosspond::Acked) -> Result<Op, Stop> {
        let op = |acked: abi::role::crosspond::Acked| Op::Acked { from: *here, acked };
        while !carried(self.daemon, &op(acked.clone())) {
            if acked.acks.pop().is_none() {
                return Err(Stop::Failed(
                    "the header of the acks is past what one frame carries".to_owned(),
                ));
            }
        }
        Ok(op(acked))
    }

    async fn covering<F>(
        &self,
        serving: &F,
        program: &str,
        unsent: &[Packet],
        held: Option<u64>,
    ) -> Result<(Arc<Closed>, Proven), Stop>
    where
        F: Fn(&str) -> Option<Arc<Serving<E>>>,
    {
        let tip = *self.daemon.tips.borrow();
        let Some(first) = unsent.first() else {
            return Err(Stop::Unclosed(tip));
        };
        for closed in self.daemon.crosspond.newest_first() {
            let older = held.is_some_and(|held| closed.height < held);
            if older {
                break;
            }
            let unfinal = tip <= closed.height;
            if unfinal {
                continue;
            }
            let prover = Prover {
                serving,
                closed: &closed,
                program,
            };
            if let Some(proven) = prover.prove(first.clone()).await? {
                return Ok((closed, proven));
            }
        }
        Err(Stop::Unclosed(tip + 1))
    }

    async fn header(
        &self,
        there: &mut There<'_, Stream>,
        here: &NetworkId,
        row: Option<&Link>,
        closed: &Closed,
    ) -> Result<(), Stop> {
        let held = row.and_then(|row| row.header);
        if held == Some(closed.height) {
            return Ok(());
        }
        let refusal = match self.land_header(there, here, closed).await? {
            Landed::Applied => return Ok(()),
            Landed::Refused(refusal) => refusal,
        };
        let one_third = refusal.reason == reason::NOT_YET;
        let Some(row) = row.filter(|_| one_third) else {
            return Err(Stop::Failed(sentence(&refusal)));
        };
        for epoch in row.trusted.saturating_add(1)..closed.epoch {
            let Some(between) = self.daemon.crosspond.of(epoch) else {
                continue;
            };
            if let Landed::Refused(refusal) = self.land_header(there, here, &between).await? {
                return Err(Stop::Failed(sentence(&refusal)));
            }
        }
        match self.land_header(there, here, closed).await? {
            Landed::Applied => Ok(()),
            Landed::Refused(refusal) => Err(Stop::Failed(sentence(&refusal))),
        }
    }

    async fn riding(
        &self,
        here: &NetworkId,
        closed: &Closed,
        first: &Proven,
    ) -> Result<Option<Header>, Stop> {
        let header = self.built(closed).await?;
        let alone = Op::DeliverProven {
            from: *here,
            height: closed.height,
            header: Some(header.clone()),
            low: None,
            packets: vec![first.clone()],
        };
        Ok(carried(self.daemon, &alone).then_some(header))
    }

    async fn built(&self, closed: &Closed) -> Result<Header, Stop> {
        let view = self.daemon.view().map_err(stopped)?;
        let program = crosspond(&view).map_err(failed)?;
        let serving = |program: &str| view.sync().serving(program).cloned();
        let opened = self.daemon.crosspond.opening(closed.height);
        let epoch_close = self.daemon.network.closes_an_epoch(closed.height);
        let built = match opened {
            Some(opened) => records::header_of(&serving, closed, &opened, &program).await,
            None if epoch_close => records::header(self.anchors, serving, closed, &program).await,
            None => Err(records::Unbuilt::Unopened),
        };
        built.map_err(|unbuilt| Stop::Failed(unbuilt.to_string()))
    }

    async fn land_header(
        &self,
        there: &mut There<'_, Stream>,
        here: &NetworkId,
        closed: &Closed,
    ) -> Result<Landed, Stop> {
        let header = self.built(closed).await?;
        there
            .land(Op::Header {
                from: *here,
                header,
            })
            .await
    }
}

pub(crate) fn fresh(receipts: &[Receipt], acked_below: u64) -> Vec<u64> {
    receipts
        .iter()
        .filter(|receipt| receipt.result.is_some() && receipt.seq >= acked_below)
        .map(|receipt| receipt.seq)
        .collect()
}

async fn asked_here<E: Context>(daemon: &Daemon<E>, query: &Query) -> Result<Reply, Stop> {
    asked(daemon, query).await.map_err(failed)
}

fn carried<E: Context>(daemon: &Daemon<E>, op: &Op) -> bool {
    let widest = host::Tip {
        height: u64::MAX - 1,
        id: [0; 32],
    };
    let target = "p".repeat(abi::role::crosspond::PROGRAM_ID);
    let frame = Frame::sign(
        &daemon.key,
        &daemon.descriptor.id(),
        widest,
        None,
        &target,
        abi::encode(op),
    );
    Block::carries(&frame.encode())
}

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

fn settled_rows<E: Context>(
    view: &View<E>,
    program: &str,
    from: &NetworkId,
    seqs: &[u64],
) -> Result<Rows, String> {
    let state = view.source().view(Layer::Confirmed);
    let mut rows = Vec::new();
    for seq in seqs {
        let key = settled_key(from, *seq);
        let value = state
            .get(program, &key)
            .map_err(|error| error.to_string())?;
        if let Some(value) = value {
            rows.push((key, value));
        }
    }
    Ok(rows)
}

struct There<'a, S> {
    name: &'a str,
    stream: S,
}

impl<S: AsyncRead + AsyncWrite + Unpin> There<'_, S> {
    async fn ask(&mut self, ask: &Ask) -> Result<Told, Stop> {
        let unreached = |error: std::io::Error| {
            Stop::Unreached(format!("{} was not reached: {error}", self.name))
        };
        write(&mut self.stream, ask).await.map_err(unreached)?;
        match read(&mut self.stream).await {
            Ok(Some(told)) => Ok(told),
            Ok(None) => Err(Stop::Unreached(format!("{} closed the lane", self.name))),
            Err(error) => Err(unreached(error)),
        }
    }

    async fn link(&mut self) -> Result<Option<Link>, Stop> {
        match self.ask(&Ask::Link).await? {
            Told::Link(row) => Ok(row),
            _ => Err(Stop::Failed(format!(
                "{} answered Link with something else",
                self.name
            ))),
        }
    }

    async fn outbound(&mut self) -> Result<Vec<u64>, Stop> {
        match self.ask(&Ask::Outbound).await? {
            Told::Outbound(seqs) => Ok(seqs),
            _ => Err(Stop::Failed(format!(
                "{} answered Outbound with something else",
                self.name
            ))),
        }
    }

    async fn land(&mut self, op: Op) -> Result<Landed, Stop> {
        match self.ask(&Ask::Land(Box::new(op))).await? {
            Told::Landed(Ok(())) => Ok(Landed::Applied),
            Told::Landed(Err(refusal)) => Ok(Landed::Refused(refusal)),
            _ => Err(Stop::Failed(format!(
                "{} answered a landing with something else",
                self.name
            ))),
        }
    }
}

pub(crate) async fn write<S: AsyncWrite + Unpin, T: BorshSerialize>(
    stream: &mut S,
    value: &T,
) -> std::io::Result<()> {
    let body = borsh::to_vec(value)?;
    let len = u32::try_from(body.len()).map_err(std::io::Error::other)?;
    stream.write_all(&len.to_le_bytes()).await?;
    stream.write_all(&body).await?;
    stream.flush().await
}

pub(crate) async fn read<S: AsyncRead + Unpin, T: BorshDeserialize>(
    stream: &mut S,
) -> std::io::Result<Option<T>> {
    let mut len = [0u8; 4];
    match stream.read_exact(&mut len).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let len = u32::from_le_bytes(len) as usize;
    let oversized = len > 2 * BLOCK_BYTES;
    if oversized {
        return Err(std::io::Error::other(format!(
            "a message of {len} bytes is past two blocks"
        )));
    }
    let mut body = vec![0; len];
    stream.read_exact(&mut body).await?;
    borsh::from_slice(&body).map(Some)
}

struct Prover<'a, F> {
    serving: &'a F,
    closed: &'a Closed,
    program: &'a str,
}

impl<F> Prover<'_, F> {
    async fn prove<E: Context>(&self, packet: Packet) -> Result<Option<Proven>, Stop>
    where
        F: Fn(&str) -> Option<Arc<Serving<E>>>,
    {
        match records::proven(self.serving, self.closed, self.program, packet).await {
            Ok(proven) => Ok(Some(proven)),
            Err(Unbuilt::Unproven { .. }) => Ok(None),
            Err(unbuilt) => Err(Stop::Failed(unbuilt.to_string())),
        }
    }
}

async fn packed<E: Context, F>(
    daemon: &Daemon<E>,
    here: &NetworkId,
    header: Option<Header>,
    low: Option<ProvenLow>,
    first: Proven,
    mut rest: impl Iterator<Item = Packet>,
    prover: &Prover<'_, F>,
) -> Result<Op, Stop>
where
    F: Fn(&str) -> Option<Arc<Serving<E>>>,
{
    let deliver = |low: Option<ProvenLow>, packets: Vec<Proven>| Op::DeliverProven {
        from: *here,
        height: prover.closed.height,
        header: header.clone(),
        low,
        packets,
    };
    let fits = |op: &Op| carried(daemon, op);
    let low = low.filter(|low| fits(&deliver(Some(low.clone()), vec![first.clone()])));
    let mut packets = Vec::new();
    let mut next = Some(first);
    while let Some(proven) = next.take() {
        packets.push(proven);
        if !fits(&deliver(low.clone(), packets.clone())) {
            packets.pop();
            break;
        }
        let Some(packet) = rest.next() else {
            break;
        };
        next = prover.prove(packet).await?;
    }
    if packets.is_empty() {
        return Err(Stop::Failed(
            "one packet with its proof is past what one frame carries".to_owned(),
        ));
    }
    Ok(deliver(low, packets))
}

fn sentence(refusal: &Refusal) -> String {
    format!("{}: {}", refusal.reason, refusal.sentence)
}

fn failed(refusal: Refusal) -> Stop {
    Stop::Failed(sentence(&refusal))
}

fn stopped(error: Error) -> Stop {
    Stop::Failed(format!("this node cannot read its state: {error}"))
}

fn unread(error: Error) -> Refusal {
    Refusal::new(
        reason::UNSUPPORTED,
        format!("this node cannot read its state: {error}"),
    )
}

#[cfg(test)]
mod tests;
