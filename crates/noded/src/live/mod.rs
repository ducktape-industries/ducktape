//! The live relay: desktop clients publish and subscribe to tracks through the node, off
//! consensus, over QUIC on the relay's own UDP socket (`run --live`) or a websocket on the http
//! port. A session proves its seated key, acts as the account the identity role answers for it,
//! and does in a room what the room's program granted it. Objects fan out to every local
//! subscriber and, over halo's live lane, to every node with a subscriber of its own.

mod backlog;
mod grants;
mod groups;
mod lane;
mod said;
mod session;
mod table;
#[cfg(test)]
mod tests;
mod tracks;

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Weak};
use std::time::Duration;

use abi::ProgramId;
use abi::live::Grant;
use abi::session::Session;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_runtime::telemetry::metrics::raw::{Counter, Gauge};
use connections::Held;
use connections::http::Socket;
use halo::{Halo, Links, Medium};
use host::{Applied, Written};
use keyscheme::KeyScheme;
use live_wire::{
    ALPN, Account, CARRIED_NAMESPACE, Challenge, Code, Control, Hello, IDLE, KEEP_ALIVE, LaneMeta,
    Proof, RequestId, Speaker, carried_preimage,
};
use tokio::runtime::Handle;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::JoinSet;

use crate::turns::{Asker, Turns};
pub use grants::{Chain, Leaders};
use grants::{Found, Grants, Moves, Rows, Stamp, Whose};
use said::{Borne, Judged, Said, proven as proven_speaker};
use session::{Carry, Link, Sent};
pub use session::{Inbound, Local, Out, ws_upgrade};
use table::{Dirty, Event, Table};
use tracks::{Ask, GoingAway, Recheck, SessionId, State};

/// The relay's share of the node's load settings (`LoadConfig`, each a `run` flag): how much
/// waits where before a client or a peer is held back, and the one clock no event ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// Inbound events waiting for one session's loop; a reader waits when it is full, so the
    /// transport's flow control holds the publisher back.
    pub session_inbound: NonZeroUsize,
    /// Control messages and stream objects waiting for one session's connection; a session this
    /// far behind is closed rather than fed from a growing queue.
    pub session_outbound: NonZeroUsize,
    /// Objects queued per group stream before its writer, to a client or to a peer; past it the
    /// group is dropped short.
    pub group_queue: NonZeroUsize,
    /// Control items waiting for one peer's lane writer; past it the writer is dropped and the
    /// peer resynced, and the other peers are none the slower.
    pub peer_queue: NonZeroUsize,
    /// Lane datagrams waiting per peer; past it the oldest is dropped.
    pub lane_per_sender: NonZeroUsize,
    /// How long a closed session's last message (a refusal, a GoAway) gets to reach the client
    /// before the connection is closed under it. A clock, not an event: the writer waits for
    /// the client's acknowledgement, which a client whose receive window is full never sends,
    /// while keep-alive holds its connection open.
    pub linger: Duration,
}

impl Default for Config {
    fn default() -> Config {
        let permits = |count| NonZeroUsize::new(count).expect("nonzero");
        Config {
            session_inbound: permits(1024),
            session_outbound: permits(4096),
            group_queue: permits(256),
            peer_queue: permits(1024),
            lane_per_sender: permits(256),
            linger: Duration::from_secs(5),
        }
    }
}

/// The wait serves apps from before `GoAway` meant "until the node answers again".
const GOAWAY: Control = Control::GoAway { in_ms: 1000 };

/// The chain the relay serves: its id as namespaces spell it, its genesis digest as a hello
/// names it, the program bound to the identity role, and the one bound to the crosspond role,
/// whose links decide which carried sessions stay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub id: String,
    pub genesis: [u8; 32],
    pub identity: ProgramId,
    pub crosspond: Option<ProgramId>,
}

impl Network {
    /// `<network>#<salt>`: the name salted with the first four bytes of the genesis digest, in
    /// hex, which is how a client names a chain.
    pub fn chain_id(network: &str, genesis: &[u8; 32]) -> String {
        format!("{network}#{}", abi::hex(&genesis[..4]))
    }

    fn name_speakers(&self) -> impl Iterator<Item = &ProgramId> {
        std::iter::once(&self.identity).chain(&self.crosspond)
    }
}

pub struct Relay<E: crate::Context, M: Medium = Arc<Links>> {
    context: E,
    network: Network,
    config: Config,
    grants: Arc<Grants>,
    turns: Arc<Turns>,
    halo: Arc<Halo<M>>,
    /// The QUIC door, on its own UDP socket; `None` without `run --live`, and then clients take
    /// the websocket alone.
    door: Option<quinn::Endpoint>,
    /// This node's key, which a proof names, and which signs whom this node carries to a linked
    /// network.
    identity: PrivateKey,
    me: PublicKey,
    plane: lane::Plane<M>,
    table: mpsc::UnboundedSender<Event>,
    links: watch::Sender<()>,
    _tasks: JoinSet<()>,
}

impl<E: crate::Context, M: Medium> Relay<E, M> {
    pub(crate) fn chain_id(&self) -> &str {
        &self.network.id
    }

    /// The relay, serving `door` when one was opened (`door()`), and the websocket either way.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start(
        context: E,
        identity: PrivateKey,
        network: Network,
        chain: Arc<dyn Chain>,
        turns: Arc<Turns>,
        halo: Arc<Halo<M>>,
        door: Option<quinn::Endpoint>,
        config: Config,
        shutdown: watch::Receiver<bool>,
    ) -> Result<Arc<Relay<E, M>>, halo::Taken> {
        let me = halo.me().clone();
        let metrics = metrics(&context);
        let rechecks = Arc::new(Notify::new());
        let plane = lane::Plane::open(&halo, &config)?;
        let (begin, begun) = oneshot::channel();
        let relay = Arc::new_cyclic(|weak: &Weak<Relay<E, M>>| {
            let (table, inbox) = mpsc::unbounded_channel();
            let lanes = lane::Lanes::new(
                weak.clone(),
                halo.clone(),
                me.clone(),
                plane.clone(),
                metrics.dropped_behind.clone(),
                config,
            );
            let state = State::new(network.id.clone(), metrics.clone());
            let dropped = metrics.dropped_behind.clone();
            let mut tasks = JoinSet::new();
            tasks.spawn(Table::new(state, lanes, rechecks.clone(), dropped).run(inbox));
            tasks.spawn(running(
                weak.clone(),
                begun,
                rechecks,
                shutdown,
                door.clone(),
            ));
            Relay {
                context,
                network,
                config,
                grants: Arc::new(Grants::new(chain)),
                turns,
                halo,
                door,
                identity,
                me,
                plane,
                table,
                links: watch::channel(()).0,
                _tasks: tasks,
            }
        });
        let _ = begin.send(());
        Ok(relay)
    }

    /// A session the node opens on itself to lead a room, acting as the room program's
    /// `account`: no key proves it, and the other members take it while the sessions role names
    /// this node the room's leader. It asks and is re-checked against grants as any client is.
    pub fn open_local(self: &Arc<Self>, account: Account) -> Local {
        let (link, local) = Link::local(&self.config);
        let acting = Acting {
            account,
            speaker: Some(Speaker::Leader),
            rows: None,
            read: self.grants.stamp(),
        };
        tokio::spawn(session(Arc::downgrade(self), link, acting));
        local
    }

    async fn heard(&self, event: Event) {
        table::heard(&self.table, event).await;
    }

    fn send(&self, event: Event) {
        let _ = self.table.send(event);
    }

    fn asking<T>(&self, event: impl FnOnce(oneshot::Sender<T>) -> Event) -> oneshot::Receiver<T> {
        let (reply, answer) = oneshot::channel();
        self.send(event(reply));
        answer
    }

    pub(crate) async fn gone(&self) {
        let _ = self.asking(|reply| Event::Gone { reply }).await;
        self.links.closed().await;
    }

    async fn going_away(&self) -> bool {
        self.asking(|reply| Event::GoingAway { reply })
            .await
            .unwrap_or(true)
    }

    #[cfg(test)]
    async fn inspect<T: Send + 'static>(
        &self,
        look: impl FnOnce(&State) -> T + Send + 'static,
    ) -> Option<T> {
        let (reply, answer) = oneshot::channel();
        self.send(Event::Inspect(Box::new(move |state| {
            let _ = reply.send(look(state));
        })));
        answer.await.ok()
    }

    /// The UDP port of the QUIC door, `None` when the node opened none.
    pub fn port(&self) -> Option<u16> {
        let door = self.door.as_ref()?;
        door.local_addr().ok().map(|at| at.port())
    }

    /// A websocket on `/v1/live`: the same session over the http port.
    pub async fn serve_ws(self: Arc<Self>, socket: Socket) {
        let relay = Arc::downgrade(&self);
        let config = self.config;
        drop(self);
        serve(relay, Link::ws(socket, &config)).await;
    }

    pub fn invalidate(&self, applied: &Applied) {
        let Moved { granted, speakers } = moved(&self.network, applied);
        if !speakers.is_empty() {
            let speakers = Arc::new(speakers);
            self.grants.wrote(speakers.clone());
            self.send(Event::Wrote(speakers));
        }
        if !granted.is_empty() {
            self.grants.moved();
            self.send(Event::Moved(granted));
        }
    }

    pub fn readopted(&self) {
        self.grants.moved();
        self.grants.tell_all();
        self.send(Event::Readopted);
    }

    /// Who leads each session, as the sessions worker read the role: whom a room's leader may
    /// speak through from now on.
    pub fn led(&self, leaders: Leaders) {
        let mut moved = Dirty::default();
        for Session { program, room } in self.grants.led(leaders) {
            let namespace = format!("{}/{program}/{room}", self.network.id);
            moved.room(namespace, Whose::Everyone);
        }
        if !moved.is_empty() {
            self.send(Event::Moved(moved));
        }
    }

    /// The grant read for one request, with where the chain's counts stood before, so what a
    /// block moved while the request was decided re-reads it.
    async fn decided(&self, account: Account, namespace: &str) -> Decided {
        let read = self.grants.stamp();
        let grant = match self.grants.place(namespace).await {
            Some(place) => self.grants.grant(place.program, place.room, account).await,
            None => None,
        };
        Decided { grant, read }
    }

    fn settled(&self, read: Stamp, decided: Dirty) {
        if self.grants.moved_since(read) {
            self.send(Event::Moved(decided));
        }
    }

    /// A peer's word over the live lane: heard as far as the chain bears it out, whoever the
    /// peer is, and judged in the peer's own turn.
    async fn hears(&self, from: &PublicKey, said: Said, member: bool) {
        let read = self.grants.stamp();
        let admissible = tracks::admissible_track(&self.network.id, &said.topic.track);
        let (grants, genesis) = (self.grants.clone(), self.network.genesis);
        let (peer, voice, topic) = (from.clone(), said.voice.clone(), said.topic.clone());
        let asker = self.asked_by(from);
        let judging = asker.offload(move || {
            let authentic = voice.authentic(&genesis, &peer, member);
            let judged = || match admissible {
                true => {
                    Handle::current().block_on(borne_out(&grants, &peer, member, &voice, &topic))
                }
                false => Judged::for_good(Borne::No("inadmissible")),
            };
            authentic.then(judged)
        });
        let Ok(judged) = judging.await else {
            return;
        };
        let Some(judged) = judged else {
            tracing::debug!(target: "ducktape::live", %from, member, reason = "bad_proof", "the live lane dropped a word for an account its peer did not prove");
            return;
        };
        let of_word = Dirty::of_word(from.clone(), said.topic.clone());
        let word = Event::Said {
            from: from.clone(),
            said,
            judged,
            member,
        };
        self.heard(word).await;
        self.settled(read, of_word);
    }

    /// Whoever holds a link asks in its key's own turns. It says one word at a time on a stream and
    /// waits for each, so a word waits however many others do and is never dropped for want of room.
    fn asked_by(&self, peer: &PublicKey) -> Asker {
        self.turns.greeted().of(peer.as_ref().to_vec())
    }

    /// One control message from a client, after the handshake.
    async fn control(&self, id: SessionId, account: Account, control: Control) -> Step {
        match control {
            Control::Publish {
                request,
                track,
                mode,
                priority,
            } => {
                let ask = Ask::Publish {
                    track,
                    mode,
                    priority,
                };
                self.asked(id, account, request, ask).await
            }
            Control::Unpublish { request } => {
                self.stepped(Event::Unpublished { id, request }).await
            }
            Control::Subscribe {
                request,
                track,
                from,
            } => {
                let ask = Ask::Subscribe { track, from };
                self.asked(id, account, request, ask).await
            }
            Control::Unsubscribe { request } => {
                self.stepped(Event::Unsubscribed { id, request }).await
            }
            Control::Watch { request, namespace } => {
                let ask = Ask::Watch { namespace };
                self.asked(id, account, request, ask).await
            }
            Control::Unwatch { request } => self.stepped(Event::Unwatched { id, request }).await,
            Control::Hello(_)
            | Control::Challenge(_)
            | Control::Proof(_)
            | Control::Welcome(_)
            | Control::Published { .. }
            | Control::Subscribed { .. }
            | Control::Subscribers { .. }
            | Control::Watching { .. }
            | Control::Announce { .. }
            | Control::Ended { .. }
            | Control::Refused { .. }
            | Control::Waiting { .. }
            | Control::GoAway { .. } => Step::Close("malformed_request"),
        }
    }

    /// A publish, subscribe or watch from the client. The chain is read only for an ask the
    /// node would take: a name or namespace it refuses as malformed costs no read.
    async fn asked(&self, id: SessionId, account: Account, request: RequestId, ask: Ask) -> Step {
        let admissible = tracks::admissible_ask(&self.network.id, &ask);
        if !admissible {
            let unread = Event::Asked {
                id,
                request,
                ask,
                grant: None,
            };
            return self.stepped(unread).await;
        }
        let Decided { grant, read } = self.decided(account, ask.namespace()).await;
        let asked = Dirty::of_account(account, ask.namespace().to_owned());
        let told = Event::Asked {
            id,
            request,
            ask,
            grant,
        };
        let step = self.stepped(told).await;
        // Settled once the answer is out, so a re-check of the request comes after it.
        self.settled(read, asked);
        step
    }

    async fn stepped(&self, event: Event) -> Step {
        self.heard(event).await;
        Step::Done
    }

    /// A waiting ask asked again, on the grants a block wrote: answered as the client's own
    /// would be, unless the client withdrew it meanwhile.
    async fn asked_again(&self, id: SessionId, account: Account, request: RequestId, ask: Ask) {
        let Decided { grant, read } = self.decided(account, ask.namespace()).await;
        let asked = Dirty::of_account(account, ask.namespace().to_owned());
        self.send(Event::Admitted {
            id,
            request,
            ask,
            grant,
        });
        self.settled(read, asked);
    }
}

/// The relay's metrics, registered on the node's context.
fn metrics<E: crate::Context>(context: &E) -> tracks::Metrics {
    tracks::Metrics {
        sessions: context.register("live_sessions", "live sessions open", Gauge::default()),
        tracks: context.register(
            "live_tracks",
            "tracks published through this node",
            Gauge::default(),
        ),
        subscriptions: context.register(
            "live_subscriptions",
            "subscriptions held by live sessions",
            Gauge::default(),
        ),
        objects_in: context.register(
            "live_objects_in",
            "objects published to this node",
            Counter::default(),
        ),
        objects_out: context.register(
            "live_objects_out",
            "objects sent to subscribers",
            Counter::default(),
        ),
        bytes_out: context.register(
            "live_bytes_out",
            "object bytes sent to subscribers",
            Counter::default(),
        ),
        dropped_stale: context.register(
            "live_dropped_stale",
            "objects older than the newest held",
            Counter::default(),
        ),
        dropped_behind: context.register(
            "live_dropped_behind",
            "objects a slow session or peer did not get",
            Counter::default(),
        ),
    }
}

async fn borne_out(
    grants: &Grants,
    from: &PublicKey,
    member: bool,
    voice: &said::Voice,
    topic: &said::Topic,
) -> Judged {
    let Some(place) = grants.place(&topic.track.namespace).await else {
        return Judged::for_good(Borne::No("inadmissible"));
    };
    let judged = grants
        .bears_out(from.as_ref(), member, voice, topic, &place)
        .await;
    if let Borne::No(reason) = judged.borne {
        tracing::debug!(target: "ducktape::live", %from, reason, act = ?topic.act, "a peer's word on the live lane is not borne out");
    }
    judged
}

/// A grant read for one request, and where the chain's counts stood before.
struct Decided {
    grant: Option<Grant>,
    read: Stamp,
}

/// The QUIC door: the node key's certificate, which a client pins from `/v1/status`, on the live
/// ALPN, asking no client for a certificate; a client proves its key in the session instead.
/// The QUIC door on `socket`, with the node key's certificate; the relay serves it.
pub fn door(
    identity: &PrivateKey,
    socket: std::net::UdpSocket,
) -> Result<quinn::Endpoint, halo::quic::Error> {
    // The live wire's keep-alive and idle limit, the ones a client links, so a client that
    // holds tracks stays open through a NAT and a dead one is closed when the wire says.
    let server = halo::quic::open_server(identity, ALPN, IDLE, KEEP_ALIVE)?;
    let runtime = quinn::default_runtime()
        .ok_or_else(|| std::io::Error::other("the live door runs QUIC on no async runtime"))?;
    Ok(quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        Some(server),
        socket,
        runtime,
    )?)
}

async fn running<E: crate::Context, M: Medium>(
    relay: Weak<Relay<E, M>>,
    begun: oneshot::Receiver<()>,
    rechecks: Arc<Notify>,
    shutdown: watch::Receiver<bool>,
    door: Option<quinn::Endpoint>,
) {
    if begun.await.is_err() {
        return;
    }
    let door = async {
        if let Some(door) = door {
            accepting(relay.clone(), door).await;
        }
    };
    tokio::join!(
        rechecking(relay.clone(), rechecks),
        closing(relay.clone(), shutdown),
        lane::serving(relay.clone()),
        door,
    );
}

async fn accepting<E: crate::Context, M: Medium>(relay: Weak<Relay<E, M>>, door: quinn::Endpoint) {
    let mut sessions = JoinSet::new();
    while let Some(incoming) = door.accept().await {
        let Some(strong) = relay.upgrade() else {
            return;
        };
        while sessions.try_join_next().is_some() {}
        sessions.spawn(serve_quic(
            relay.clone(),
            incoming,
            strong.halo.connections().open(0),
            strong.halo.plane().pacer().clone(),
            strong.config,
        ));
    }
}

async fn serve_quic<E: crate::Context, M: Medium>(
    relay: Weak<Relay<E, M>>,
    incoming: quinn::Incoming,
    held: Held,
    pacer: halo::Pacer,
    config: Config,
) {
    let coming = halo::quic::coming_up(&held, incoming.into_future());
    let Ok(connection) = coming.await else {
        return;
    };
    let counted = halo::quic::counted(connection.clone(), held.clone());
    let served = async {
        if let Ok(control) = connection.accept_bi().await {
            let link = Link::quic(connection, control, held, pacer, &config);
            serve(relay, link).await;
        }
    };
    let counted_until_then = async {
        counted.await;
        std::future::pending::<()>().await
    };
    tokio::select! {
        () = served => {}
        () = counted_until_then => {}
    }
}

/// Who a session acts as and whose it is, the rows a client's account was read from, and where
/// the chain's counts stood before.
struct Acting {
    account: Account,
    speaker: Option<Speaker>,
    rows: Option<Rows>,
    read: Stamp,
}

enum Handshake {
    Welcomed(Acting),
    /// Proved for a linked network's chain: carried there, as the account the key acts as here,
    /// and the key.
    Carried([u8; 32], Account, Vec<u8>),
    Refused(Code),
    /// Held for an account while the node went away: it hears when to re-open.
    GoingAway,
    Gone,
}

async fn next_control<E: crate::Context, M: Medium>(
    relay: &Weak<Relay<E, M>>,
    moves: &mut Moves,
    link: &mut Link,
) -> Result<Control, Handshake> {
    loop {
        let Some(strong) = relay.upgrade() else {
            return Err(Handshake::Gone);
        };
        if strong.going_away().await {
            return Err(Handshake::GoingAway);
        }
        drop(strong);
        tokio::select! {
            () = moves.told_all() => {}
            inbound = link.inbound.recv() => match inbound {
                Some(Inbound::Control(control)) => return Ok(control),
                Some(Inbound::Later(_)) => {}
                Some(_) | None => return Err(Handshake::Gone),
            },
        }
    }
}

/// Hello, challenge, proof: the key named in the hello signs the chain, this node, the nonce
/// and itself. What it proves is what this node shows the others when it speaks for the client.
/// Whoever proved it asks for the rest in its key's own turns.
async fn proven<E: crate::Context, M: Medium>(
    relay: &Weak<Relay<E, M>>,
    moves: &mut Moves,
    link: &mut Link,
) -> Result<([u8; 32], Vec<u8>, Speaker, Asker), Handshake> {
    let Control::Hello(hello) = next_control(relay, moves, link).await? else {
        return Err(Handshake::Gone);
    };
    let Some(strong) = relay.upgrade() else {
        return Err(Handshake::Gone);
    };
    // A scheme no account key is (BLS) passes the hello and fails at the proof, like any proof
    // that cannot verify.
    let scheme = KeyScheme::from_scheme(hello.scheme);
    let this_chain = hello.chain == strong.network.genesis;
    let greeted = link.asks_in(&strong.turns);
    let grants = strong.grants.clone();
    let mut nonce = [0u8; 32];
    rand_core::Rng::fill_bytes(&mut strong.context.child("nonce"), &mut nonce);
    let me = strong.me.clone();
    drop(strong);
    let linked = match this_chain {
        true => false,
        false => {
            let chain = hello.chain;
            let reading = greeted.offload(move || {
                let link = Handle::current().block_on(grants.only_link(chain));
                link.value.is_some()
            });
            tokio::select! {
                linked = reading => linked.map_err(|_| Handshake::Gone)?,
                () = left(link) => return Err(Handshake::Gone),
            }
        }
    };
    let served = this_chain || linked;
    let key_shaped = scheme.is_none_or(|scheme| scheme.pubkey_wellformed(&hello.key));
    if !(served && key_shaped) {
        return Err(Handshake::Refused(Code::Malformed));
    }
    link.outlet
        .send(Out::Control(Control::Challenge(Challenge { nonce })));
    let Control::Proof(Proof { signature }) = next_control(relay, moves, link).await? else {
        return Err(Handshake::Gone);
    };
    let Hello { chain, scheme, key } = hello;
    let speaker = Speaker::Client {
        scheme,
        key: key.clone(),
        nonce,
        signature,
    };
    let check = move || match proven_speaker(&speaker, &chain, &me) {
        true => Ok(speaker),
        false => Err(Code::BadProof),
    };
    let proved = tokio::select! {
        proved = greeted.proving(scheme, key.clone(), check) => proved,
        () = left(link) => return Err(Handshake::Gone),
    };
    match proved {
        Ok(Ok((speaker, asker))) => Ok((chain, key, speaker, asker)),
        Ok(Err(code)) => Err(Handshake::Refused(code)),
        Err(_) => Err(Handshake::Gone),
    }
}

/// Returns once the client is gone, or spoke before it was welcomed and is let go for it.
async fn left(link: &mut Link) {
    while let Some(Inbound::Later(_)) = link.inbound.recv().await {}
}

async fn handshake<E: crate::Context, M: Medium>(
    relay: &Weak<Relay<E, M>>,
    link: &mut Link,
) -> Handshake {
    let Some(strong) = relay.upgrade() else {
        return Handshake::Gone;
    };
    let mut moves = strong.grants.moves();
    drop(strong);
    let (chain, key, speaker, asker) = match proven(relay, &mut moves, link).await {
        Ok(proven) => proven,
        Err(handshake) => return handshake,
    };

    loop {
        let Some(strong) = relay.upgrade() else {
            return Handshake::Gone;
        };
        let (grants, whose) = (strong.grants.clone(), key.clone());
        drop(strong);
        let reading = asker.offload(move || {
            let read = grants.stamp();
            let account = grants.account(&whose);
            let found = Handle::current().block_on(account);
            (read, found)
        });
        let found = tokio::select! {
            found = reading => found,
            () = left(link) => return Handshake::Gone,
        };
        let Ok((read, Found { value, rows })) = found else {
            return Handshake::Gone;
        };
        let Some(strong) = relay.upgrade() else {
            return Handshake::Gone;
        };
        if let Some(account) = value {
            asker.recognised();
            let carried = chain != strong.network.genesis;
            return match carried {
                true => Handshake::Carried(chain, account, key),
                false => Handshake::Welcomed(Acting {
                    account,
                    speaker: Some(speaker),
                    rows: Some(rows),
                    read,
                }),
            };
        }
        if strong.going_away().await {
            return Handshake::GoingAway;
        }
        drop(strong);
        tokio::select! {
            () = moves.moved(&rows) => {}
            () = left(link) => return Handshake::Gone,
        }
    }
}

/// What a session's loop does once a step is taken.
enum Step {
    Done,
    Close(&'static str),
}

/// What a session's loop woke on.
enum Awaited {
    Inbound(Inbound),
    /// The readers are gone.
    Gone,
    /// The outlet was closed by fan-out, a re-check or the node going away.
    Closed(&'static str),
}

async fn awaited(link: &mut Link) -> Awaited {
    tokio::select! {
        inbound = link.inbound.recv() => match inbound {
            Some(inbound) => Awaited::Inbound(inbound),
            None => Awaited::Gone,
        },
        reason = session::closed_elsewhere(&mut link.closing) => Awaited::Closed(reason),
    }
}

fn refused(link: &Link, code: Code) {
    tracing::debug!(target: "ducktape::live", event = "live_refused", reason = code.as_str(), path = link.path, "a live session was refused");
    link.outlet
        .send(Out::Control(Control::Refused { request: 0, code }));
    link.outlet.close(code.as_str());
}

fn going_away(link: &Link) {
    tracing::debug!(target: "ducktape::live", event = "live_refused", reason = "node_closing", path = link.path, "a live session was refused");
    link.outlet.send(Out::Control(GOAWAY));
    link.outlet.close("node_closing");
}

/// One session, from its handshake to its close. The relay is held only while a step runs, so
/// an open client never keeps a dropped relay alive.
async fn serve<E: crate::Context, M: Medium>(relay: Weak<Relay<E, M>>, mut link: Link) {
    if let Some(strong) = relay.upgrade() {
        link.held_open(strong.links.subscribe());
    }
    let acting = match handshake(&relay, &mut link).await {
        Handshake::Welcomed(acting) => acting,
        Handshake::Carried(chain, account, key) => {
            return carry(&relay, link, chain, account, key).await;
        }
        Handshake::Refused(code) => return refused(&link, code),
        Handshake::GoingAway => return going_away(&link),
        Handshake::Gone => return link.outlet.close("no_handshake"),
    };
    session(relay, link, acting).await;
}

/// A session a linked network's validator carries here: taken only from a key the one open link
/// to that network trusts, and acting as the account identity issued its user over that link.
/// `speaker` is the carrier's signature, which shows the other nodes so, when it gave one.
pub(super) async fn guest<E: crate::Context, M: Medium>(
    relay: Weak<Relay<E, M>>,
    inbound: halo::Inbound<M::Stream>,
    network: [u8; 32],
    account: Account,
    speaker: Option<Speaker>,
) {
    let Some(strong) = relay.upgrade() else {
        return;
    };
    let carrier = inbound.from.as_ref().to_vec();
    let carrying = Carrying {
        grants: strong.grants.clone(),
        genesis: strong.network.genesis,
        me: strong.me.clone(),
        network,
        account,
        carrier: carrier.clone(),
    };
    let asker = strong.asked_by(&inbound.from);
    let judging = asker.offload(move || {
        let judged = Handle::current().block_on(carrying.judged(speaker.as_ref()));
        judged.map(|(over, alias)| (over, alias, speaker))
    });
    let Ok(judged) = judging.await else {
        return;
    };
    let (over, alias, speaker) = match judged {
        Ok(judged) => judged,
        Err(reason) => {
            tracing::debug!(target: "ducktape::live", from = %inbound.from, reason, "the live lane dropped a carried session: its carrier did not sign it, is no key the one open link to its network trusts, or carries a user this network has no account for");
            return;
        }
    };
    let mut link = Link::carried(inbound.stream, &strong.config);
    link.held_open(strong.links.subscribe());
    let outlet = link.outlet.clone();
    let moves = strong.grants.moves();
    let acting = Acting {
        account: alias,
        speaker,
        rows: None,
        read: strong.grants.stamp(),
    };
    drop(strong);
    let served = session(relay.clone(), link, acting);
    tokio::pin!(served);
    tokio::select! {
        () = &mut served => return,
        reason = untrusted(&relay, moves, network, over, &carrier) => outlet.close(reason),
    }
    served.await;
}

/// A session a peer carries here for a linked network's user, before the chain bears it out.
struct Carrying {
    grants: Arc<Grants>,
    genesis: [u8; 32],
    me: PublicKey,
    network: [u8; 32],
    account: Account,
    carrier: Vec<u8>,
}

impl Carrying {
    /// The link it comes over and whom its user acts as here, or why it is not taken.
    async fn judged(
        &self,
        speaker: Option<&Speaker>,
    ) -> Result<(abi::carrier::crosspond::LinkId, Account), &'static str> {
        let signed = speaker.is_none_or(|speaker| proven_speaker(speaker, &self.genesis, &self.me));
        if !signed {
            return Err("bad_proof");
        }
        let over = self.grants.carried_over(self.network, &self.carrier).await;
        let over = over.value.ok_or("untrusted")?;
        let alias = self.grants.foreign(over, self.account).await;
        let alias = alias.value.ok_or("unknown")?;
        Ok((over, alias))
    }
}

async fn untrusted<E: crate::Context, M: Medium>(
    relay: &Weak<Relay<E, M>>,
    mut moves: Moves,
    network: [u8; 32],
    link: abi::carrier::crosspond::LinkId,
    carrier: &[u8],
) -> &'static str {
    loop {
        let Some(strong) = relay.upgrade() else {
            return "relay_gone";
        };
        let Found { value, rows } = strong.grants.carried_over(network, carrier).await;
        drop(strong);
        let over = value == Some(link);
        if !over {
            return "untrusted";
        }
        moves.moved(&rows).await;
    }
}

async fn disowned<E: crate::Context, M: Medium>(
    relay: &Weak<Relay<E, M>>,
    mut moves: Moves,
    key: &[u8],
    account: Account,
    chain: [u8; 32],
) -> &'static str {
    loop {
        let Some(strong) = relay.upgrade() else {
            return "relay_gone";
        };
        let acts = strong.grants.account(key).await;
        let link = strong.grants.only_link(chain).await;
        drop(strong);
        let owned = acts.value == Some(account);
        let linked = link.value.is_some();
        if !owned {
            return "no_account";
        }
        if !linked {
            return "unlinked";
        }
        moves.moved(&acts.rows.and(link.rows)).await;
    }
}

/// A client proved here for a linked network: its session is carried whole over the live lane
/// to a validator the link trusts, which runs it, and this node passes frames both ways until
/// either end closes. A client that speaks, or goes, before a validator answers is let go.
async fn carry<E: crate::Context, M: Medium>(
    relay: &Weak<Relay<E, M>>,
    mut link: Link,
    chain: [u8; 32],
    account: Account,
    key: Vec<u8>,
) {
    let Some(strong) = relay.upgrade() else {
        return link.outlet.close("relay_gone");
    };
    let network = strong.network.genesis;
    let validators = match strong.grants.only_link(chain).await.value {
        Some((_, row)) => row.validators,
        None => Vec::new(),
    };
    let asks = lane::members(&validators)
        .map(|to| {
            let carried = carried_preimage(&chain, to.as_ref(), &network, account);
            let signature = strong.identity.sign(CARRIED_NAMESPACE, &carried);
            let signed = LaneMeta::Carried {
                network,
                account,
                signature: signature.as_ref().to_vec(),
            };
            (to, [signed, LaneMeta::Guest { network, account }])
        })
        .collect();
    let (moves, plane) = (strong.grants.moves(), strong.plane.clone());
    drop(strong);
    let opened = tokio::select! {
        opened = plane.carry(asks) => opened,
        _ = link.inbound.recv() => return link.outlet.close("no_handshake"),
    };
    let Some((stream, first)) = opened else {
        tracing::debug!(target: "ducktape::live", event = "live_refused", reason = "unreached", path = link.path, "no validator the link trusts took a carried session");
        return link.outlet.close("unreached");
    };
    tracing::info!(target: "ducktape::live", event = "live_session_carried", account, path = link.path, "a live session is carried to a linked network");
    let (mut reading, mut writing) = tokio::io::split(stream);
    let datagrams = link.datagrams;
    let inbound = &mut link.inbound;
    let outlet = &link.outlet;
    let up = async {
        while let Some(event) = inbound.recv().await {
            if let Inbound::Later(request @ 1..) = event {
                let code = Code::Unsupported;
                outlet.send(Out::Control(Control::Refused { request, code }));
            }
            let frame = match session::carried_frame(event) {
                Carry::Pass(frame) => frame,
                Carry::Skip => continue,
                Carry::End => return,
            };
            if session::write_carried(&mut writing, &frame).await.is_err() {
                return;
            }
        }
    };
    let down = async {
        let mut counting = HashMap::new();
        let mut read = session::Read::Frame(first);
        loop {
            for event in session::carried_arrived(read, &mut counting) {
                let out = match session::carried_out(event, datagrams) {
                    Carry::Pass(out) => out,
                    Carry::Skip => continue,
                    Carry::End => return,
                };
                if outlet.send(out) == Sent::Behind {
                    return;
                }
            }
            read = session::read_carried(&mut reading).await;
        }
    };
    let reason = tokio::select! {
        () = up => "closed",
        () = down => "closed",
        reason = disowned(relay, moves, &key, account, chain) => reason,
    };
    link.outlet.close(reason);
}

/// A welcomed session, from its registration to its close.
async fn session<E: crate::Context, M: Medium>(
    relay: Weak<Relay<E, M>>,
    mut link: Link,
    acting: Acting,
) {
    let Acting {
        account,
        speaker,
        rows,
        read,
    } = acting;
    let Some(strong) = relay.upgrade() else {
        return link.outlet.close("relay_gone");
    };
    let welcomed = strong.asking(|reply| Event::Welcome {
        account,
        speaker,
        rows,
        outlet: link.outlet.clone(),
        datagrams: link.datagrams,
        reply,
    });
    drop(strong);
    let id = match welcomed.await {
        Ok(Ok(id)) => id,
        Ok(Err(GoingAway)) => return going_away(&link),
        Err(_) => return link.outlet.close("relay_gone"),
    };
    let Some(strong) = relay.upgrade() else {
        return link.outlet.close("relay_gone");
    };
    // Now the session is registered, a block that moved the identity table while it proved is
    // re-checked: the re-check reads its account again and closes it if the key moved.
    strong.settled(read, Dirty::of_session(id));
    tracing::info!(target: "ducktape::live", event = "live_session_opened", account, path = link.path, "a live session opened");
    drop(strong);
    let reason = loop {
        let inbound = match awaited(&mut link).await {
            Awaited::Inbound(inbound) => inbound,
            Awaited::Gone => break "closed",
            Awaited::Closed(reason) => break reason,
        };
        let Some(strong) = relay.upgrade() else {
            break "relay_gone";
        };
        let step = match inbound {
            Inbound::Control(control) => strong.control(id, account, control).await,
            Inbound::Object {
                header,
                object,
                body,
            } => {
                let object = Event::Object {
                    from: Some(id),
                    header,
                    object,
                    body,
                };
                strong.stepped(object).await
            }
            Inbound::GroupEnd {
                alias,
                group,
                complete,
            } => {
                let ended = Event::GroupEnded {
                    from: Some(id),
                    alias,
                    group,
                    complete,
                };
                strong.stepped(ended).await
            }
            Inbound::Oversize { alias, group } => {
                strong.stepped(Event::Oversize { id, alias, group }).await
            }
            Inbound::Datagram { header, payload } => {
                let datagram = Event::Datagram {
                    from: Some(id),
                    header,
                    payload,
                };
                strong.stepped(datagram).await
            }
            Inbound::Later(0) => Step::Done,
            Inbound::Later(request) => strong.stepped(Event::Unheard { id, request }).await,
            Inbound::Garbled => Step::Close("malformed_request"),
            Inbound::Closed => break "closed",
        };
        match step {
            Step::Done => {}
            Step::Close(reason) => {
                tracing::debug!(target: "ducktape::live", event = "live_refused", reason, path = link.path, "a live session sent what is not the wire");
                let refused = strong.asking(|reply| Event::Garbled { id, reason, reply });
                drop(strong);
                let _ = refused.await;
                break reason;
            }
        }
    };
    link.outlet.close(reason);
    if let Some(relay) = relay.upgrade() {
        relay.send(Event::Closed { id });
    }
    tracing::info!(target: "ducktape::live", event = "live_session_closed", account, path = link.path, reason, "a live session closed");
}

/// What a block's writes move in the relay: the rooms whose grants it wrote, under every id their
/// program goes by, and the rows it wrote where keys and links are named.
struct Moved {
    granted: Dirty,
    speakers: Written,
}

fn moved(network: &Network, applied: &Applied) -> Moved {
    let written = &applied.writes.programs;
    let mut granted = Dirty::default();
    for (place, keys) in written {
        for (room, whose) in grants::rooms_granted(keys) {
            for program in applied.places.ids(place) {
                let namespace = format!("{}/{program}/{room}", network.id);
                granted.room(namespace, whose.clone());
            }
        }
    }
    let mut speakers = Written::new();
    for program in network.name_speakers() {
        let place = applied.places.of(program).unwrap_or(program);
        if let Some(keys) = written.get(place) {
            speakers.insert(place.to_owned(), keys.keys().cloned().collect());
        }
    }
    Moved { granted, speakers }
}

async fn rechecking<E: crate::Context, M: Medium>(relay: Weak<Relay<E, M>>, rechecks: Arc<Notify>) {
    loop {
        rechecks.notified().await;
        let Some(relay) = relay.upgrade() else {
            return;
        };
        let Ok(dirty) = relay.asking(|reply| Event::Due { reply }).await else {
            return;
        };
        let rechecked = relay.recheck(dirty).await;
        if rechecked.is_err() {
            return;
        }
    }
}

impl<E: crate::Context, M: Medium> Relay<E, M> {
    async fn recheck(&self, mut dirty: Dirty) -> Result<(), oneshot::error::RecvError> {
        for (room, whose) in &dirty.rooms {
            self.recheck_room(room, whose).await?;
        }
        let ids = std::mem::take(&mut dirty.sessions);
        let sessions = self.asking(|reply| Event::Sessions { ids, reply });
        for (id, key, account) in sessions.await? {
            self.recheck_session(id, &key, account).await;
        }
        let standing = self.asking(|reply| Event::Standing { dirty, reply });
        for recheck in standing.await? {
            self.recheck_word(recheck).await;
        }
        Ok(())
    }

    async fn recheck_room(
        &self,
        room: &str,
        whose: &Whose,
    ) -> Result<(), oneshot::error::RecvError> {
        let requests = self.asking(|reply| Event::RequestsIn {
            room: room.to_owned(),
            whose: whose.clone(),
            reply,
        });
        for (id, request, held, account) in requests.await? {
            let decided = self.decided(account, held.namespace()).await;
            self.send(Event::Rechecked {
                id,
                request,
                held,
                grant: decided.grant,
            });
        }
        let waiting = self.asking(|reply| Event::WaitingIn {
            room: room.to_owned(),
            whose: whose.clone(),
            reply,
        });
        for (id, request, ask, account) in waiting.await? {
            self.asked_again(id, account, request, ask).await;
        }
        Ok(())
    }

    async fn recheck_session(&self, id: SessionId, key: &[u8], account: Account) {
        let read = self.grants.stamp();
        let Found { value, rows } = self.grants.account(key).await;
        let still = value == Some(account);
        if !still {
            self.send(Event::CloseSession {
                id,
                reason: "no_account",
            });
            return;
        }
        self.send(Event::SessionActs { id, rows });
        self.settled(read, Dirty::of_session(id));
    }

    async fn recheck_word(&self, recheck: Recheck) {
        let read = self.grants.stamp();
        let Recheck {
            from,
            topic,
            voice,
            member,
        } = &recheck;
        let judged = borne_out(&self.grants, from, *member, voice, topic).await;
        let word = Dirty::of_word(from.clone(), topic.clone());
        self.send(Event::RecheckedWord { recheck, judged });
        self.settled(read, word);
    }
}

/// The node is going away: in one step every session hears `GoAway`, then is closed, in that
/// order, so the word is queued before the close the writer honors; then every handshake held
/// for an account wakes to hear it too.
async fn closing<E: crate::Context, M: Medium>(
    relay: Weak<Relay<E, M>>,
    mut shutdown: watch::Receiver<bool>,
) {
    let _ = shutdown.wait_for(|down| *down).await;
    let Some(relay) = relay.upgrade() else {
        return;
    };
    relay.send(Event::GoAway);
    relay.grants.tell_all();
}
