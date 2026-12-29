// The relay, with its clients on its websocket door over pipes and its nodes on a net in memory:
// sessions prove a key and act as its account; a group published by one client reaches another
// whole, and a late joiner gets the cached group; a stale datagram is dropped and counted; a grant a
// block removes ends the request; the wire's size bounds refuse; and two nodes carry a track between
// their clients over halo's live lane. What only the QUIC door does is in `quic`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use abi::carrier::crosspond::LinkId;
use abi::live::Grant;
use axum::Router;
use axum::extract::State as AxumState;
use axum::routing::get;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_runtime::{Metrics as _, Runner as _, Supervisor as _, tokio as runtime};
use connections::http::Upgrade;
use futures::{SinkExt as _, StreamExt as _};
use halo::sim::{SimLink, SimNet, SimStream};
use halo::{Class, Lane, Medium, Seat};
use host::{Applied, Places};
use live_wire::{
    Account, CARRIED_NAMESPACE, Challenge, Code, Control, DatagramHeader, End, Ending, Forward,
    GroupHeader, Hello, LANE, LaneMeta, MAX_STREAM_OBJECT, Mode, NAMESPACE, Proof, ROUTE, Scheme,
    Start, Track, WS_MESSAGE, Welcome, WsFrame, carried_preimage, proof_preimage,
};
use node::Steady;
use node_client::sim;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use super::grants::{Answered, Chain, Found, Leaders, Links, Named, Rows, Whose};
use super::lane::{Lanes, ToPeer};
use super::said::Wording;
use super::{Config, GOAWAY, Network, Relay, ws_upgrade};
use crate::turns::tests::{Flood, turns};
use crate::turns::{Party, Turns};

mod older;
mod proven;
mod quic;
mod recovery;

type Context = runtime::Context;
type Halo = halo::Halo<SimLink>;

const NETWORK: &str = "live-test";
const GENESIS: [u8; 32] = [7; 32];
const PROGRAM: &str = "chat";
const PROGRAM_ACCOUNT: Account = 60;

type Row = (String, String, Option<Account>);

/// What the nodes of a test share: the net between them, and the chain as the test sets it, which key
/// holds which account and the grant rows.
#[derive(Default)]
struct Ledger {
    net: Arc<SimNet>,
    accounts: Mutex<HashMap<Vec<u8>, Account>>,
    grants: Mutex<HashMap<Row, Grant>>,
    grant_reads: Mutex<Vec<Row>>,
    account_reads: Mutex<Vec<Vec<u8>>>,
    parked: Mutex<Option<Parked>>,
    parked_account: Mutex<Option<Parked>>,
    links: Mutex<BTreeMap<LinkId, abi::carrier::crosspond::Link>>,
    nodes: Mutex<HashMap<(String, Account), Vec<PublicKey>>>,
}

/// The account the test's identity issues the user `account` of the network over `link`.
fn alias(link: LinkId, account: Account) -> Account {
    abi::FOREIGN | (link << 32) | account
}

/// A grant read the test holds once its row is read: it says so, then waits for the word to
/// answer.
struct Parked {
    read: oneshot::Sender<()>,
    answer: oneshot::Receiver<()>,
}

pub(super) struct UnlinkGate {
    ready: oneshot::Sender<()>,
    resume: oneshot::Receiver<()>,
    sent: oneshot::Sender<()>,
}

impl UnlinkGate {
    pub(super) async fn send<E: crate::Context, M: Medium>(
        self,
        relay: &Relay<E, M>,
        from: PublicKey,
    ) {
        self.ready.send(()).unwrap();
        self.resume.await.unwrap();
        relay.send(super::table::Event::PeerGone { from });
        self.sent.send(()).unwrap();
    }
}

impl Ledger {
    fn holds(&self, key: &PrivateKey, account: Account) {
        self.accounts
            .lock()
            .unwrap()
            .insert(key.public_key().as_ref().to_vec(), account);
    }

    fn grant(&self, room: &str, who: Option<Account>, grant: Grant) {
        self.grants
            .lock()
            .unwrap()
            .insert((PROGRAM.into(), room.into(), who), grant);
    }

    /// The program names the nodes `account` speaks and hears through in `room`.
    fn names(&self, room: &str, account: Account, nodes: &[&PublicKey]) {
        self.nodes.lock().unwrap().insert(
            (room.into(), account),
            nodes.iter().map(|node| (*node).clone()).collect(),
        );
    }

    fn revoke(&self, room: &str, who: Option<Account>) {
        self.grants
            .lock()
            .unwrap()
            .remove(&(PROGRAM.to_owned(), room.to_owned(), who));
    }

    /// The next grant read parks with what it read: the first half hears it was read, the
    /// second lets it answer.
    fn park(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (read, was_read) = oneshot::channel();
        let (answers, answer) = oneshot::channel();
        *self.parked.lock().unwrap() = Some(Parked { read, answer });
        (was_read, answers)
    }

    /// The next account read parks, as `park` does for a grant read: the mirror of the grant
    /// race, for a key that moves account while its session proves.
    fn park_account(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (read, was_read) = oneshot::channel();
        let (answers, answer) = oneshot::channel();
        *self.parked_account.lock().unwrap() = Some(Parked { read, answer });
        (was_read, answers)
    }

    /// A new open crosspond link to `network` whose trusted set is `validator` alone.
    fn links_to(&self, network: [u8; 32], validator: &PublicKey) {
        let row = abi::carrier::crosspond::Link {
            network,
            peer: Some(1),
            name: "linked".into(),
            epoch_length: 1,
            trusted: 0,
            header: None,
            next_in: 1,
            next_out: 1,
            refused: None,
            closed: false,
            validators: vec![validator.as_ref().to_vec()],
        };
        let mut links = self.links.lock().unwrap();
        let link = links.len() as LinkId + 1;
        links.insert(link, row);
    }

    /// Every link to `network` closed.
    fn unlinks(&self, network: [u8; 32]) {
        for row in self.links.lock().unwrap().values_mut() {
            if row.network == network {
                row.closed = true;
            }
        }
    }

    /// The account the user `account` of `network` acts as over the newest open link to it.
    fn alias_over(&self, network: [u8; 32], account: Account) -> Account {
        let links = self.links.lock().unwrap();
        let (link, _) = links
            .iter()
            .rev()
            .find(|(_, row)| row.network == network && !row.closed)
            .unwrap();
        alias(*link, account)
    }

    fn unseat(&self, key: &PrivateKey) {
        self.accounts
            .lock()
            .unwrap()
            .remove(key.public_key().as_ref());
    }
}

impl Chain for Ledger {
    fn account(&self, key: &[u8]) -> Answered<'_, Found<Option<Account>>> {
        self.account_reads.lock().unwrap().push(key.to_vec());
        let account = self.accounts.lock().unwrap().get(key).copied();
        let rows = match account {
            Some(account) => {
                let mut reads = host::ReadSet::default();
                reads.point("identity", &account_row(account));
                Rows::read(reads)
            }
            None => Rows::unread(),
        };
        let parked = self.parked_account.lock().unwrap().take();
        Box::pin(async move {
            if let Some(parked) = parked {
                let _ = parked.read.send(());
                let _ = parked.answer.await;
            }
            Found {
                value: account,
                rows,
            }
        })
    }

    fn through(&self, _: &str, room: &str, account: Account, node: &[u8]) -> Answered<'_, bool> {
        let nodes = self.nodes.lock().unwrap();
        let through = nodes
            .get(&(room.to_owned(), account))
            .is_none_or(|nodes| nodes.iter().any(|named| named.as_ref() == node));
        Box::pin(async move { through })
    }

    fn named(&self, _: &str, room: &str) -> Answered<'_, Option<Named>> {
        let nodes = self.nodes.lock().unwrap();
        let named = nodes
            .iter()
            .filter(|((there, _), _)| there == room)
            .map(|((_, account), nodes)| {
                let keys = nodes.iter().map(|node| node.as_ref().to_vec());
                (*account, keys.collect())
            })
            .collect();
        Box::pin(async move { Some(named) })
    }

    fn runs(&self, program: &str) -> Answered<'_, bool> {
        let runs = program == PROGRAM
            || self
                .grants
                .lock()
                .unwrap()
                .keys()
                .any(|(granting, _, _)| granting == program);
        Box::pin(async move { runs })
    }

    fn grant(&self, program: &str, room: &str, account: Account) -> Answered<'_, Option<Grant>> {
        self.grant_reads
            .lock()
            .unwrap()
            .push((program.to_owned(), room.to_owned(), Some(account)));
        let grants = self.grants.lock().unwrap();
        let own = grants.get(&(program.to_owned(), room.to_owned(), Some(account)));
        let everyone = super::grants::of_this_chain(account)
            .then(|| grants.get(&(program.to_owned(), room.to_owned(), None)))
            .flatten();
        let grant = own.or(everyone).cloned();
        let parked = self.parked.lock().unwrap().take();
        Box::pin(async move {
            if let Some(parked) = parked {
                let _ = parked.read.send(());
                let _ = parked.answer.await;
            }
            grant
        })
    }

    fn links(&self, network: [u8; 32]) -> Answered<'_, Found<Option<Links>>> {
        let links = self
            .links
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, row)| row.network == network)
            .map(|(link, row)| (*link, row.clone()))
            .collect();
        Box::pin(async move {
            Found {
                value: Some(links),
                rows: Rows::unread(),
            }
        })
    }

    fn foreign(&self, link: LinkId, account: Account) -> Answered<'_, Found<Option<Account>>> {
        Box::pin(async move {
            Found {
                value: Some(alias(link, account)),
                rows: Rows::read(host::ReadSet::default()),
            }
        })
    }

    fn of_program(&self, _: &str) -> Answered<'_, Found<Option<Account>>> {
        Box::pin(async {
            Found {
                value: Some(PROGRAM_ACCOUNT),
                rows: Rows::read(host::ReadSet::default()),
            }
        })
    }
}

/// The block that changed `key` at `place`, as the daemon tells the relay of it.
fn wrote(place: &str, key: Vec<u8>) -> Applied {
    Applied {
        height: 1,
        admissions: Vec::new(),
        submissions: Vec::new(),
        unbegun: Vec::new(),
        waits: Vec::new(),
        ended: BTreeMap::new(),
        records: Vec::new(),
        writes: Arc::default(),
        changed: Arc::new([(place.to_owned(), [key].into())].into()),
        root: abi::Root([0; 32]),
        places: Arc::default(),
    }
}

fn wrote_grants() -> Applied {
    wrote_grants_in("room")
}

fn wrote_grants_in(room: &str) -> Applied {
    wrote(PROGRAM, abi::live::key(room, None))
}

fn account_row(account: Account) -> Vec<u8> {
    format!("accounts/{account}").into_bytes()
}

fn wrote_identity(account: Account) -> Applied {
    wrote("identity", account_row(account))
}

struct Node {
    key: PublicKey,
    net: Arc<SimNet>,
    halo: Arc<Halo>,
    relay: Arc<Relay<Steady<Context>, SimLink>>,
    shutdown: watch::Sender<bool>,
}

impl Node {
    fn seat(&self) -> Seat {
        Seat {
            key: self.key.clone(),
            halo: None,
            https: None,
            validator: true,
        }
    }
}

fn node(context: Context, seed: u64, ledger: Arc<Ledger>) -> Node {
    node_of(GENESIS, context, seed, ledger)
}

fn node_of(genesis: [u8; 32], context: Context, seed: u64, ledger: Arc<Ledger>) -> Node {
    node_in(turns(4), genesis, context, seed, ledger)
}

fn lanes() -> Vec<Lane> {
    vec![Lane {
        name: LANE.into(),
        id: 1,
        cap: Class::Client,
        enabled: true,
        pinned: false,
        since: 0,
    }]
}

fn node_in(
    turns: Arc<Turns>,
    genesis: [u8; 32],
    context: Context,
    seed: u64,
    ledger: Arc<Ledger>,
) -> Node {
    node_with(None, turns, genesis, context, seed, ledger)
}

fn node_with(
    door: Option<quinn::Endpoint>,
    turns: Arc<Turns>,
    genesis: [u8; 32],
    context: Context,
    seed: u64,
    ledger: Arc<Ledger>,
) -> Node {
    let identity = PrivateKey::from_seed(seed);
    let key = identity.public_key();
    let net = ledger.net.clone();
    let halo = Arc::new(net.halo(key.clone(), lanes()));
    let (shutdown, down) = watch::channel(false);
    let relay = Relay::start(
        Steady::new(context.child("live")),
        identity.clone(),
        Network {
            id: Network::chain_id(NETWORK, &GENESIS),
            genesis,
            identity: "identity".into(),
            crosspond: Some("crosspond".into()),
        },
        ledger,
        turns,
        halo.clone(),
        door,
        Config::default(),
        down,
    )
    .unwrap();
    Node {
        key,
        net,
        halo,
        relay,
        shutdown,
    }
}

fn namespace(room: &str) -> String {
    format!("{}/{PROGRAM}/{room}", Network::chain_id(NETWORK, &GENESIS))
}

fn track(room: &str, name: &str) -> Track {
    Track {
        namespace: namespace(room),
        name: name.into(),
    }
}

fn metric(context: &Context, name: &str) -> u64 {
    context
        .encode()
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter(|line| {
            line.split_whitespace()
                .next()
                .is_some_and(|metric| metric.ends_with(name))
        })
        .filter_map(|line| line.split_whitespace().last()?.parse::<u64>().ok())
        .sum()
}

fn ws_door(relay: Arc<Relay<Steady<Context>, SimLink>>) -> Router {
    async fn upgrade(
        AxumState(relay): AxumState<Arc<Relay<Steady<Context>, SimLink>>>,
        upgrade: Upgrade,
    ) -> axum::response::Response {
        ws_upgrade(upgrade).on_upgrade(move |socket| relay.serve_ws(socket))
    }
    Router::new().route(ROUTE, get(upgrade)).with_state(relay)
}

fn hello(key: &PrivateKey) -> Control {
    Control::Hello(Hello {
        chain: GENESIS,
        scheme: Scheme::Ed25519,
        key: key.public_key().as_ref().to_vec(),
    })
}

fn proof(
    chain: [u8; 32],
    node: &PublicKey,
    nonce: [u8; 32],
    key: &PrivateKey,
    signer: &PrivateKey,
) -> Control {
    let preimage = proof_preimage(&chain, node.as_ref(), &nonce, key.public_key().as_ref());
    let signature = signer.sign(NAMESPACE, &preimage).as_ref().to_vec();
    Control::Proof(Proof { signature })
}

/// A client of a node's relay. What the node sends it waits here by kind, so a test takes a group, a
/// datagram or a control message whichever came first.
struct Client {
    sends: mpsc::Sender<Message>,
    control: mpsc::UnboundedReceiver<Control>,
    groups: mpsc::UnboundedReceiver<Arriving>,
    datagrams: mpsc::UnboundedReceiver<(DatagramHeader, Vec<u8>)>,
    session: JoinSet<String>,
}

/// Where what a node sends a client goes, and the groups it has not ended.
struct Hears {
    control: mpsc::UnboundedSender<Control>,
    groups: mpsc::UnboundedSender<Arriving>,
    datagrams: mpsc::UnboundedSender<(DatagramHeader, Vec<u8>)>,
    open: HashMap<(u32, u64), mpsc::UnboundedSender<Part>>,
}

/// A group on its way to a client: its objects, then how it ended.
struct Arriving {
    header: GroupHeader,
    parts: mpsc::UnboundedReceiver<Part>,
}

enum Part {
    Object(Vec<u8>),
    End(Ending),
}

/// A group on its way from a client, open until the test ends it.
struct Leaving {
    header: GroupHeader,
    sends: mpsc::Sender<Message>,
}

async fn session<S>(
    mut socket: WebSocketStream<S>,
    mut sent: mpsc::Receiver<Message>,
    mut hears: Hears,
) -> String
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut reason = String::new();
    loop {
        tokio::select! {
            Some(message) = sent.recv() => {
                let _ = socket.send(message).await;
            }
            message = socket.next() => match message {
                Some(Ok(Message::Binary(bytes))) => hears.heard(abi::decode(&bytes).unwrap()),
                Some(Ok(Message::Close(Some(close)))) => reason = close.reason.to_string(),
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return reason,
            },
        }
    }
}

impl Hears {
    fn heard(&mut self, frame: WsFrame) {
        match frame {
            WsFrame::Control(control) => {
                let _ = self.control.send(control);
            }
            WsFrame::Datagram { header, payload } => {
                let _ = self.datagrams.send((header, payload));
            }
            WsFrame::Group {
                header,
                objects,
                end,
            } => self.group(header, objects, end),
        }
    }

    fn group(&mut self, header: GroupHeader, objects: Vec<Vec<u8>>, end: Ending) {
        let key = (header.alias, header.group);
        let hears = self.open.entry(key).or_insert_with(|| {
            let (hears, parts) = mpsc::unbounded_channel();
            let _ = self.groups.send(Arriving { header, parts });
            hears
        });
        for object in objects {
            let _ = hears.send(Part::Object(object));
        }
        if end != Ending::More {
            let _ = hears.send(Part::End(end));
            self.open.remove(&key);
        }
    }
}

impl Arriving {
    async fn part(&mut self) -> Part {
        let part = self.parts.recv().await;
        part.expect("the session goes on while its group is open")
    }

    async fn object(&mut self) -> Vec<u8> {
        match self.part().await {
            Part::Object(object) => object,
            Part::End(end) => panic!("another object, not {end:?}"),
        }
    }

    async fn ends_complete(&mut self) -> bool {
        match self.part().await {
            Part::End(end) => end == Ending::Complete,
            Part::Object(object) => panic!("an end, not another object of {} bytes", object.len()),
        }
    }
}

impl Leaving {
    async fn slice(&self, objects: &[&[u8]], end: Ending) {
        let frame = WsFrame::Group {
            header: self.header,
            objects: objects.iter().map(|object| object.to_vec()).collect(),
            end,
        };
        let _ = self.sends.send(Message::Binary(abi::encode(&frame))).await;
    }

    async fn object(&self, object: &[u8]) {
        self.slice(&[object], Ending::More).await;
    }

    async fn ends(self, end: Ending) {
        self.slice(&[], end).await;
    }
}

impl Client {
    async fn dial(node: &Node) -> Client {
        let at = format!("ws://node{ROUTE}");
        let way = sim::way(ws_door(node.relay.clone()));
        let pipe = way.open(&at.parse().unwrap()).await.unwrap();
        let (socket, _) = tokio_tungstenite::client_async(at, pipe).await.unwrap();
        let (sends, sent) = mpsc::channel(1);
        let (hears_control, control) = mpsc::unbounded_channel();
        let (hears_groups, groups) = mpsc::unbounded_channel();
        let (hears_datagrams, datagrams) = mpsc::unbounded_channel();
        let hears = Hears {
            control: hears_control,
            groups: hears_groups,
            datagrams: hears_datagrams,
            open: HashMap::new(),
        };
        let mut session = JoinSet::new();
        session.spawn(self::session(socket, sent, hears));
        Client {
            sends,
            control,
            groups,
            datagrams,
            session,
        }
    }

    async fn send_message(&mut self, message: Vec<u8>) {
        let _ = self.sends.send(Message::Binary(message)).await;
    }

    async fn send(&mut self, control: Control) {
        self.send_message(abi::encode(&WsFrame::Control(control)))
            .await;
    }

    async fn send_bytes(&mut self, control: &[u8]) {
        const CONTROL: u8 = 0;
        self.send_message([&[CONTROL], control].concat()).await;
    }

    async fn recv(&mut self) -> Control {
        match self.control.recv().await {
            Some(control) => control,
            None => panic!("the node said no more: {}", self.why_closed().await),
        }
    }

    async fn why_closed(&mut self) -> String {
        let ended = self.session.join_next().await;
        ended.expect("a session closes once").unwrap()
    }

    async fn hello(&mut self, key: &PrivateKey) {
        self.send(hello(key)).await;
    }

    /// Hello, challenge, proof as `key`, for chain `chain` and node `node`; the node's last word.
    async fn handshake(
        &mut self,
        key: &PrivateKey,
        chain: [u8; 32],
        node: &PublicKey,
        proof_of: &PrivateKey,
    ) -> Control {
        self.handshake_as(Scheme::Ed25519, key, chain, node, proof_of)
            .await
    }

    /// [`Client::handshake`] with the hello naming `scheme`.
    async fn handshake_as(
        &mut self,
        scheme: Scheme,
        key: &PrivateKey,
        chain: [u8; 32],
        node: &PublicKey,
        proof_of: &PrivateKey,
    ) -> Control {
        self.send(Control::Hello(Hello {
            chain,
            scheme,
            key: key.public_key().as_ref().to_vec(),
        }))
        .await;
        let nonce = match self.recv().await {
            Control::Challenge(Challenge { nonce }) => nonce,
            refused @ Control::Refused { .. } => return refused,
            other => panic!("the node challenges first: {other:?}"),
        };
        self.send(proof(chain, node, nonce, key, proof_of)).await;
        self.recv().await
    }

    async fn open(node: &Node, key: &PrivateKey) -> (Client, Welcome) {
        Client::open_on(GENESIS, node, key).await
    }

    async fn open_on(chain: [u8; 32], node: &Node, key: &PrivateKey) -> (Client, Welcome) {
        let mut client = Client::dial(node).await;
        let Control::Welcome(welcome) = client.handshake(key, chain, &node.key, key).await else {
            panic!("a seated key is welcomed");
        };
        (client, welcome)
    }

    async fn publish(&mut self, request: u64, track: Track, mode: Mode) -> u32 {
        self.publish_at(request, track, mode, 128).await
    }

    async fn publish_at(&mut self, request: u64, track: Track, mode: Mode, priority: u8) -> u32 {
        self.send(Control::Publish {
            request,
            track,
            mode,
            priority,
        })
        .await;
        match self.recv().await {
            Control::Published {
                request: answered,
                alias,
            } if answered == request => alias,
            other => panic!("published: {other:?}"),
        }
    }

    async fn watch(&mut self, request: u64, namespace: String) {
        self.send(Control::Watch { request, namespace }).await;
        assert_eq!(self.recv().await, Control::Watching { request });
    }

    async fn asks_are_settled(&mut self, request: u64) {
        let namespace = "no chain's".to_owned();
        self.send(Control::Watch { request, namespace }).await;
        let code = Code::Malformed;
        assert_eq!(self.recv().await, Control::Refused { request, code });
    }

    async fn subscribe(
        &mut self,
        request: u64,
        track: Track,
        from: Start,
    ) -> (u32, Account, Option<u64>) {
        self.send(Control::Subscribe {
            request,
            track,
            from,
        })
        .await;
        match self.recv().await {
            Control::Subscribed {
                request: answered,
                alias,
                by,
                latest,
                ..
            } if answered == request => (alias, by, latest),
            other => panic!("subscribed: {other:?}"),
        }
    }

    async fn group_open(&mut self, alias: u32, group: u64, objects: &[&[u8]]) -> Leaving {
        let leaving = Leaving {
            header: GroupHeader { alias, group },
            sends: self.sends.clone(),
        };
        leaving.slice(objects, Ending::More).await;
        leaving
    }

    async fn group(&mut self, alias: u32, group: u64, objects: &[&[u8]]) {
        let leaving = self.group_open(alias, group, objects).await;
        leaving.ends(Ending::Complete).await;
    }

    async fn arriving(&mut self) -> Arriving {
        match self.groups.recv().await {
            Some(arriving) => arriving,
            None => panic!("the node sent no more: {}", self.why_closed().await),
        }
    }

    async fn received_group(&mut self) -> (GroupHeader, Vec<Vec<u8>>, bool) {
        let mut arriving = self.arriving().await;
        let mut objects = Vec::new();
        let end = loop {
            match arriving.part().await {
                Part::Object(object) => objects.push(object),
                Part::End(end) => break end,
            }
        };
        (arriving.header, objects, end == Ending::Complete)
    }

    async fn datagram(&mut self, alias: u32, group: u64, object: u32, payload: &[u8]) {
        let frame = WsFrame::Datagram {
            header: DatagramHeader {
                alias,
                group,
                object,
            },
            payload: payload.to_vec(),
        };
        self.send_message(abi::encode(&frame)).await;
    }

    async fn received_datagram(&mut self) -> (DatagramHeader, Vec<u8>) {
        match self.datagrams.recv().await {
            Some(datagram) => datagram,
            None => panic!("the node sent no more: {}", self.why_closed().await),
        }
    }
}

fn seated(ledger: &Ledger, seed: u64, account: Account) -> PrivateKey {
    let key = PrivateKey::from_seed(seed);
    ledger.holds(&key, account);
    key
}

#[test]
fn a_publisher_that_reconnects_keeps_its_subscribers_and_cuts_only_its_open_group() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        ledger.grant("room", None, Grant::all());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let node = node(context, 1, ledger);
        let doc = track("room", "doc");
        let (mut old, _) = Client::open(&node, &alice).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        let alias = old.publish(1, doc.clone(), Mode::Stream).await;
        bob.subscribe(1, doc.clone(), Start::Next).await;
        old.recv().await;
        // Group 1 is left open on the old connection; bob has its first object in hand.
        old.group_open(alias, 1, &[b"a"]).await;
        let mut cut = bob.arriving().await;
        assert_eq!(cut.header.group, 1);
        assert_eq!(cut.object().await, b"a");

        // alice publishes the track again from a new connection: bob is handed over, hears no
        // end, his open group is cut, and the next group comes from the new publication.
        let (mut new, _) = Client::open(&node, &alice).await;
        let again = new.publish(2, doc.clone(), Mode::Stream).await;
        assert_ne!(again, alias, "a publication has an alias of its own");
        assert!(
            matches!(
                new.recv().await,
                Control::Subscribers {
                    request: 2,
                    count: 1
                }
            ),
            "the new publisher is told who it inherits"
        );
        assert!(
            !cut.ends_complete().await,
            "the group the old connection left open is cut, not finished"
        );
        new.group(again, 2, &[b"b"]).await;
        let (header, objects, complete) = bob.received_group().await;
        assert_eq!(
            (header, objects, complete),
            (
                GroupHeader {
                    alias: again,
                    group: 2
                },
                vec![b"b".to_vec()],
                true
            )
        );
        assert!(
            matches!(
                bob.recv().await,
                Control::Subscribed {
                    request: 1,
                    alias,
                    latest: None,
                    ..
                } if alias == again
            ),
            "bob is told the alias the new publication's groups come under"
        );
        // bob's control stream carries no end: his next ask is answered in order.
        new.publish(3, track("room", "other"), Mode::Stream).await;
        bob.subscribe(2, track("room", "other"), Start::Next).await;
    });
}

// ---- the handshake ----

#[test]
fn a_seated_key_is_welcomed_as_its_account_and_a_bad_proof_or_an_unseated_key_is_refused() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let stranger = PrivateKey::from_seed(12);
        let node = node(context, 1, ledger);

        let (_alice, welcome) = Client::open(&node, &alice).await;
        assert_eq!(
            welcome,
            Welcome {
                account: 42,
                datagrams: false
            }
        );

        let mut forging = Client::dial(&node).await;
        assert_eq!(
            forging
                .handshake(&alice, GENESIS, &node.key, &stranger)
                .await,
            Control::Refused {
                request: 0,
                code: Code::BadProof
            }
        );

        let mut elsewhere = Client::dial(&node).await;
        assert_eq!(
            elsewhere
                .handshake(&alice, [9; 32], &node.key, &alice)
                .await,
            Control::Refused {
                request: 0,
                code: Code::Malformed
            }
        );

        // A proof made for another node names that node, so it is no proof here.
        let other = PrivateKey::from_seed(99).public_key();
        let mut relayed = Client::dial(&node).await;
        assert_eq!(
            relayed.handshake(&alice, GENESIS, &other, &alice).await,
            Control::Refused {
                request: 0,
                code: Code::BadProof
            }
        );

        // A scheme no account key is (a validator's BLS) verifies no proof, a real signature
        // included.
        let mut validator = Client::dial(&node).await;
        assert_eq!(
            validator
                .handshake_as(Scheme::Bls12381, &alice, GENESIS, &node.key, &alice)
                .await,
            Control::Refused {
                request: 0,
                code: Code::BadProof
            }
        );
    });
}

#[test]
fn a_handshake_waits_for_its_turn_in_a_flood_and_is_never_told_it_has_no_account() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 2, 42);
        let turns = turns(1);
        let node = node_in(turns.clone(), GENESIS, context, 1, ledger);
        let mut flood = Flood::of(&turns);
        flood.fills(&Party::Strangers);
        flood.fills(&Party::Unmet);
        let unmet = flood.asks_of(&Party::Unmet);
        let mut client = Client::dial(&node).await;
        let greeting = client.handshake(&alice, GENESIS, &node.key, &alice);
        let ending = async {
            while flood.asks_of(&Party::Unmet) == unmet {
                tokio::task::yield_now().await;
            }
            flood.over().await;
        };
        let (answer, ()) = tokio::join!(greeting, ending);
        assert!(matches!(answer, Control::Welcome(_)), "{answer:?}");
    });
}

#[test]
fn a_session_is_checked_again_in_a_flood_as_at_any_other_time() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let (alice, bob) = (seated(&ledger, 2, 42), seated(&ledger, 3, 43));
        let turns = turns(1);
        let node = node_in(turns.clone(), GENESIS, context, 1, ledger.clone());
        let (mut alice_session, _) = Client::open(&node, &alice).await;
        let (mut bob_session, _) = Client::open(&node, &bob).await;
        let mut flood = Flood::of(&turns);
        flood.fills(&Party::Strangers);
        flood.fills(&Party::Unmet);
        node.relay.invalidate(&wrote_identity(42));
        ledger.unseat(&bob);
        node.relay.invalidate(&wrote_identity(43));
        bob_session.why_closed().await;
        alice_session.asks_are_settled(1).await;
        flood.over().await;
    });
}

#[test]
fn a_client_that_dials_after_the_node_began_to_go_away_hears_it_too() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let node = node(context, 1, ledger);

        let (mut alice, _) = Client::open(&node, &alice).await;
        node.shutdown.send_replace(true);
        assert_eq!(alice.recv().await, GOAWAY);
        let mut late = Client::dial(&node).await;
        late.hello(&bob).await;
        assert_eq!(
            late.recv().await,
            GOAWAY,
            "no session is welcomed once the node is going away"
        );
    });
}

#[test]
fn a_client_that_has_not_proved_its_key_hears_the_node_go_away() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let node = node(context, 1, ledger);
        let mut client = Client::dial(&node).await;
        client.hello(&alice).await;
        assert!(matches!(client.recv().await, Control::Challenge(_)));

        node.shutdown.send_replace(true);
        assert_eq!(client.recv().await, GOAWAY);
        node.relay.gone().await;
    });
}

// ---- stream mode and the cache ----

#[test]
fn a_group_reaches_a_subscriber_whole_and_a_late_joiner_gets_it_from_the_cache() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let carol = seated(&ledger, 13, 44);
        ledger.grant("room", None, Grant::all());
        let node = node(context, 1, ledger);
        let doc = track("room", "doc");

        let (mut alice, _) = Client::open(&node, &alice).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        let alias = alice.publish(1, doc.clone(), Mode::Stream).await;
        let (seen, by, latest) = bob.subscribe(1, doc.clone(), Start::Next).await;
        assert_eq!(
            (seen, by, latest),
            (alias, 42, None),
            "the publisher's account rides along"
        );
        assert_eq!(
            alice.recv().await,
            Control::Subscribers {
                request: 1,
                count: 1
            }
        );

        alice.group(alias, 5, &[b"hello", b"world"]).await;
        let (header, objects, complete) = bob.received_group().await;
        assert!(complete);
        assert_eq!(header, GroupHeader { alias, group: 5 });
        assert_eq!(objects, vec![b"hello".to_vec(), b"world".to_vec()]);

        let (mut carol, _) = Client::open(&node, &carol).await;
        let (_, _, latest) = carol.subscribe(1, doc.clone(), Start::Latest).await;
        assert_eq!(latest, Some(5), "the cache holds the group");
        let (header, objects, _) = carol.received_group().await;
        assert_eq!(header.group, 5);
        assert_eq!(objects, vec![b"hello".to_vec(), b"world".to_vec()]);
        assert_eq!(
            alice.recv().await,
            Control::Subscribers {
                request: 1,
                count: 2
            }
        );

        alice.send(Control::Unpublish { request: 1 }).await;
        assert_eq!(
            bob.recv().await,
            Control::Ended {
                request: 1,
                reason: End::TrackEnded
            }
        );
    });
}

// ---- datagram mode ----

#[test]
fn a_datagram_older_than_the_newest_held_is_dropped_and_counted() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger);
        let cursor = track("room", "cursor/42");

        let (mut alice, _) = Client::open(&node, &alice).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        let alias = alice.publish(1, cursor.clone(), Mode::Datagram).await;
        bob.subscribe(1, cursor.clone(), Start::Next).await;
        assert_eq!(
            alice.recv().await,
            Control::Subscribers {
                request: 1,
                count: 1
            }
        );

        alice.datagram(alias, 1, 2, b"newest").await;
        let (header, payload) = bob.received_datagram().await;
        assert_eq!((header.group, header.object), (1, 2));
        assert_eq!(payload, b"newest");

        // Older than (1, 2): dropped. Then a newer one, which proves the drop by arriving next.
        alice.datagram(alias, 1, 1, b"stale").await;
        alice.datagram(alias, 1, 3, b"newer").await;
        let (header, payload) = bob.received_datagram().await;
        assert_eq!((header.group, header.object), (1, 3));
        assert_eq!(payload, b"newer");
        assert_eq!(metric(&context, "live_dropped_stale_total"), 1);
        let first = node
            .relay
            .inspect(move |state| {
                state
                    .track(&cursor)
                    .unwrap()
                    .latest
                    .as_ref()
                    .map(|cached| cached.first)
            })
            .await
            .unwrap();
        assert_eq!(first, Some(3));
    });
}

#[test]
fn the_relay_is_gone_once_its_session_heard_goaway_and_closed() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let node = node(context, 1, ledger);
        let (mut alice, _) = Client::open(&node, &alice).await;

        node.shutdown.send_replace(true);
        let relay = node.relay.clone();
        let gone = tokio::spawn(async move { relay.gone().await });
        assert_eq!(alice.recv().await, GOAWAY);
        assert_eq!(alice.why_closed().await, "node_closing");
        gone.await.unwrap();
        assert_eq!(node.relay.inspect(|state| state.gone()).await, Some(true));
    });
}

// ---- grants ----

#[test]
fn a_grant_a_block_removes_ends_the_request_and_a_room_without_one_waits() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        // alice by her own row, bob by the room's `*` row: the specific row decides first
        ledger.grant("room", Some(42), Grant::all());
        ledger.grant("room", None, Grant::all());
        let node = node(context, 1, ledger.clone());
        let doc = track("room", "doc");

        let (mut alice, _) = Client::open(&node, &alice).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        alice.publish(1, doc.clone(), Mode::Stream).await;
        bob.subscribe(1, doc.clone(), Start::Next).await;
        alice.recv().await;

        bob.send(Control::Subscribe {
            request: 2,
            track: track("closed", "doc"),
            from: Start::Next,
        })
        .await;
        assert_eq!(
            bob.recv().await,
            Control::Waiting {
                request: 2,
                code: Code::NotGranted
            }
        );

        ledger.revoke("room", None);
        node.relay.invalidate(&wrote_grants());
        assert_eq!(
            bob.recv().await,
            Control::Ended {
                request: 1,
                reason: End::GrantRevoked
            }
        );
        assert_eq!(
            alice.recv().await,
            Control::Subscribers {
                request: 1,
                count: 0
            },
            "alice's own row still covers her track"
        );
    });
}

#[test]
fn a_renamed_programs_writes_move_what_sessions_opened_under_either_id_hold() {
    let network = Network {
        id: Network::chain_id(NETWORK, &GENESIS),
        genesis: GENESIS,
        identity: "owner/identity".into(),
        crosspond: Some("owner/crosspond".into()),
    };
    let placed = ["talk", "identity", "crosspond"].map(|place| {
        let id = format!("owner/{place}");
        (id, place.to_owned())
    });
    let places = Arc::new(Places::new(BTreeMap::from(placed)));
    let moved = |place: &str, key: &[u8]| {
        let applied = Applied {
            places: places.clone(),
            ..wrote(place, key.to_vec())
        };
        super::moved(&network, &applied)
    };
    let rooms = |whose: Whose| {
        let named = ["owner/talk", "talk"].map(|program| format!("{}/{program}/room", network.id));
        BTreeMap::from(named.map(|room| (room, whose.clone())))
    };
    let opened = moved("talk", &abi::live::key("room", None));
    assert_eq!(opened.granted.rooms, rooms(Whose::Everyone));
    assert!(opened.speakers.is_empty());
    let named = moved("talk", &abi::live::nodes_key("room", 42));
    assert_eq!(named.granted.rooms, rooms(Whose::Accounts([42].into())));
    let neither = moved("talk", b"row");
    assert!(neither.granted.is_empty());
    assert!(neither.speakers.is_empty());
    for place in ["identity", "crosspond"] {
        let speakers = moved(place, b"row").speakers;
        let row = [b"row".to_vec()].into();
        assert_eq!(speakers, BTreeMap::from([(place.to_owned(), row)]));
    }
}

#[test]
fn a_grant_a_block_moves_while_a_request_reads_it_is_read_again() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let carol = seated(&ledger, 13, 44);
        ledger.grant("room", Some(42), Grant::all());
        ledger.grant("room", None, Grant::all());
        let node = node(context, 1, ledger.clone());
        let doc = track("room", "doc");

        let (mut alice, _) = Client::open(&node, &alice).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        let (mut carol, _) = Client::open(&node, &carol).await;
        alice.publish(1, doc.clone(), Mode::Stream).await;
        carol.subscribe(1, doc.clone(), Start::Next).await;

        // bob's grant is read, as granted, and his request waits to be registered while a
        // block takes the room's `*` row away.
        let (read, answer) = ledger.park();
        bob.send(Control::Subscribe {
            request: 1,
            track: doc.clone(),
            from: Start::Next,
        })
        .await;
        read.await.unwrap();
        ledger.revoke("room", None);
        node.relay.invalidate(&wrote_grants());
        // The re-check ran past bob's request, which was not there yet: carol's ends.
        assert_eq!(
            carol.recv().await,
            Control::Ended {
                request: 1,
                reason: End::GrantRevoked
            }
        );
        answer.send(()).unwrap();
        assert!(matches!(bob.recv().await, Control::Subscribed { .. }));
        assert_eq!(
            bob.recv().await,
            Control::Ended {
                request: 1,
                reason: End::GrantRevoked
            },
            "a request decided across the block is read again"
        );
    });
}

#[test]
fn an_ask_a_room_does_not_grant_yet_waits_and_the_block_that_grants_it_answers_it() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let carol = seated(&ledger, 13, 44);
        let node = node(context, 1, ledger.clone());
        let doc = track("room", "doc");

        // bob asks for alice's track before she publishes it, and carol watches the room
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.send(Control::Subscribe {
            request: 1,
            track: doc.clone(),
            from: Start::Latest,
        })
        .await;
        let waits = |request| Control::Waiting {
            request,
            code: Code::NotGranted,
        };
        assert_eq!(bob.recv().await, waits(1));
        let (mut carol, _) = Client::open(&node, &carol).await;
        carol
            .send(Control::Watch {
                request: 1,
                namespace: namespace("room"),
            })
            .await;
        assert_eq!(carol.recv().await, waits(1));
        let (mut alice, _) = Client::open(&node, &alice).await;
        alice
            .send(Control::Publish {
                request: 1,
                track: doc.clone(),
                mode: Mode::Stream,
                priority: 128,
            })
            .await;
        assert_eq!(alice.recv().await, waits(1));

        // the block that opens the room: each ask is answered as asked, no client asking again
        ledger.grant("room", None, Grant::all());
        node.relay.invalidate(&wrote_grants());
        assert!(matches!(
            alice.recv().await,
            Control::Published { request: 1, .. }
        ));
        let Control::Subscribed {
            request: 1, by: 42, ..
        } = bob.recv().await
        else {
            panic!("bob's waiting subscription finds alice's track up");
        };
        assert_eq!(carol.recv().await, Control::Watching { request: 1 });
        assert_eq!(
            carol.recv().await,
            Control::Announce {
                request: 1,
                track: doc,
                by: 42,
                mode: Mode::Stream,
                up: true
            }
        );
        assert_eq!(
            alice.recv().await,
            Control::Subscribers {
                request: 1,
                count: 1
            }
        );
    });
}

#[test]
fn a_waiting_ask_withdrawn_is_forgotten_and_one_admitted_to_no_track_ends_unknown() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let node = node(context, 1, ledger.clone());
        let waits = |request| Control::Waiting {
            request,
            code: Code::NotGranted,
        };

        let (mut alice, _) = Client::open(&node, &alice).await;
        alice
            .send(Control::Publish {
                request: 1,
                track: track("room", "doc"),
                mode: Mode::Stream,
                priority: 128,
            })
            .await;
        assert_eq!(alice.recv().await, waits(1));
        // withdrawn: nothing is said, and the id is free again
        alice.send(Control::Unpublish { request: 1 }).await;
        alice
            .send(Control::Subscribe {
                request: 1,
                track: track("room", "nobody"),
                from: Start::Next,
            })
            .await;
        assert_eq!(alice.recv().await, waits(1));
        alice
            .send(Control::Publish {
                request: 2,
                track: track("room", "notes"),
                mode: Mode::Stream,
                priority: 128,
            })
            .await;
        assert_eq!(alice.recv().await, waits(2));

        ledger.grant("room", None, Grant::all());
        node.relay.invalidate(&wrote_grants());
        assert!(
            matches!(alice.recv().await, Control::Published { request: 2, .. }),
            "the withdrawn publication is not answered"
        );
        assert_eq!(
            alice.recv().await,
            Control::Refused {
                request: 1,
                code: Code::Unknown
            },
            "admitted to a track no one publishes, the subscription ends"
        );
    });
}

#[test]
fn a_waiting_ask_a_block_does_not_cover_is_told_nothing_more() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let node = node(context, 1, ledger.clone());
        let waits = |request| Control::Waiting {
            request,
            code: Code::NotGranted,
        };

        let (mut alice, _) = Client::open(&node, &alice).await;
        alice
            .send(Control::Publish {
                request: 1,
                track: track("other", "doc"),
                mode: Mode::Stream,
                priority: 128,
            })
            .await;
        assert_eq!(alice.recv().await, waits(1));
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.send(Control::Subscribe {
            request: 1,
            track: track("room", "doc"),
            from: Start::Next,
        })
        .await;
        assert_eq!(bob.recv().await, waits(1));

        let notes_alone = Grant {
            publish: vec!["notes".into()],
            subscribe: Vec::new(),
        };
        ledger.grant("other", None, notes_alone);
        node.relay.invalidate(&wrote_grants_in("other"));
        ledger.grant("room", None, Grant::all());
        node.relay.invalidate(&wrote_grants());
        assert_eq!(
            bob.recv().await,
            Control::Refused {
                request: 1,
                code: Code::Unknown
            }
        );
        ledger.grant("other", None, Grant::all());
        node.relay.invalidate(&wrote_grants_in("other"));
        assert!(
            matches!(alice.recv().await, Control::Published { request: 1, .. }),
            "the re-check that left the ask waiting said nothing"
        );
    });
}

#[test]
fn an_account_pattern_lets_each_account_publish_its_own_name_alone() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        ledger.grant(
            "room",
            None,
            Grant {
                publish: vec!["echo/{account}".into()],
                subscribe: vec!["*".into()],
            },
        );
        let node = node(context, 1, ledger);

        let (mut alice, _) = Client::open(&node, &alice).await;
        alice
            .publish(1, track("room", "echo/42"), Mode::Stream)
            .await;
        alice
            .send(Control::Publish {
                request: 2,
                track: track("room", "echo/43"),
                mode: Mode::Stream,
                priority: 128,
            })
            .await;
        assert_eq!(
            alice.recv().await,
            Control::Waiting {
                request: 2,
                code: Code::NotGranted
            },
            "another account's name is not hers"
        );
    });
}

// ---- two nodes over the live lane ----

#[test]
fn a_track_published_on_one_node_reaches_a_subscriber_on_another_over_halo() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let first = node(context.child("first"), 1, ledger.clone());
        let second = node(context.child("second"), 2, ledger);
        for node in [&first, &second] {
            node.halo.seat([first.seat(), second.seat()]);
        }
        let doc = track("room", "doc");

        let (mut bob, _) = Client::open(&second, &bob).await;
        bob.watch(1, namespace("room")).await;

        let (mut alice, _) = Client::open(&first, &alice).await;
        let alias = alice.publish_at(1, doc.clone(), Mode::Stream, 3).await;
        assert_eq!(
            bob.recv().await,
            Control::Announce {
                request: 1,
                track: doc.clone(),
                by: 42,
                mode: Mode::Stream,
                up: true
            },
            "the announce crossed to the other node"
        );
        let (_, by, _) = bob.subscribe(2, doc.clone(), Start::Next).await;
        assert_eq!(by, 42, "the publisher's account crossed with the announce");
        assert_eq!(
            alice.recv().await,
            Control::Subscribers {
                request: 1,
                count: 1
            },
            "the publisher counts the subscriber behind the other node"
        );

        // The track's priority crossed the lane with its announce and is held on the second
        // node, where its egress streams are set to it.
        let held = doc.clone();
        let priority = second
            .relay
            .inspect(move |state| state.track(&held).expect("held remote").priority)
            .await
            .unwrap();
        assert_eq!(
            priority, 3,
            "the track's priority crossed with its announce"
        );

        alice.group(alias, 1, &[b"across", b"nodes"]).await;
        let (header, objects, complete) = bob.received_group().await;
        assert!(complete, "a finished group crosses as complete");
        assert_eq!(header.group, 1);
        assert_eq!(objects, vec![b"across".to_vec(), b"nodes".to_vec()]);

        alice.send(Control::Unpublish { request: 1 }).await;
        assert_eq!(
            bob.recv().await,
            Control::Ended {
                request: 2,
                reason: End::TrackEnded
            }
        );
        assert_eq!(
            bob.recv().await,
            Control::Announce {
                request: 1,
                track: doc,
                by: 42,
                mode: Mode::Stream,
                up: false
            }
        );
        first.shutdown.send_replace(true);
        second.shutdown.send_replace(true);
    });
}

// ---- one hostile or slow client ----

#[test]
fn a_message_over_the_cap_closes_the_session_and_a_control_over_its_cap_is_malformed() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let node = node(context, 1, ledger);

        // Over the message cap: the socket is closed before the relay reads a frame.
        let (mut big, _) = Client::open(&node, &alice).await;
        big.send_message(vec![0; 2 * WS_MESSAGE]).await;
        assert_eq!(
            big.control.recv().await,
            None,
            "no frame answers a message the door refuses"
        );

        // Within the message cap but over a control message's: malformed, the session closed.
        let (mut long, _) = Client::open(&node, &alice).await;
        long.send(Control::Watch {
            request: 1,
            namespace: "n".repeat(2 << 10),
        })
        .await;
        assert_eq!(
            long.recv().await,
            Control::Refused {
                request: 0,
                code: Code::Malformed
            }
        );
    });
}

#[test]
fn a_block_reads_again_only_the_requests_and_keys_whose_rows_it_wrote() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", Some(42), Grant::all());
        ledger.grant("room", Some(43), Grant::all());
        ledger.grant("other", None, Grant::all());
        let node = node(context, 1, ledger.clone());
        let (mut alice_session, _) = Client::open(&node, &alice).await;
        let (mut bob_session, _) = Client::open(&node, &bob).await;
        bob_session.watch(1, namespace("room")).await;
        bob_session.watch(2, namespace("other")).await;
        alice_session
            .publish(1, track("room", "doc"), Mode::Stream)
            .await;
        assert_eq!(
            bob_session.recv().await,
            heard(track("room", "doc"), 42, true)
        );
        alice_session.asks_are_settled(2).await;
        bob_session.asks_are_settled(3).await;

        ledger.grant_reads.lock().unwrap().clear();
        ledger.account_reads.lock().unwrap().clear();
        ledger.revoke("room", Some(42));
        node.relay
            .invalidate(&wrote(PROGRAM, abi::live::key("room", Some(42))));
        assert_eq!(
            bob_session.recv().await,
            heard(track("room", "doc"), 42, false)
        );
        assert_eq!(
            ledger.grant_reads.lock().unwrap().clone(),
            [(PROGRAM.to_owned(), "room".to_owned(), Some(42))],
            "bob's watch of the room and the other room are not read again"
        );

        ledger.unseat(&alice);
        node.relay.invalidate(&wrote_identity(44));
        node.relay.invalidate(&wrote_identity(42));
        alice_session.why_closed().await;
        assert_eq!(
            ledger.account_reads.lock().unwrap().clone(),
            [alice.public_key().as_ref().to_vec()],
            "neither a stranger's row nor alice's has bob's key read again"
        );
    });
}

#[test]
fn a_session_closed_by_a_recheck_leaves_the_table_without_the_client_saying_anything() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let node = node(context, 1, ledger.clone());
        let doc = track("room", "doc");

        let (mut alice_session, _) = Client::open(&node, &alice).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        alice_session.publish(1, doc.clone(), Mode::Stream).await;
        bob.subscribe(1, doc.clone(), Start::Next).await;
        alice_session.recv().await;

        // alice's key acts as no account any more: her session is closed from the re-check,
        // and her track with it, while she sends nothing.
        ledger.unseat(&alice);
        node.relay.invalidate(&wrote_identity(42));
        assert_eq!(
            bob.recv().await,
            Control::Ended {
                request: 1,
                reason: End::PublisherGone
            }
        );
        assert_eq!(
            alice_session.why_closed().await,
            "no_account",
            "alice's session is closed under her, saying why"
        );
    });
}

#[test]
fn a_key_with_no_account_yet_is_held_at_the_handshake_until_a_block_gives_it_one() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let stranger = PrivateKey::from_seed(12);
        let node = node(context, 1, ledger.clone());

        // The account read parks on `None`; while it parks the key is given an account, so the
        // handshake's first read is `None` for sure, and the block that follows welcomes it.
        let (read, answer) = ledger.park_account();
        let mut client = Client::dial(&node).await;
        let handshake = async {
            client
                .handshake(&stranger, GENESIS, &node.key, &stranger)
                .await
        };
        let block = async {
            read.await.unwrap();
            answer.send(()).unwrap();
            ledger.holds(&stranger, 77);
            node.relay.invalidate(&wrote_identity(42));
        };
        let (welcomed, ()) = tokio::join!(handshake, block);
        assert_eq!(
            welcomed,
            Control::Welcome(Welcome {
                account: 77,
                datagrams: false
            }),
            "held, not refused: the block that seats the key welcomes it"
        );
    });
}

#[test]
fn a_handshake_held_for_an_account_hears_the_node_go_away() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let stranger = PrivateKey::from_seed(12);
        let node = node(context, 1, ledger.clone());

        // The account read parks on `None`; the node goes away while the handshake is held.
        let (read, answer) = ledger.park_account();
        let mut client = Client::dial(&node).await;
        let handshake = async {
            client
                .handshake(&stranger, GENESIS, &node.key, &stranger)
                .await
        };
        let going = async {
            read.await.unwrap();
            answer.send(()).unwrap();
            node.shutdown.send_replace(true);
        };
        let (heard, ()) = tokio::join!(handshake, going);
        assert_eq!(
            heard, GOAWAY,
            "a held handshake hears the node go away, not nothing"
        );
    });
}

#[test]
fn a_request_of_a_later_kind_is_refused_and_the_session_goes_on() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        ledger.grant("room", None, Grant::all());
        let node = node(context, 1, ledger);
        let (mut client, _) = Client::open(&node, &alice).await;
        let later_kind = 200u8;
        let unasked = abi::encode(&(later_kind, 0u64, "nobody's request".to_owned()));
        client.send_bytes(&unasked).await;
        let asked = abi::encode(&(later_kind, 7u64, "a request".to_owned()));
        client.send_bytes(&asked).await;
        let unsupported = |request| Control::Refused {
            request,
            code: Code::Unsupported,
        };
        assert_eq!(client.recv().await, unsupported(7));
        client
            .send(Control::Publish {
                request: 8,
                track: track("room", "doc"),
                mode: Mode::Other(9),
                priority: 128,
            })
            .await;
        assert_eq!(client.recv().await, unsupported(8));
        client.publish(9, track("room", "doc"), Mode::Stream).await;
    });
}

#[test]
fn a_key_that_moves_account_while_its_session_proves_is_closed_once_registered() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let node = node(context, 1, ledger.clone());

        // alice's account is read as 42 and the read parks; while it parks, a block unseats her
        // key and the relay is told the identity table moved. She registers as 42 (the read's
        // stale value), but the re-check then reads her key again and closes her.
        let (read, answer) = ledger.park_account();
        let mut client = Client::dial(&node).await;
        let handshake = async { client.handshake(&alice, GENESIS, &node.key, &alice).await };
        let block = async {
            read.await.unwrap();
            ledger.unseat(&alice);
            node.relay.invalidate(&wrote_identity(42));
            answer.send(()).unwrap();
        };
        let (welcomed, ()) = tokio::join!(handshake, block);
        assert!(
            matches!(welcomed, Control::Welcome(_)),
            "the stale read welcomes her: {welcomed:?}"
        );
        assert_eq!(
            client.why_closed().await,
            "no_account",
            "a block that moved her account while she proved closes her once registered"
        );
    });
}

#[test]
fn a_group_in_flight_ends_short_when_its_track_ends() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let node = node(context, 1, ledger);
        let doc = track("room", "doc");

        let (mut alice, _) = Client::open(&node, &alice).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        let alias = alice.publish(1, doc.clone(), Mode::Stream).await;
        bob.subscribe(1, doc.clone(), Start::Next).await;
        alice.recv().await;

        alice.group_open(alias, 1, &[b"first"]).await;
        // bob is mid-group when the track ends.
        let mut group = bob.arriving().await;
        assert_eq!(group.object().await, b"first");

        alice.send(Control::Unpublish { request: 1 }).await;
        assert!(
            !group.ends_complete().await,
            "the group bob was reading is cut short, not left open"
        );
        assert_eq!(
            bob.recv().await,
            Control::Ended {
                request: 1,
                reason: End::TrackEnded
            }
        );
    });
}

#[test]
fn an_object_over_its_cap_is_refused_too_large_and_the_session_goes_on() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let node = node(context, 1, ledger);
        let doc = track("room", "doc");

        let (mut alice, _) = Client::open(&node, &alice).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        let alias = alice.publish(1, doc.clone(), Mode::Stream).await;
        bob.subscribe(1, doc.clone(), Start::Next).await;
        alice.recv().await;

        let over = vec![0; MAX_STREAM_OBJECT + 1];
        alice.group_open(alias, 1, &[&over]).await;
        assert_eq!(
            alice.recv().await,
            Control::Refused {
                request: 1,
                code: Code::TooLarge
            }
        );

        // The session is up: the next group goes through.
        alice.group(alias, 2, &[b"fits"]).await;
        let (header, objects, complete) = bob.received_group().await;
        assert_eq!(
            (header.group, objects, complete),
            (2, vec![b"fits".to_vec()], true)
        );
        // The oversized group's entry was ended short, not left behind: both groups'
        // entries are gone once group 2 completed, which the ordered session loop reached after
        // the oversized group's own short end.
        let held = doc.clone();
        let open = node
            .relay
            .inspect(move |state| state.open_groups(&held))
            .await
            .unwrap();
        assert_eq!(open, 0, "the oversized group left no open-group entry");
    });
}

#[test]
fn a_second_subscribe_or_watch_of_the_same_thing_by_one_session_is_a_duplicate() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let node = node(context, 1, ledger);
        let doc = track("room", "doc");

        let (mut alice, _) = Client::open(&node, &alice).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        alice.publish(1, doc.clone(), Mode::Stream).await;
        bob.subscribe(1, doc.clone(), Start::Next).await;
        bob.send(Control::Subscribe {
            request: 2,
            track: doc.clone(),
            from: Start::Next,
        })
        .await;
        assert_eq!(
            bob.recv().await,
            Control::Refused {
                request: 2,
                code: Code::Duplicate
            }
        );
        for request in [3, 4] {
            bob.send(Control::Watch {
                request,
                namespace: namespace("room"),
            })
            .await;
        }
        assert_eq!(bob.recv().await, Control::Watching { request: 3 });
        assert_eq!(
            bob.recv().await,
            Control::Announce {
                request: 3,
                track: doc,
                by: 42,
                mode: Mode::Stream,
                up: true
            }
        );
        assert_eq!(
            bob.recv().await,
            Control::Refused {
                request: 4,
                code: Code::Duplicate
            }
        );
    });
}

#[test]
fn data_in_the_wrong_mode_for_its_track_is_refused_malformed() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        ledger.grant("room", None, Grant::all());
        let node = node(context, 1, ledger);

        let (mut alice, _) = Client::open(&node, &alice).await;
        let alias = alice.publish(1, track("room", "doc"), Mode::Stream).await;
        alice.datagram(alias, 1, 1, b"not a stream").await;
        assert_eq!(
            alice.recv().await,
            Control::Refused {
                request: 1,
                code: Code::Malformed
            }
        );
    });
}

// ---- the live lane under failure ----

#[test]
fn a_group_its_publisher_cuts_crosses_the_lane_as_cut_short() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let first = node(context.child("first"), 1, ledger.clone());
        let second = node(context.child("second"), 2, ledger);
        for node in [&first, &second] {
            node.halo.seat([first.seat(), second.seat()]);
        }
        let doc = track("room", "doc");

        let (mut bob, _) = Client::open(&second, &bob).await;
        bob.watch(1, namespace("room")).await;
        let (mut alice, _) = Client::open(&first, &alice).await;
        let alias = alice.publish(1, doc.clone(), Mode::Stream).await;
        bob.recv().await;
        bob.subscribe(2, doc.clone(), Start::Next).await;
        alice.recv().await;

        let open = alice.group_open(alias, 1, &[b"partial"]).await;
        let mut group = bob.arriving().await;
        assert_eq!(group.object().await, b"partial");

        open.ends(Ending::Cut).await;
        assert!(
            !group.ends_complete().await,
            "a cut on one node is a cut on the other, not a clean end"
        );
        first.shutdown.send_replace(true);
        second.shutdown.send_replace(true);
    });
}

#[test]
fn a_member_seated_after_a_track_was_published_hears_it_when_the_lane_opens() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let first = node(context.child("first"), 1, ledger.clone());
        let second = node(context.child("second"), 2, ledger);
        let early = track("room", "early");

        // No member is seated: the track is announced to no one.
        let (mut alice, _) = Client::open(&first, &alice).await;
        alice.publish(1, early.clone(), Mode::Stream).await;
        for node in [&first, &second] {
            node.halo.seat([first.seat(), second.seat()]);
        }
        let (mut bob, _) = Client::open(&second, &bob).await;
        bob.watch(1, namespace("room")).await;

        // Seating opens the lane between the nodes, and its resync carries the track published
        // before anyone was seated: no second publish and no reconnect make it cross.
        match bob.recv().await {
            Control::Announce {
                track, up: true, ..
            } => assert_eq!(track, early),
            other => panic!("an announce: {other:?}"),
        }
        first.shutdown.send_replace(true);
        second.shutdown.send_replace(true);
    });
}

#[test]
fn a_member_unseated_takes_its_tracks_down_for_the_watchers_of_the_others() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let first = node(context.child("first"), 1, ledger.clone());
        let second = node(context.child("second"), 2, ledger);
        for node in [&first, &second] {
            node.halo.seat([first.seat(), second.seat()]);
        }
        let doc = track("room", "doc");
        let (mut bob, _) = Client::open(&second, &bob).await;
        bob.watch(1, namespace("room")).await;
        let (mut alice, _) = Client::open(&first, &alice).await;
        alice.publish(1, doc.clone(), Mode::Stream).await;
        match bob.recv().await {
            Control::Announce {
                track, up: true, ..
            } => assert_eq!(track, doc),
            other => panic!("an announce: {other:?}"),
        }

        // The first node leaves the second's membership: what it published is gone for the
        // second's watchers at once, with no stream to die first.
        second.halo.seat([second.seat()]);
        match bob.recv().await {
            Control::Announce {
                track, up: false, ..
            } => assert_eq!(track, doc),
            other => panic!("the track down: {other:?}"),
        }
        first.shutdown.send_replace(true);
        second.shutdown.send_replace(true);
    });
}

#[test]
fn a_member_both_nodes_unseat_takes_its_tracks_down_for_the_watchers_of_the_others() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let first = node(context.child("first"), 1, ledger.clone());
        let second = node(context.child("second"), 2, ledger);
        for node in [&first, &second] {
            node.halo.seat([first.seat(), second.seat()]);
        }
        let doc = track("room", "doc");
        let (mut bob, _) = Client::open(&second, &bob).await;
        bob.watch(1, namespace("room")).await;
        let (mut alice, _) = Client::open(&first, &alice).await;
        alice.publish(1, doc.clone(), Mode::Stream).await;
        match bob.recv().await {
            Control::Announce {
                track, up: true, ..
            } => assert_eq!(track, doc),
            other => panic!("an announce: {other:?}"),
        }

        first.halo.seat([first.seat()]);
        second.halo.seat([second.seat()]);
        match bob.recv().await {
            Control::Announce {
                track, up: false, ..
            } => assert_eq!(track, doc),
            other => panic!("the track down: {other:?}"),
        }
        first.shutdown.send_replace(true);
        second.shutdown.send_replace(true);
    });
}

#[test]
fn a_member_that_cannot_be_reached_slows_no_other() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        ledger.grant("busy", None, Grant::all());
        let first = node(context.child("first"), 1, ledger.clone());
        let second = node(context.child("second"), 2, ledger);
        // A member that takes no stream opened to it, so whoever opens one waits.
        let key = PrivateKey::from_seed(3).public_key();
        let _takes_none = first.net.join(key.clone());
        let dead = Seat {
            key,
            halo: None,
            https: None,
            validator: true,
        };
        for node in [&first, &second] {
            node.halo.seat([first.seat(), second.seat(), dead.clone()]);
        }
        let doc = track("room", "doc");

        let (mut bob, _) = Client::open(&second, &bob).await;
        bob.watch(1, namespace("room")).await;
        // A hundred announces in a room bob does not watch queue for the dead member, which takes
        // none of them, and as many for the second node, ahead of the doc's group.
        let (mut alice, _) = Client::open(&first, &alice).await;
        for n in 0..50 {
            let request = n + 2;
            alice
                .publish(request, track("busy", &format!("t/{n}")), Mode::Stream)
                .await;
            alice.send(Control::Unpublish { request }).await;
        }
        let alias = alice.publish(1, doc.clone(), Mode::Stream).await;
        assert!(matches!(
            bob.recv().await,
            Control::Announce { up: true, .. }
        ));
        bob.subscribe(2, doc.clone(), Start::Next).await;
        alice.recv().await;
        alice.group(alias, 1, &[b"on time"]).await;
        let (header, objects, complete) = bob.received_group().await;
        assert_eq!(
            (header.group, objects, complete),
            (1, vec![b"on time".to_vec()], true)
        );
        first.shutdown.send_replace(true);
        second.shutdown.send_replace(true);
    });
}

// ---- a watcher hears what its grant covers ----

#[test]
fn a_watcher_hears_the_announces_its_subscribe_patterns_cover() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        ledger.grant(
            "room",
            Some(43),
            Grant {
                publish: Vec::new(),
                subscribe: vec!["presence/*".into()],
            },
        );
        let node = node(context, 1, ledger);

        let (mut alice, _) = Client::open(&node, &alice).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        alice.publish(1, track("room", "doc"), Mode::Stream).await;
        alice
            .publish(2, track("room", "presence/1"), Mode::Datagram)
            .await;
        bob.watch(1, namespace("room")).await;
        assert_eq!(
            bob.recv().await,
            Control::Announce {
                request: 1,
                track: track("room", "presence/1"),
                by: 42,
                mode: Mode::Datagram,
                up: true
            },
            "the doc is not bob's to hear of"
        );
        alice.publish(3, track("room", "doc2"), Mode::Stream).await;
        alice
            .publish(4, track("room", "presence/2"), Mode::Datagram)
            .await;
        assert_eq!(
            bob.recv().await,
            Control::Announce {
                request: 1,
                track: track("room", "presence/2"),
                by: 42,
                mode: Mode::Datagram,
                up: true
            }
        );
    });
}

// ---- groups a publisher leaves open ----

#[test]
fn a_late_joiner_is_offered_no_abandoned_group() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let carol = seated(&ledger, 13, 44);
        ledger.grant("room", None, Grant::all());
        let node = node(context, 1, ledger);
        let doc = track("room", "doc");

        let (mut alice, _) = Client::open(&node, &alice).await;
        let alias = alice.publish(1, doc.clone(), Mode::Stream).await;
        let over = vec![0; MAX_STREAM_OBJECT + 1];
        alice.group_open(alias, 1, &[b"good", &over]).await;
        assert_eq!(
            alice.recv().await,
            Control::Refused {
                request: 1,
                code: Code::TooLarge
            }
        );

        let (mut carol, _) = Client::open(&node, &carol).await;
        let (_, _, latest) = carol.subscribe(1, doc, Start::Latest).await;
        assert_eq!(
            latest, None,
            "a group with a hole in it is offered to nobody"
        );
        alice.group(alias, 2, &[b"whole"]).await;
        let (header, objects, complete) = carol.received_group().await;
        assert_eq!(
            (header.group, objects, complete),
            (2, vec![b"whole".to_vec()], true)
        );
    });
}

#[test]
fn a_node_asks_for_a_track_once_and_the_cache_crosses_to_it_but_not_to_a_next_subscriber() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let carol = seated(&ledger, 13, 44);
        let dave = seated(&ledger, 14, 45);
        let erin = seated(&ledger, 15, 46);
        ledger.grant("room", None, Grant::all());
        let first = node(context.child("first"), 1, ledger.clone());
        let second = node(context.child("second"), 2, ledger);
        for node in [&first, &second] {
            node.halo.seat([first.seat(), second.seat()]);
        }
        let doc = track("room", "doc");

        let (mut bob, _) = Client::open(&second, &bob).await;
        bob.watch(1, namespace("room")).await;
        let (mut alice, _) = Client::open(&first, &alice).await;
        let alias = alice.publish(1, doc.clone(), Mode::Stream).await;
        bob.recv().await;
        // The first node caches group 1 while no one on the second has subscribed. Its cache
        // holds the group once dave, a `Latest` joiner there, is replayed it whole: alice's
        // stream finishing says nothing about the node's table yet.
        alice.group(alias, 1, &[b"cached"]).await;
        let (mut dave, _) = Client::open(&first, &dave).await;
        dave.subscribe(1, doc.clone(), Start::Latest).await;
        alice.recv().await;
        let (header, objects, complete) = dave.received_group().await;
        assert_eq!(
            (header.group, objects, complete),
            (1, vec![b"cached".to_vec()], true)
        );

        // bob asks for what comes next. His subscribe is the second node's first lane message:
        // it opens the control stream, whose resync asks for the same track, and the first node
        // answers both asks but replays the cached group once, which fills the second's own
        // cache; bob, a `Next` subscriber, hears nothing of it, and gets the next group from its
        // object 0.
        bob.subscribe(2, doc.clone(), Start::Next).await;
        alice.recv().await;

        let (mut erin, _) = Client::open(&second, &erin).await;
        erin.subscribe(1, doc.clone(), Start::Latest).await;
        let (header, objects, complete) = erin.received_group().await;
        assert_eq!(
            (header.group, objects, complete),
            (1, vec![b"cached".to_vec()], true),
            "the replay comes after the answer: once erin has it, the cache does"
        );

        // carol asks for the latest on the second node: its own cache, filled by the replay,
        // answers with the group the first node cached, and nothing crosses the lane for it.
        let (mut carol, _) = Client::open(&second, &carol).await;
        let (_, _, latest) = carol.subscribe(1, doc.clone(), Start::Latest).await;
        assert_eq!(
            latest,
            Some(1),
            "the replayed group is the second node's cache"
        );
        let (header, objects, complete) = carol.received_group().await;
        assert_eq!(
            (header.group, objects, complete),
            (1, vec![b"cached".to_vec()], true)
        );

        alice.group(alias, 2, &[b"next"]).await;
        let (header, objects, _) = bob.received_group().await;
        assert_eq!(
            (header.group, objects),
            (2, vec![b"next".to_vec()]),
            "the cached group did not reach a Next subscriber; the next one crossed whole"
        );
        let (header, objects, complete) = carol.received_group().await;
        assert_eq!(
            (header.group, objects, complete),
            (2, vec![b"next".to_vec()], true)
        );
        first.shutdown.send_replace(true);
        second.shutdown.send_replace(true);
    });
}

// ---- a key that is no member, over the live lane ----

fn stranger(seed: u64, to: &Node) -> Arc<Halo> {
    let key = PrivateKey::from_seed(seed).public_key();
    let halo = to.net.halo(key, lanes());
    halo.seat([to.seat()]);
    Arc::new(halo)
}

async fn announced(control: &mut halo::Paced<SimStream>, track: Track, by: Account) {
    let forward = Forward::Announce {
        track,
        by,
        mode: Mode::Stream,
        priority: 128,
        up: true,
    };
    super::session::framed(control, &abi::encode(&forward))
        .await
        .unwrap();
}

fn heard(track: Track, by: Account, up: bool) -> Control {
    Control::Announce {
        request: 1,
        track,
        by,
        mode: Mode::Stream,
        up,
    }
}

#[test]
fn a_key_that_is_no_member_announces_under_its_own_account_alone_and_keeps_it_across_a_reseat() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let carol = seated(&ledger, 13, 44);
        ledger.holds(&PrivateKey::from_seed(5), 50);
        ledger.grant("room", None, Grant::all());
        ledger.grant("elsewhere", None, Grant::all());
        let first = node(context.child("first"), 1, ledger.clone());
        let second = node(context.child("second"), 2, ledger);
        first.halo.seat([first.seat()]);
        second.halo.seat([first.seat(), second.seat()]);
        let (mut carol, _) = Client::open(&second, &carol).await;
        carol.watch(1, namespace("elsewhere")).await;
        let (mut alice, _) = Client::open(&first, &alice).await;
        alice
            .publish(1, track("elsewhere", "alice"), Mode::Stream)
            .await;
        let (mut bob, _) = Client::open(&first, &bob).await;
        bob.watch(1, namespace("room")).await;

        let stranger = stranger(5, &first);
        let lane = stranger.plane().streams(LANE, 1).unwrap();
        let mut control = lane
            .open(&first.key, Class::Client, &abi::encode(&LaneMeta::Control))
            .await
            .unwrap();
        announced(&mut control, track("room", "theirs"), 42).await;
        announced(&mut control, track("room", "own"), 50).await;
        assert_eq!(
            bob.recv().await,
            heard(track("room", "own"), 50, true),
            "the announce under another account was dropped and its own taken"
        );

        first.halo.seat([first.seat(), second.seat()]);
        assert_eq!(
            carol.recv().await,
            heard(track("elsewhere", "alice"), 42, true),
            "the first node reconciled the reseat and resynced the second"
        );
        announced(&mut control, track("room", "later"), 50).await;
        assert_eq!(
            bob.recv().await,
            heard(track("room", "later"), 50, true),
            "the reseat kept the linked stranger's track"
        );
        first.shutdown.send_replace(true);
        second.shutdown.send_replace(true);
    });
}

#[test]
fn a_key_that_is_no_member_loses_its_tracks_when_it_leaves_its_account_and_when_its_link_ends() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let bob = seated(&ledger, 12, 43);
        let key = PrivateKey::from_seed(5);
        ledger.holds(&key, 50);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger.clone());
        node.halo.seat([node.seat()]);
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;

        let stranger = stranger(5, &node);
        let lane = stranger.plane().streams(LANE, 1).unwrap();
        let mut control = lane
            .open(&node.key, Class::Client, &abi::encode(&LaneMeta::Control))
            .await
            .unwrap();
        announced(&mut control, track("room", "first"), 50).await;
        assert_eq!(bob.recv().await, heard(track("room", "first"), 50, true));

        ledger.unseat(&key);
        node.relay.invalidate(&wrote_identity(50));
        assert_eq!(
            bob.recv().await,
            heard(track("room", "first"), 50, false),
            "the track ended when its key left the account"
        );
        announced(&mut control, track("room", "unowned"), 50).await;
        ledger.holds(&key, 51);
        node.relay.invalidate(&wrote_identity(50));
        announced(&mut control, track("room", "again"), 51).await;
        assert_eq!(
            bob.recv().await,
            heard(track("room", "again"), 51, true),
            "the announce made while the key held no account was dropped"
        );

        drop(control);
        drop(lane);
        drop(stranger);
        assert_eq!(
            bob.recv().await,
            heard(track("room", "again"), 51, false),
            "its track ended with its last link"
        );
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_key_that_is_no_member_announces_only_what_its_room_lets_it_publish_and_loses_it_when_that_moves()
 {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let bob = seated(&ledger, 12, 43);
        ledger.holds(&PrivateKey::from_seed(5), 50);
        let echo = |publish: Vec<String>| Grant {
            publish,
            subscribe: vec!["*".into()],
        };
        ledger.grant("echo", None, echo(vec!["echo/{account}".into()]));
        let node = node(context.child("node"), 1, ledger.clone());
        node.halo.seat([node.seat()]);
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("echo")).await;

        let stranger = stranger(5, &node);
        let lane = stranger.plane().streams(LANE, 1).unwrap();
        let mut control = lane
            .open(&node.key, Class::Client, &abi::encode(&LaneMeta::Control))
            .await
            .unwrap();
        announced(&mut control, track("echo", "echo/42"), 50).await;
        announced(&mut control, track("echo", "echo/50"), 50).await;
        assert_eq!(
            bob.recv().await,
            heard(track("echo", "echo/50"), 50, true),
            "the name its room does not let it publish was dropped"
        );
        ledger.grant("echo", None, echo(Vec::new()));
        node.relay
            .invalidate(&wrote(PROGRAM, abi::live::key("echo", None)));
        assert_eq!(
            bob.recv().await,
            heard(track("echo", "echo/50"), 50, false),
            "the track ended when its room stopped letting it publish"
        );
        node.shutdown.send_replace(true);
    });
}

#[test]
fn an_announce_whose_grant_was_revoked_while_it_was_read_is_checked_again() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let bob = seated(&ledger, 12, 43);
        ledger.holds(&PrivateKey::from_seed(5), 50);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger.clone());
        node.halo.seat([node.seat()]);
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;

        let stranger = stranger(5, &node);
        let lane = stranger.plane().streams(LANE, 1).unwrap();
        let mut control = lane
            .open(&node.key, Class::Client, &abi::encode(&LaneMeta::Control))
            .await
            .unwrap();
        let (was_read, answers) = ledger.park();
        announced(&mut control, track("room", "revoked"), 50).await;
        was_read.await.unwrap();
        ledger.grant(
            "room",
            Some(50),
            Grant {
                publish: Vec::new(),
                subscribe: vec!["*".into()],
            },
        );
        node.relay.grants.moved();
        answers.send(()).unwrap();
        assert_eq!(bob.recv().await, heard(track("room", "revoked"), 50, true));
        assert_eq!(bob.recv().await, heard(track("room", "revoked"), 50, false));
        node.shutdown.send_replace(true);
    });
}

#[test]
fn an_announce_whose_key_left_its_account_while_it_was_read_is_checked_again() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let bob = seated(&ledger, 12, 43);
        let key = PrivateKey::from_seed(5);
        ledger.holds(&key, 50);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger.clone());
        node.halo.seat([node.seat()]);
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;

        let stranger = stranger(5, &node);
        let lane = stranger.plane().streams(LANE, 1).unwrap();
        let mut control = lane
            .open(&node.key, Class::Client, &abi::encode(&LaneMeta::Control))
            .await
            .unwrap();
        let (was_read, answers) = ledger.park_account();
        announced(&mut control, track("room", "moved"), 50).await;
        was_read.await.unwrap();
        ledger.unseat(&key);
        node.relay.grants.tell_all();
        answers.send(()).unwrap();
        assert_eq!(bob.recv().await, heard(track("room", "moved"), 50, true));
        assert_eq!(
            bob.recv().await,
            heard(track("room", "moved"), 50, false),
            "the announce read across the move was checked again and ended"
        );
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_key_that_is_no_member_gets_no_writer_and_keeps_its_tracks_past_a_peer_gone_while_linked() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let bob = seated(&ledger, 12, 43);
        let key = PrivateKey::from_seed(5);
        ledger.holds(&key, 50);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger.clone());
        node.halo.seat([node.seat()]);
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;

        let stranger = stranger(5, &node);
        let lane = stranger.plane().streams(LANE, 1).unwrap();
        let mut control = lane
            .open(&node.key, Class::Client, &abi::encode(&LaneMeta::Control))
            .await
            .unwrap();
        announced(&mut control, track("room", "first"), 50).await;
        assert_eq!(bob.recv().await, heard(track("room", "first"), 50, true));
        let (reply, writers) = oneshot::channel();
        node.relay.send(super::table::Event::Writers { reply });
        let writers = writers.await.unwrap();
        assert!(
            !writers.contains(&key.public_key()),
            "no writer is opened to a key that is no member"
        );
        let (ready, was_unlinked) = oneshot::channel();
        let (resume, resumed) = oneshot::channel();
        let (sent, was_sent) = oneshot::channel();
        node.relay.send(super::table::Event::GateUnlink {
            gate: UnlinkGate {
                ready,
                resume: resumed,
                sent,
            },
        });
        drop(control);
        drop(lane);
        drop(stranger);
        was_unlinked.await.unwrap();

        let relinked = self::stranger(5, &node);
        let lane = relinked.plane().streams(LANE, 1).unwrap();
        let mut control = lane
            .open(&node.key, Class::Client, &abi::encode(&LaneMeta::Control))
            .await
            .unwrap();
        announced(&mut control, track("room", "second"), 50).await;
        assert_eq!(bob.recv().await, heard(track("room", "second"), 50, true));
        resume.send(()).unwrap();
        was_sent.await.unwrap();
        let (reply, writers) = oneshot::channel();
        node.relay.send(super::table::Event::Writers { reply });
        assert!(!writers.await.unwrap().contains(&key.public_key()));
        announced(&mut control, track("room", "third"), 50).await;
        assert_eq!(bob.recv().await, heard(track("room", "third"), 50, true));

        drop(control);
        drop(lane);
        drop(relinked);
        let ended = [bob.recv().await, bob.recv().await, bob.recv().await];
        assert!(ended.contains(&heard(track("room", "first"), 50, false)));
        assert!(ended.contains(&heard(track("room", "second"), 50, false)));
        assert!(ended.contains(&heard(track("room", "third"), 50, false)));
        node.shutdown.send_replace(true);
    });
}

// ---- a session carried from a linked network ----

const HOSTED: [u8; 32] = [8; 32];

/// A host whose link trusts the carrier, and a carrier linked to the host's network, each
/// peering the other as their `[crosspond.*]` entries do.
fn linked(context: &Context, ledger: &Arc<Ledger>) -> (Node, Node) {
    let host = node_of(HOSTED, context.child("host"), 1, ledger.clone());
    let carrier = node(context.child("carrier"), 2, ledger.clone());
    host.halo.seat([host.seat()]);
    carrier.halo.seat([carrier.seat()]);
    carrier.halo.peer(vec![host.seat()]);
    host.halo.peer(vec![carrier.seat()]);
    ledger.links_to(HOSTED, &host.key);
    ledger.links_to(GENESIS, &carrier.key);
    (host, carrier)
}

#[test]
fn a_client_proved_for_a_linked_chain_is_carried_to_a_validator_its_link_trusts_as_its_alias() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let (host, carrier) = linked(&context, &ledger);

        let as_alias = ledger.alias_over(GENESIS, 42);
        ledger.grant("room", Some(as_alias), Grant::all());
        let mut guest = Client::dial(&carrier).await;
        let Control::Welcome(welcome) = guest.handshake(&alice, HOSTED, &carrier.key, &alice).await
        else {
            panic!("a key with an account here is welcomed for a linked chain");
        };
        assert_eq!(welcome.account, as_alias);
        let (mut bob, _) = Client::open_on(HOSTED, &host, &bob).await;

        let moves = track("room", "moves");
        let alias = guest.publish(1, moves.clone(), Mode::Stream).await;
        let (_, by, _) = bob.subscribe(1, moves, Start::Next).await;
        assert_eq!(by, as_alias);
        guest.recv().await;
        guest.group(alias, 1, &[b"left", b"drop"]).await;
        let (_, objects, complete) = bob.received_group().await;
        assert_eq!(
            (objects, complete),
            (vec![b"left".to_vec(), b"drop".to_vec()], true)
        );

        let board = track("room", "board");
        let alias = bob.publish(2, board.clone(), Mode::Stream).await;
        guest.subscribe(2, board, Start::Next).await;
        bob.recv().await;
        bob.group(alias, 1, &[b"lines"]).await;
        let (_, objects, complete) = guest.received_group().await;
        assert_eq!((objects, complete), (vec![b"lines".to_vec()], true));
        host.shutdown.send_replace(true);
        carrier.shutdown.send_replace(true);
    });
}

#[test]
fn a_carried_session_ends_once_its_link_closes_or_its_key_leaves_its_account_at_home() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        ledger.grant("room", None, Grant::all());
        let (host, carrier) = linked(&context, &ledger);

        let mut unlinked = Client::dial(&carrier).await;
        let welcomed = unlinked
            .handshake(&alice, HOSTED, &carrier.key, &alice)
            .await;
        assert!(matches!(welcomed, Control::Welcome(_)), "{welcomed:?}");
        ledger.unlinks(GENESIS);
        host.relay.grants.tell_all();
        unlinked.why_closed().await;

        ledger.links_to(GENESIS, &carrier.key);
        let mut disowned = Client::dial(&carrier).await;
        let welcomed = disowned
            .handshake(&alice, HOSTED, &carrier.key, &alice)
            .await;
        assert!(matches!(welcomed, Control::Welcome(_)), "{welcomed:?}");
        ledger.unseat(&alice);
        carrier.relay.invalidate(&wrote_identity(42));
        disowned.why_closed().await;
        host.shutdown.send_replace(true);
        carrier.shutdown.send_replace(true);
    });
}

#[test]
fn a_carried_session_from_a_key_the_link_does_not_trust_is_dropped_unread() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        ledger.grant("room", None, Grant::all());
        let host = node(context.child("host"), 1, ledger.clone());
        host.halo.seat([host.seat()]);
        let carrier = stranger(5, &host);
        ledger.links_to(GENESIS, &PrivateKey::from_seed(6).public_key());
        let lane = carrier.plane().streams(LANE, 1).unwrap();
        let signature = PrivateKey::from_seed(5).sign(
            CARRIED_NAMESPACE,
            &carried_preimage(&GENESIS, host.key.as_ref(), &GENESIS, 42),
        );
        let meta = LaneMeta::Carried {
            network: GENESIS,
            account: 42,
            signature: signature.as_ref().to_vec(),
        };
        let mut stream = lane
            .open(&host.key, Class::Client, &abi::encode(&meta))
            .await
            .unwrap();
        let hello = Control::Subscribe {
            request: 1,
            track: track("room", "moves"),
            from: Start::Next,
        };
        let written = super::session::write_carried(&mut stream, &WsFrame::Control(hello)).await;
        assert!(written.is_err() || stream.read_u32_le().await.is_err());
    });
}

#[test]
fn a_lane_whose_runtime_stopped_keeps_no_writer_and_counts_no_peer_behind() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let me = node(context.child("me"), 1, ledger.clone());
        let peer = node(context.child("peer"), 2, ledger);
        me.halo.seat([me.seat(), peer.seat()]);
        let dropped = super::metrics(&Steady::new(context.child("metered"))).dropped_behind;
        let mut lanes = Lanes::new(
            Arc::downgrade(&me.relay),
            me.halo.clone(),
            me.key.clone(),
            me.relay.plane.clone(),
            dropped.clone(),
            Config::default(),
        );
        let stopped = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let handle = stopped.handle().clone();
        stopped.shutdown_background();
        let _entered = handle.enter();
        lanes.hand(peer.key.clone(), ToPeer::Fresh(Wording::Plain));
        assert_eq!(lanes.writers(), []);
        assert_eq!(dropped.get(), 0);
    });
}
