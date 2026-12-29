//! A computer that joins by a network's link: its home behind one router, itself behind another and an
//! introducer between the two, or both on one network and nobody between.
use std::collections::BTreeMap;
use std::future::{Future, IntoFuture as _};
use std::pin::Pin;
use std::sync::Mutex;

use abi::carrier;
use abi::chain::Tip;
use abi::kernel::identity::INVITE_NAMESPACE;
use abi::role::halo::Coordinator;
use abi::{BlobId, Receipt, Refusal, Roles, reason};
use axum::Router;
use axum::body::Bytes;
use axum::extract::WebSocketUpgrade;
use axum::extract::ws::Message;
use axum::response::Response;
use axum::routing::{get, post};
use borsh::schema::{BorshSchemaContainer, Definition, Fields};
use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::Verifier as _;
use commonware_cryptography::ed25519::Signature;
use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
use finding::testkit::{FIRST, founded_by, seated, signed};
use finding::{Answer, Ask, Found};
use futures::FutureExt as _;
use halo::introducer::BYTES_A_LINK;
use halo::nat::{Internet, Kind};
use halo::{Halo, Links, Streams};
use node_client::wire::{
    self, Head, Located as Landed, Query, Served, Submit, Submitted, Tx, TxFind, TxFound, route,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch};

use super::*;
use crate::reach::tests::{HALO, HOME, MEETING, OTHER_HOME, behind, open, started};
use crate::reach::{Holds, Kept, Source};

type Key = Vec<u8>;

const PROGRAM: &str = "all";
const CODE: BlobId = BlobId::Sha256([1; 32]);
const OWNER: u64 = 7;
const SECRET: [u8; 32] = [9; 32];
/// What every way in here keeps within: a link takes twice as much.
const HALF: halo::Carries = halo::Carries {
    at_once: 8,
    bytes_each: BYTES_A_LINK / 2,
    bytes_a_day: u64::MAX,
};
/// As long as identity's shapes with halo's, and as much again.
const SHAPES: usize = 128 << 10;

#[derive(BorshSchema)]
#[allow(dead_code)]
struct Speaks {
    op: Told,
    query: Asked,
    reply: Reply,
}

#[derive(BorshDeserialize, BorshSchema)]
enum Told {
    RegisterInvited {
        name: String,
        invite: Key,
        proof: Key,
    },
}

#[derive(BorshDeserialize, BorshSchema)]
enum Asked {
    ReadsAs { key: Key },
}

#[derive(BorshSerialize, BorshSchema)]
enum Reply {
    Number(Option<u64>),
}

/// An invite the network lists, and whether its maker is to say yes to whoever uses it.
struct Stands {
    key: Key,
    asks: bool,
}

/// What the home's network holds. One program of it fills every role.
#[derive(Default)]
struct Held {
    accounts: BTreeMap<Key, u64>,
    invite: Option<Stands>,
    registered: Vec<Key>,
    refused: Option<Refusal>,
}

struct Network {
    held: Mutex<Held>,
    height: watch::Sender<u64>,
}

impl Network {
    fn holding(held: Held) -> Arc<Network> {
        Arc::new(Network {
            held: Mutex::new(held),
            height: watch::Sender::new(5),
        })
    }

    fn status(&self) -> Status {
        let roles = [(role::HALO, PROGRAM), (role::IDENTITY, PROGRAM)];
        let height = *self.height.borrow();
        Status {
            network: network(),
            time: 0,
            block_time_ms: 1,
            epoch_length: 4,
            height,
            tip: [5; 32],
            root: abi::Root([0; 32]),
            epoch: 1,
            identity: Vec::new(),
            contract: 0,
            genesis: [0; 32],
            roles: Roles::declared(roles).unwrap(),
        }
    }

    fn answers(&self, target: &str, payload: &[u8]) -> Vec<u8> {
        let held = self.held.lock().unwrap();
        if target == PROGRAM {
            let Asked::ReadsAs { key } = abi::decode(payload).unwrap();
            return abi::encode(&Reply::Number(held.accounts.get(&key).copied()));
        }
        let read: carrier::Read = abi::decode(payload).unwrap();
        let carrier::Read::Halo(carrier::halo::Read::Node { key }) = read else {
            panic!("{read:?} is nothing a computer asks as it joins");
        };
        let owner = held.accounts.get(&key).copied();
        let listed = carrier::halo::Listed { owner, asks: None };
        abi::encode(&carrier::Answer::Halo(carrier::halo::Answer::Node(Some(
            listed,
        ))))
    }

    fn takes(&self, signer: Key, payload: &[u8]) {
        let Told::RegisterInvited {
            name,
            invite,
            proof,
        } = abi::decode(payload).unwrap();
        assert_eq!(name, node_home::computer_name());
        let used = InviteUse {
            network: network().into_bytes(),
            scheme: abi::Scheme::Ed25519,
            key: signer.clone(),
        };
        let proof = Signature::decode(Copying(proof.as_slice())).unwrap();
        let by = PublicKey::decode(Copying(invite.as_slice())).unwrap();
        assert!(by.verify(INVITE_NAMESPACE, &used.preimage(), &proof));
        let mut held = self.held.lock().unwrap();
        match held.invite.take().filter(|stands| stands.key == invite) {
            None => held.refused = Some(Refusal::new(reason::UNAUTHORIZED, "it was used already")),
            Some(Stands { asks: true, .. }) => held.registered.push(signer),
            Some(Stands { asks: false, .. }) => {
                held.accounts.insert(signer.clone(), OWNER);
                held.registered.push(signer);
            }
        }
    }

    fn found(&self, asked: &TxFind) -> TxFound {
        let refused = self.held.lock().unwrap().refused.clone();
        let outcome = match refused {
            Some(refusal) => Outcome::Rejected(refusal),
            None => Outcome::Applied { output: Vec::new() },
        };
        let tx = Tx {
            hash: asked.hash,
            signer: Vec::new(),
            anchor: Tip {
                height: 5,
                id: [5; 32],
            },
            target: PROGRAM.to_owned(),
            size: 0,
            payload: None,
            receipt: Some(Receipt {
                program: PROGRAM.to_owned(),
                outcome,
                events: Vec::new(),
                nested: Vec::new(),
            }),
        };
        TxFound {
            located: Some(Landed {
                height: 6,
                position: 0,
                time: 1,
                tx,
            }),
            covers: None,
        }
    }

    /// The owner's yes, in a block of its own.
    fn says_yes(&self, key: &PublicKey) {
        let mut held = self.held.lock().unwrap();
        held.accounts.insert(key.as_ref().to_vec(), OWNER);
        drop(held);
        self.height.send_modify(|height| *height += 1);
    }

    fn registered(&self) -> Vec<Key> {
        self.held.lock().unwrap().registered.clone()
    }
}

impl halo::Admission for Network {
    fn admits(
        &self,
        key: PublicKey,
        _: Option<Vec<u8>>,
    ) -> futures::future::BoxFuture<'static, halo::Verdict> {
        let known = self.held.lock().unwrap();
        let verdict = match known.accounts.contains_key(key.as_ref()) {
            true => halo::Verdict::Admitted,
            false => halo::Verdict::Refused,
        };
        futures::future::ready(verdict).boxed()
    }

    fn strangers(&self) -> bool {
        true
    }
}

fn routes(network: &Arc<Network>, schema: &BorshSchemaContainer) -> Router {
    let [status, asked, taken, found, seen] = [(); 5].map(|()| network.clone());
    let status = move || async move { abi::encode(&status.status()) };
    let programs = async || abi::encode(&BTreeMap::from([(PROGRAM.to_owned(), CODE)]));
    let schema = Served::Held(abi::encode(&Some(as_long_as_shapes_are(schema))));
    let schema = abi::encode(&vec![schema]);
    let schemas = async move || schema.clone();
    let answers = move |body: Bytes| async move {
        let query: Query = abi::decode(&body).unwrap();
        let wire::Ask::Signed(frame) = query.ask else {
            panic!("a computer that joins asks in its own name");
        };
        let body = Frame::decode(&frame).unwrap().body;
        abi::encode(&asked.answers(&body.target, &body.payload))
    };
    let takes = move |body: Bytes| async move {
        let submit: Submit = abi::decode(&body).unwrap();
        let body = Frame::decode(&submit.frame).unwrap().body;
        taken.takes(body.signer, &body.payload);
        abi::encode(&Submitted::Pooled)
    };
    let finds =
        move |body: Bytes| async move { abi::encode(&found.found(&abi::decode(&body).unwrap())) };
    let heads = move |upgrade: WebSocketUpgrade| async move { tells_heads(upgrade, &seen) };
    let card = async || {
        abi::encode(&Found {
            card: signed(&founded_by(FIRST), 1, FIRST, 1),
            since: seated(0, FIRST),
            steps: Vec::new(),
        })
    };
    Router::new()
        .route(route::CARD, get(card))
        .route(route::STATUS, get(status))
        .route(route::PROGRAMS, get(programs))
        .route(route::BLOBS_SECTIONS, post(schemas))
        .route(route::QUERY, post(answers))
        .route(route::SUBMIT, post(takes))
        .route(route::TX_FIND, post(finds))
        .route(route::HEADS, get(heads))
}

fn as_long_as_shapes_are(schema: &BorshSchemaContainer) -> Vec<u8> {
    let mut schema = schema.clone();
    let filler = Definition::Struct {
        fields: Fields::Empty,
    };
    let mut nth = 0;
    while abi::encode(&schema).len() < SHAPES {
        for _ in 0..1000 {
            nth += 1;
            schema.insert_definition(format!("a shape no op names, {nth}"), filler.clone());
        }
    }
    abi::encode(&schema)
}

fn tells_heads(upgrade: WebSocketUpgrade, network: &Network) -> Response {
    let mut heights = network.height.subscribe();
    upgrade.on_upgrade(|mut socket| async move {
        loop {
            let height = *heights.borrow_and_update();
            let head = Head {
                height,
                id: [5; 32],
                time: 1,
            };
            let head = Message::Binary(abi::encode(&head).into());
            if socket.send(head).await.is_err() {
                return;
            }
            if heights.changed().await.is_err() {
                return;
            }
        }
    })
}

trait Wire: AsyncRead + AsyncWrite + Send {}

impl<T: AsyncRead + AsyncWrite + Send> Wire for T {}

/// The home's api on the lane its links carry, whoever they lead from.
struct OnTheLane(Streams<Arc<Links>>);

impl axum::serve::Listener for OnTheLane {
    type Io = Pin<Box<dyn Wire>>;
    type Addr = ();

    async fn accept(&mut self) -> (Self::Io, ()) {
        match self.0.accept().await {
            Some(inbound) => (Box::pin(inbound.stream), ()),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A home whose card stands at an introducer.
struct Home {
    network: Arc<Network>,
    halo: Halo,
    meeting: Coordinator,
    internet: Internet,
    dir: tempfile::TempDir,
    _card: halo::Asking,
    _coordinator: halo::Coordinator,
}

fn network() -> String {
    founded_by(FIRST).network
}

fn joining() -> PrivateKey {
    PrivateKey::from_seed(21)
}

fn invite(asks: bool) -> Held {
    let key = Invite(SECRET).key().to_vec();
    Held {
        invite: Some(Stands { key, asks }),
        ..Held::default()
    }
}

/// The api of `network` over every link `halo` holds.
fn served(network: &Arc<Network>, halo: &Halo) {
    let lane = halo.plane().streams_taking_introduced(halo_lane::LANE);
    let Ok(lane) = lane else {
        panic!("the lane is bound once");
    };
    let routes = routes(network, &borsh::schema_container_of::<Speaks>());
    tokio::spawn(axum::serve(OnTheLane(lane), routes).into_future());
}

/// The home's link as it reads on another computer.
fn link(lets: Lets, introducers: Vec<Coordinator>, computers: Vec<Computer>) -> NetworkLink {
    let founding = founded_by(FIRST);
    let link = NetworkLink {
        network: founding.id().unwrap(),
        brings: Some(Brings {
            lets,
            genesis: founding.genesis(),
            set: seated(0, FIRST).set(),
            introducers,
            computers,
        }),
    };
    NetworkLink::read(&link.to_string()).unwrap()
}

/// A home whose network lists no coordinator, where whoever knows its address reaches it.
struct Alone {
    network: Arc<Network>,
    halo: Halo,
    at: String,
    internet: Internet,
    dir: tempfile::TempDir,
}

impl Alone {
    fn of(context: &runtime::Context, held: Held) -> Alone {
        let network = Network::holding(held);
        let internet = Internet::default();
        let (udp, at) = open(HOME, &internet);
        let halo = started(
            &context.child("home"),
            &PrivateKey::from_seed(1),
            udp,
            Some(network.clone() as Arc<dyn halo::Admission>),
        );
        served(&network, &halo);
        Alone {
            network,
            halo,
            at,
            internet,
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn named_at(&self, at: &[&str]) -> Computer {
        Computer {
            key: self.halo.me().as_ref().to_vec(),
            at: at.iter().map(|at| (*at).to_owned()).collect(),
        }
    }

    async fn reached(&self, context: &runtime::Context, way: &ByLink) -> Result<Reached> {
        let brings = way.link.brings.as_ref().unwrap();
        let (context, dir) = (context.child("joining"), self.dir.path());
        let (udp, _) = open(OTHER_HOME, &self.internet);
        way.beside(&context, &joining(), dir, (udp, None), brings)
            .await
    }
}

impl Home {
    async fn of(context: &runtime::Context, held: Held) -> Home {
        let [meeting, node] = [99, 1].map(PrivateKey::from_seed);
        let internet = Internet::default();
        let coordinator = halo::Coordinator::start(
            &context.child("meeting"),
            meeting.clone(),
            behind(Kind::Open, MEETING, &internet),
            halo::Introducer::unkept(HALF),
        );
        let network = Network::holding(held);
        let udp = behind(Kind::Cone, HOME, &internet);
        let halo = started(
            &context.child("home"),
            &node,
            udp,
            Some(network.clone() as Arc<dyn halo::Admission>),
        );
        served(&network, &halo);
        let meeting = Coordinator {
            key: meeting.public_key().as_ref().to_vec(),
            at: format!("{MEETING}:{HALO}"),
        };
        let seats = seating::coordinator_seats(&Coordinators {
            sequence: 1,
            list: vec![meeting.clone()],
        });
        let introducer = seats[0].key.clone();
        halo.coordinate(seats);
        halo.linked(&introducer).await;
        let mut card = halo.asking(&introducer).await.unwrap();
        let register = Ask::Register {
            card: signed(&founded_by(FIRST), 1, FIRST, 1),
            steps: Vec::new(),
        };
        assert_eq!(card.ask(&register).await.unwrap(), Answer::Registered);
        Home {
            network,
            halo,
            meeting,
            internet,
            dir: tempfile::tempdir().unwrap(),
            _card: card,
            _coordinator: coordinator.unwrap(),
        }
    }

    /// The way the home's link leads, as it reads on another computer.
    fn way(&self, lets: Lets) -> ByLink {
        ByLink::alone(link(lets, vec![self.meeting.clone()], Vec::new()))
    }

    async fn joined(
        &self,
        context: &runtime::Context,
        lets: Lets,
        told: &dyn Fn(Taken),
    ) -> Result<Joined> {
        let by = By {
            owner: None,
            vouch: None,
            holds: None,
            told,
        };
        self.joined_by(context, lets, &by).await
    }

    async fn joined_by(
        &self,
        context: &runtime::Context,
        lets: Lets,
        by: &By<'_>,
    ) -> Result<Joined> {
        let way = self.way(lets);
        let udp = behind(Kind::Cone, OTHER_HOME, &self.internet);
        let context = context.child("joining");
        let dir = self.dir.path();
        let reached = way.introduced(&context, &joining(), dir, udp, None).await?;
        let goes_by = reached.seated.as_ref().map(|seated| seated.set());
        assert_eq!(goes_by, Some(seated(0, FIRST).set()));
        way.brought_in(reached, &joining(), by, dir).await
    }
}

fn run<F: Future<Output = ()>>(test: impl FnOnce(runtime::Context) -> F) {
    runtime::Runner::default().start(test);
}

fn invited_in() -> Lets {
    Lets::Invited(SECRET)
}

fn me() -> Key {
    joining().public_key().as_ref().to_vec()
}

fn refused(joined: Result<Joined>) -> String {
    let Err(why) = joined else {
        panic!("a computer nobody let in joined");
    };
    why.to_string()
}

#[test]
fn an_invited_computer_registers_over_the_introducer_and_goes_on_with_nobody_between() {
    run(|context| async move {
        let home = Home::of(&context, invite(false)).await;
        let heard = Mutex::new(Vec::new());
        let told = |taken: Taken| heard.lock().unwrap().push(taken);
        let joined = home.joined(&context, invited_in(), &told).await.unwrap();
        assert_eq!(joined.owner, OWNER);
        assert_eq!(home.network.registered(), [me()]);
        let taken = Taken {
            network: network(),
            key: me(),
            waits: false,
        };
        assert_eq!(*heard.lock().unwrap(), [taken]);
        let node = home.halo.me().clone();
        assert_eq!(joined.reached.kept(), &Kept::Member(node));
        let joining = joining().public_key();
        assert_eq!(home.halo.path(&joining), Some(halo::Path::Direct));
    });
}

#[test]
fn a_computer_whose_key_the_network_knows_joins_with_no_word_of_an_invite() {
    run(|context| async move {
        let held = Held {
            accounts: [(me(), OWNER)].into(),
            ..Held::default()
        };
        let home = Home::of(&context, held).await;
        let told = |taken: Taken| panic!("{taken:?} was let in before");
        for lets in [invited_in(), Lets::OwnDevice] {
            let joined = home.joined(&context, lets, &told).await.unwrap();
            assert_eq!(joined.owner, OWNER);
        }
        assert!(home.network.registered().is_empty());
    });
}

#[test]
fn a_computer_a_program_joins_from_is_known_once_that_programs_account_holds_its_key() {
    run(|context| async move {
        let home = Home::of(&context, Held::default()).await;
        let network = home.network.clone();
        let holds: Holds = Arc::new(move |key| {
            assert_eq!(key.as_slice(), me());
            network.says_yes(&joining().public_key());
            futures::future::ready(Ok(())).boxed()
        });
        let refuses: Holds =
            Arc::new(|_| futures::future::ready(Err("its person said no".to_owned())).boxed());
        let told = |_: Taken| {};
        let [refusing, holding] = [&refuses, &holds].map(|holds| By {
            owner: Some(OWNER),
            vouch: None,
            holds: Some(holds),
            told: &told,
        });
        let joined = home.joined_by(&context, Lets::OwnDevice, &refusing).await;
        assert_eq!(refused(joined), "its person said no");
        let joined = home.joined_by(&context, Lets::OwnDevice, &holding).await;
        let joined = joined.unwrap();
        assert_eq!(joined.owner, OWNER);
        joined.reached.client.status().await.unwrap();
        assert!(home.network.registered().is_empty());
        let joining = joining().public_key();
        assert_eq!(home.halo.path(&joining), Some(halo::Path::Direct));
    });
}

#[test]
fn a_computer_whose_owner_is_asked_goes_on_once_the_owner_says_yes() {
    run(|context| async move {
        let home = Home::of(&context, invite(true)).await;
        let (tell, mut heard) = mpsc::unbounded_channel();
        let told = |taken: Taken| tell.send(taken).unwrap();
        let says_yes = async {
            assert!(heard.recv().await.unwrap().waits);
            home.network.says_yes(&joining().public_key());
        };
        let joined = home.joined(&context, invited_in(), &told);
        let (joined, ()) = tokio::join!(joined, says_yes);
        assert_eq!(joined.unwrap().owner, OWNER);
    });
}

#[test]
fn a_link_that_ends_before_the_owner_says_yes_ends_the_join_and_says_so() {
    run(|context| async move {
        let home = Home::of(&context, invite(true)).await;
        let (tell, mut heard) = mpsc::unbounded_channel();
        let told = |taken: Taken| tell.send(taken).unwrap();
        let goes = async {
            heard.recv().await.unwrap();
            home.halo.hang_up().await;
        };
        let joined = home.joined(&context, invited_in(), &told);
        let (joined, ()) = tokio::join!(joined, goes);
        let why = refused(joined);
        assert!(why.contains(&network()), "{why}");
    });
}

#[test]
fn a_spent_invite_and_a_link_with_none_let_no_computer_in() {
    run(|context| async move {
        let home = Home::of(&context, Held::default()).await;
        let told = |taken: Taken| panic!("{taken:?} was let in by nothing");
        let spent = refused(home.joined(&context, invited_in(), &told).await);
        assert_eq!(spent, "it was used already");
        let uninvited = refused(home.joined(&context, Lets::OwnDevice, &told).await);
        assert!(uninvited.contains("holds no invite"), "{uninvited}");
        assert!(home.network.registered().is_empty());
        let joining = joining().public_key();
        assert_ne!(home.halo.path(&joining), Some(halo::Path::Direct));
    });
}

#[test]
fn a_computer_on_the_homes_own_network_joins_by_a_link_that_names_the_home() {
    run(|context| async move {
        let home = Alone::of(&context, invite(false));
        let named = home.named_at(&["a name with no port", &home.at]);
        let way = ByLink::alone(link(invited_in(), Vec::new(), vec![named]));
        assert!(!way.leads_back());
        let reached = home.reached(&context, &way).await.unwrap();
        let goes_by = reached.seated.as_ref().map(|seated| seated.set());
        assert_eq!(goes_by, Some(seated(0, FIRST).set()));
        let by = By {
            owner: None,
            vouch: None,
            holds: None,
            told: &|_| {},
        };
        let (key, dir) = (joining(), home.dir.path());
        let joined = way.brought_in(reached, &key, &by, dir).await.unwrap();
        assert_eq!(joined.owner, OWNER);
        assert_eq!(home.network.registered(), [me()]);
        let node = home.halo.me().clone();
        assert_eq!(joined.reached.kept(), &Kept::Member(node));
    });
}

#[test]
fn a_link_that_names_a_home_leads_nowhere_from_elsewhere_or_to_another_network() {
    run(|context| async move {
        let home = Alone::of(&context, Held::default());
        let nowhere = home.named_at(&["a name with no port"]);
        let way = ByLink::alone(link(Lets::OwnDevice, Vec::new(), vec![nowhere]));
        let Err(Error::Unreached(why)) = home.reached(&context, &way).await else {
            panic!("reached a home at no address");
        };
        assert!(why.contains("a name with no port"), "{why}");
        let mut of_another = link(
            Lets::OwnDevice,
            Vec::new(),
            vec![home.named_at(&[&home.at])],
        );
        of_another.brings.as_mut().unwrap().genesis = [3; 32];
        let way = ByLink::alone(of_another);
        let Err(Error::Setup(why)) = home.reached(&context, &way).await else {
            panic!("took one network for another");
        };
        assert!(why.contains("another network"), "{why}");
    });
}

#[test]
fn a_network_on_older_programs_is_not_joined_by_its_link() {
    #[derive(BorshSchema)]
    #[allow(dead_code)]
    struct Older {
        op: Asked,
        query: Told,
        reply: Reply,
    }
    run(|_| async move {
        let held = Network::holding(Held::default());
        for (schema, joins) in [
            (borsh::schema_container_of::<Speaks>(), true),
            (borsh::schema_container_of::<Older>(), false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let at = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(axum::serve(listener, routes(&held, &schema)).into_future());
            let client = Client::new(at);
            let dir = tempfile::tempdir().unwrap();
            let by_link = joins_by_link(&client, dir.path(), &held.status()).await;
            assert_eq!(by_link.unwrap(), joins);
        }
    });
}

#[test]
fn a_line_with_a_link_leads_through_the_members_it_names_and_then_an_introducer() {
    let link = "duck://pond-01020304";
    let node = joining().public_key();
    let named = format!("{}@wss://member.example", hex::encode(node.as_ref()));
    let ways = Source::handed(link, &[named, "no member".to_owned()]).unwrap();
    let ways = ways.into_iter().map(|way| match way {
        Source::Network(way) => way.member,
        Source::Address(_) | Source::Access { .. } => panic!("a link leads to its network"),
    });
    let at = "wss://member.example:443".to_owned();
    assert_eq!(ways.collect::<Vec<_>>(), [Some((node, at)), None]);
    let Ok(alone) = Source::read(link) else {
        panic!("a link reads as one");
    };
    assert!(alone.leads_back());
    assert!(alone.leads_to("pond"));
    assert!(!alone.leads_to("home"));
}

#[test]
fn a_link_an_introducer_knows_nothing_of_says_what_each_introducer_answered() {
    run(|context| async move {
        let home = Home::of(&context, Held::default()).await;
        let mut way = home.way(Lets::OwnDevice);
        let brings = way.link.brings.as_mut().unwrap();
        brings.genesis = [3; 32];
        let udp = behind(Kind::Cone, OTHER_HOME, &home.internet);
        let context = context.child("joining");
        let dir = home.dir.path();
        let reached = way.introduced(&context, &joining(), dir, udp, None).await;
        let Err(Error::Unreached(why)) = reached else {
            panic!("reached a network no introducer knows");
        };
        assert!(why.starts_with(&home.meeting.at), "{why}");
    });
}
