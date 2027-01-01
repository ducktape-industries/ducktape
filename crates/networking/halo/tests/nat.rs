// Members behind simulated NATs: which pairs punch through and which stay on the relay, what a home's
// door lets in over IPv6 or an opened port, and how an end that moved or went without a word is linked
// to again.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
use futures::StreamExt as _;
use futures::future::BoxFuture;
use halo::nat::{Host, Internet, Kind, Router};
use halo::quic::Quic;
use halo::{
    Admission, Carries, Class, Config, Coordinator, Door, Halo, Introducer, Lane, Links, Members,
    Path, Pipe, Queues, Reach, Reached, Seat, Streams, Unmet, Verdict,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::watch;

type Context = runtime::Context;

const BULK: &str = "bulk";
const PULLED: u64 = 1 << 20;
const NOWHERE: &str = "127.0.0.9:9";
const NOTHING: Carries = Carries {
    at_once: 0,
    bytes_each: 0,
    bytes_a_day: 0,
};

#[derive(Clone)]
struct Web {
    served: Arc<Mutex<HashMap<String, Arc<Halo>>>>,
    internet: Internet,
    pipes: Arc<watch::Sender<usize>>,
    seeing: Arc<watch::Sender<bool>>,
    cut: Arc<watch::Sender<bool>>,
    ends: Arc<watch::Sender<usize>>,
    relays: Arc<watch::Sender<usize>>,
}

impl Web {
    fn new() -> Web {
        Web {
            served: Arc::default(),
            internet: Internet::default(),
            pipes: Arc::new(watch::channel(0).0),
            seeing: Arc::new(watch::channel(true).0),
            cut: Arc::new(watch::channel(false).0),
            ends: Arc::new(watch::channel(0).0),
            relays: Arc::new(watch::channel(0).0),
        }
    }
}

struct Open(Arc<watch::Sender<usize>>);

impl Drop for Open {
    fn drop(&mut self) {
        self.0.send_modify(|open| *open -= 1);
    }
}

fn counted(pipe: Pipe, web: &Web) -> Pipe {
    web.pipes.send_modify(|open| *open += 1);
    let open = Open(web.pipes.clone());
    let cut = web.cut.subscribe();
    let mut ends = web.ends.subscribe();
    let end = *ends.borrow_and_update();
    let ended = async move {
        let _ = ends.wait_for(|ends| *ends != end).await;
    };
    let recv = pipe
        .recv
        .filter(move |_| futures::future::ready(!*cut.borrow()))
        .take_until(ended)
        .map(move |packet| {
            let _ = &open;
            packet
        });
    Pipe {
        send: pipe.send,
        recv: Box::pin(recv),
    }
}

struct Caller {
    web: Web,
    public: IpAddr,
}

impl Reach for Caller {
    fn relay(&self, https: &str) -> Reached<Pipe> {
        let server = self.web.served.lock().unwrap().get(https).cloned();
        self.web.relays.send_modify(|attempts| *attempts += 1);
        let web = self.web.clone();
        let public = self.public;
        Box::pin(async move {
            let server = server.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
            let (near, far) = Pipe::pair();
            let far = counted(far, &web);
            let held = Arc::new(connections::Connections::default()).open(1);
            tokio::spawn(async move {
                let _ = server.relayed(far, held, Some(public)).await;
            });
            Ok(counted(near, &web))
        })
    }

    fn seen(&self, _: &str, _: SocketAddr) -> Reached<IpAddr> {
        let public = self.public;
        let mut seeing = self.web.seeing.subscribe();
        Box::pin(async move {
            seeing
                .wait_for(|open| *open)
                .await
                .map_err(io::Error::other)?;
            Ok(public)
        })
    }
}

struct Member {
    key: PublicKey,
    halo: Arc<Halo>,
    https: Option<String>,
    router: Arc<Router>,
    host: Arc<Host>,
    bulk: Arc<Streams<Arc<Links>>>,
    at: SocketAddr,
}

fn member(
    context: &Context,
    seed: u64,
    kind: Kind,
    public: Ipv4Addr,
    https: Option<&str>,
    web: &Web,
) -> Member {
    let router = Router::new(kind, public, &web.internet);
    let https = https.map(str::to_owned);
    let member = Member {
        https: https.clone(),
        ..placed(context, seed, &router, None, None, web)
    };
    if let Some(https) = https {
        web.served
            .lock()
            .unwrap()
            .insert(https, member.halo.clone());
    }
    member
}

fn placed(
    context: &Context,
    seed: u64,
    router: &Arc<Router>,
    door: Option<Door>,
    admission: Option<Arc<dyn Admission>>,
    web: &Web,
) -> Member {
    let identity = PrivateKey::from_seed(seed);
    let key = identity.public_key();
    let port = router.free_port().unwrap();
    let host = router.behind(port).unwrap();
    let config = Config {
        egress_bytes_per_sec: None,
        udp: host.clone().into(),
        door,
        queues: Queues::default(),
        reach: Arc::new(Caller {
            web: web.clone(),
            public: router.public(),
        }),
        admission,
        connections: Arc::default(),
        lanes: Some(vec![Lane {
            name: BULK.into(),
            id: 0,
            // Any key that links opens it, as a phone that is no member does.
            cap: Class::Member,
            enabled: true,
            pinned: false,
            since: 0,
        }]),
    };
    let halo = Arc::new(Halo::start(context, identity, config).unwrap());
    let bulk = Arc::new(
        halo.plane()
            .streams(BULK, 64)
            .unwrap_or_else(|_| unreachable!()),
    );
    serve_bulk(bulk.clone());
    Member {
        key,
        halo,
        https: None,
        router: router.clone(),
        host,
        bulk,
        at: SocketAddr::new(router.public(), port),
    }
}

fn seat(members: &[&Member]) {
    seat_with(members, |_| Some(NOWHERE.into()));
}

fn seat_with(members: &[&Member], halo: impl Fn(&Member) -> Option<String>) {
    let seats: Vec<Seat> = members
        .iter()
        .map(|member| Seat {
            key: member.key.clone(),
            halo: halo(member),
            https: member.https.clone(),
            validator: true,
        })
        .collect();
    for member in members {
        member.halo.seat(seats.clone());
    }
}

fn serve_bulk(served: Arc<Streams<Arc<Links>>>) {
    tokio::spawn(async move {
        while let Some(inbound) = served.accept().await {
            let mut left = u64::from_le_bytes(inbound.meta.try_into().unwrap());
            let mut stream = inbound.stream;
            tokio::spawn(async move {
                let chunk = vec![7u8; 64 << 10];
                while left > 0 {
                    let now = left.min(chunk.len() as u64) as usize;
                    if stream.write_all(&chunk[..now]).await.is_err() {
                        return;
                    }
                    left -= now as u64;
                }
                let _ = stream.shutdown().await;
            });
        }
    });
}

async fn pulled(asker: &Member, from: &PublicKey) -> u64 {
    let mut stream = asker
        .bulk
        .open(from, Class::Member, &PULLED.to_le_bytes())
        .await
        .unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.unwrap();
    assert!(answer.iter().all(|byte| *byte == 7));
    answer.len() as u64
}

async fn unrelayed(member: &Member, peer: &PublicKey) {
    let mut changes = member.halo.link_changes(peer);
    loop {
        let paths = member.halo.paths(peer);
        if !paths.is_empty() && !paths.contains(&Path::Relayed) {
            return;
        }
        changes.changed().await.unwrap();
    }
}

async fn dropped_some(router: &Router) {
    router
        .dropped()
        .wait_for(|dropped| *dropped > 0)
        .await
        .unwrap();
}

const NODE: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 2);
const BOX: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 3);
const OTHER_BOX: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 4);
const OTHER_NODE: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 5);

#[test]
fn a_halo_node_learns_a_nodes_key_over_its_wss_address_and_says_why_one_failed() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let node = member(
            &context.child("node"),
            1,
            Kind::Cone,
            NODE,
            Some("wss://node.test"),
            &web,
        );
        let halo_node = member(&context.child("box"), 2, Kind::Cone, BOX, None, &web);
        let key = halo_node.halo.introduce("wss://node.test").await.unwrap();
        assert_eq!(key, node.key);
        let unserved = halo_node.halo.introduce("wss://elsewhere.test").await;
        let said = unserved.unwrap_err().to_string();
        assert_eq!(said, "undialed: io: entity not found");
    });
}

#[test]
fn a_halo_node_with_no_https_punches_through_to_a_node_it_first_reaches_over_the_nodes_https() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let node = member(
            &context.child("node"),
            1,
            Kind::Cone,
            NODE,
            Some("wss://node.test"),
            &web,
        );
        let boxed = member(&context.child("box"), 2, Kind::Cone, BOX, None, &web);
        seat(&[&node, &boxed]);
        boxed.halo.direct(&node.key).await;
        node.halo.direct(&boxed.key).await;
        unrelayed(&boxed, &node.key).await;
        unrelayed(&node, &boxed.key).await;
        assert_eq!(pulled(&boxed, &node.key).await, PULLED);
        assert_eq!(pulled(&node, &boxed.key).await, PULLED);
        assert_eq!(boxed.halo.path(&node.key), Some(Path::Direct));
    });
}

#[test]
fn a_stream_held_on_the_relay_ends_when_the_punch_lands_and_the_websocket_closes() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        web.seeing.send_replace(false);
        let node = member(
            &context.child("node"),
            1,
            Kind::Cone,
            NODE,
            Some("wss://node.test"),
            &web,
        );
        let boxed = member(&context.child("box"), 2, Kind::Cone, BOX, None, &web);
        seat(&[&node, &boxed]);
        boxed.halo.linked(&node.key).await;
        assert_eq!(boxed.halo.path(&node.key), Some(Path::Relayed));
        let mut held = boxed
            .bulk
            .open(&node.key, Class::Member, &u64::MAX.to_le_bytes())
            .await
            .unwrap();
        let mut first = [0u8; 1];
        held.read_exact(&mut first).await.unwrap();
        web.seeing.send_replace(true);
        unrelayed(&boxed, &node.key).await;
        let mut rest = Vec::new();
        assert!(held.read_to_end(&mut rest).await.is_err());
        web.pipes
            .subscribe()
            .wait_for(|open| *open == 0)
            .await
            .unwrap();
        assert_eq!(pulled(&boxed, &node.key).await, PULLED);
        assert_eq!(boxed.halo.path(&node.key), Some(Path::Direct));
    });
}

#[test]
fn two_nodes_behind_cone_routers_punch_through_after_meeting_over_https() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let first = member(
            &context.child("first"),
            1,
            Kind::Cone,
            NODE,
            Some("wss://first.test"),
            &web,
        );
        let second = member(
            &context.child("second"),
            2,
            Kind::Cone,
            BOX,
            Some("wss://second.test"),
            &web,
        );
        seat(&[&first, &second]);
        first.halo.direct(&second.key).await;
        second.halo.direct(&first.key).await;
        unrelayed(&first, &second.key).await;
        assert_eq!(pulled(&first, &second.key).await, PULLED);
        assert_eq!(first.halo.path(&second.key), Some(Path::Direct));
    });
}

#[test]
fn two_boxes_punch_through_to_each_other_once_a_node_passes_on_where_each_is_reached() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let node = member(
            &context.child("node"),
            1,
            Kind::Cone,
            NODE,
            Some("wss://node.test"),
            &web,
        );
        let one = member(&context.child("one"), 2, Kind::Cone, BOX, None, &web);
        let two = member(&context.child("two"), 3, Kind::Cone, OTHER_BOX, None, &web);
        seat(&[&node, &one, &two]);
        one.halo.direct(&two.key).await;
        two.halo.direct(&one.key).await;
        assert_eq!(pulled(&one, &two.key).await, PULLED);
        assert_eq!(one.halo.path(&two.key), Some(Path::Direct));
    });
}

#[test]
fn two_boxes_meet_when_the_relay_that_carried_their_introductions_drops_them_and_closes() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        web.seeing.send_replace(false);
        let node = member(
            &context.child("node"),
            1,
            Kind::Open,
            NODE,
            Some("wss://node.test"),
            &web,
        );
        let one = member(&context.child("one"), 2, Kind::Cone, BOX, None, &web);
        let two = member(&context.child("two"), 3, Kind::Cone, OTHER_BOX, None, &web);
        seat(&[&node, &one, &two]);
        one.halo.linked(&node.key).await;
        two.halo.linked(&node.key).await;
        web.cut.send_replace(true);
        web.seeing.send_replace(true);
        for boxed in [&one, &two] {
            let mut learned = boxed.halo.reached_at();
            learned.wait_for(|at| !at.is_empty()).await.unwrap();
        }
        let node_at = node.at.to_string();
        seat_with(&[&node, &one, &two], |member| {
            match member.key == node.key {
                true => Some(node_at.clone()),
                false => Some(NOWHERE.into()),
            }
        });
        one.halo.direct(&node.key).await;
        two.halo.direct(&node.key).await;
        one.halo.direct(&two.key).await;
        two.halo.direct(&one.key).await;
        assert_eq!(pulled(&one, &two.key).await, PULLED);
        assert_eq!(one.halo.path(&two.key), Some(Path::Direct));
    });
}

#[test]
fn a_halo_node_reaches_a_node_seated_with_no_halo_address_over_its_https_then_punches_through() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let node = member(
            &context.child("node"),
            1,
            Kind::Cone,
            NODE,
            Some("wss://node.test"),
            &web,
        );
        let boxed = member(&context.child("box"), 2, Kind::Cone, BOX, None, &web);
        seat_with(&[&node, &boxed], |_| None);
        boxed.halo.direct(&node.key).await;
        node.halo.direct(&boxed.key).await;
        unrelayed(&boxed, &node.key).await;
        assert_eq!(pulled(&boxed, &node.key).await, PULLED);
        assert_eq!(pulled(&node, &boxed.key).await, PULLED);
        assert_eq!(boxed.halo.path(&node.key), Some(Path::Direct));
    });
}

#[test]
fn behind_a_symmetric_router_the_punch_is_dropped_and_the_relayed_link_carries_the_stream() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let node = member(
            &context.child("node"),
            1,
            Kind::Cone,
            NODE,
            Some("wss://node.test"),
            &web,
        );
        let boxed = member(&context.child("box"), 2, Kind::Symmetric, BOX, None, &web);
        seat(&[&node, &boxed]);
        boxed.halo.linked(&node.key).await;
        dropped_some(&node.router).await;
        dropped_some(&boxed.router).await;
        assert_eq!(boxed.halo.path(&node.key), Some(Path::Relayed));
        assert_eq!(pulled(&boxed, &node.key).await, PULLED);
        assert_eq!(pulled(&node, &boxed.key).await, PULLED);
        assert_eq!(boxed.halo.path(&node.key), Some(Path::Relayed));
    });
}

#[test]
fn a_relayed_link_whose_websocket_ends_is_lost_and_dialed_again_over_https() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        web.seeing.send_replace(false);
        let node = member(
            &context.child("node"),
            1,
            Kind::Cone,
            NODE,
            Some("wss://node.test"),
            &web,
        );
        let boxed = member(&context.child("box"), 2, Kind::Cone, BOX, None, &web);
        seat_with(&[&node, &boxed], |_| None);
        boxed.halo.linked(&node.key).await;
        assert_eq!(boxed.halo.path(&node.key), Some(Path::Relayed));
        let mut relays = web.relays.subscribe();
        let dialed = *relays.borrow_and_update();
        web.ends.send_modify(|ends| *ends += 1);
        relays.wait_for(|relays| *relays > dialed).await.unwrap();
        boxed.halo.linked(&node.key).await;
        assert_eq!(pulled(&boxed, &node.key).await, PULLED);
        assert_eq!(boxed.halo.path(&node.key), Some(Path::Relayed));
    });
}

#[test]
fn an_https_connection_demand_retries_after_an_earlier_relay_refusal() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        web.seeing.send_replace(false);
        let node = member(
            &context.child("node"),
            1,
            Kind::Cone,
            NODE,
            Some("wss://node.test"),
            &web,
        );
        let boxed = member(&context.child("box"), 2, Kind::Symmetric, BOX, None, &web);
        let served = web
            .served
            .lock()
            .unwrap()
            .remove("wss://node.test")
            .unwrap();
        seat_with(&[&node, &boxed], |_| None);
        let refused = boxed.halo.sought(&node.key).await;
        assert_eq!(refused, Err(vec![(node.key.clone(), Unmet::Unreached)]));
        web.served
            .lock()
            .unwrap()
            .insert("wss://node.test".into(), served);
        assert_eq!(pulled(&boxed, &node.key).await, PULLED);
        assert_eq!(boxed.halo.path(&node.key), Some(Path::Relayed));
    });
}

#[test]
fn behind_a_firewall_refusing_every_udp_send_a_halo_node_reads_through_the_relayed_link() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let node = member(
            &context.child("node"),
            1,
            Kind::Cone,
            NODE,
            Some("wss://node.test"),
            &web,
        );
        let boxed = member(&context.child("box"), 2, Kind::Firewalled, BOX, None, &web);
        let key = boxed.halo.introduce("wss://node.test").await.unwrap();
        assert_eq!(key, node.key);
        let boxed_at = boxed.at.to_string();
        seat_with(&[&node, &boxed], |member| {
            (member.key == boxed.key).then(|| boxed_at.clone())
        });
        boxed.halo.linked(&node.key).await;
        assert_eq!(boxed.halo.path(&node.key), Some(Path::Relayed));
        assert_eq!(pulled(&boxed, &node.key).await, PULLED);
        assert_eq!(pulled(&node, &boxed.key).await, PULLED);
        assert_eq!(boxed.halo.path(&node.key), Some(Path::Relayed));
    });
}

const MEETING: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const NODE_SIX: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 2, 0, 0, 0, 0, 2);
const BOX_SIX: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 3, 0, 0, 0, 0, 3);
const DOOR: u16 = 50060;

struct LetsIn;

impl Admission for LetsIn {
    fn admits(&self, _: PublicKey, _: Option<Vec<u8>>) -> BoxFuture<'static, Verdict> {
        Box::pin(futures::future::ready(Verdict::Admitted))
    }

    fn strangers(&self) -> bool {
        true
    }
}

fn door(router: &Arc<Router>) -> (Arc<Host>, Door) {
    let host = router.behind_both(DOOR).unwrap();
    let door = Door {
        udp: host.clone().into(),
        opened: None,
    };
    (host, door)
}

struct Met {
    phone: Member,
    phones_door: Arc<Host>,
    home: Member,
    homes_door: Arc<Host>,
    meeting: PublicKey,
    _coordinator: Coordinator,
}

/// A home its coordinator sees, and that no phone has called yet.
struct Awaiting {
    home: Member,
    homes_door: Arc<Host>,
    meeting: PublicKey,
    coordinator: Coordinator,
}

type Opened = watch::Receiver<Option<SocketAddr>>;

fn meets_at(member: &Member, meeting: &PublicKey) {
    member.halo.coordinate([Seat {
        key: meeting.clone(),
        halo: Some(format!("{MEETING}:9100")),
        https: None,
        validator: false,
    }]);
}

fn calling(
    context: &Context,
    router: &Arc<Router>,
    meeting: &PublicKey,
    home: &PublicKey,
    web: &Web,
) -> (Member, Arc<Host>) {
    let (host, door) = door(router);
    let phone = placed(context, 2, router, Some(door), None, web);
    meets_at(&phone, meeting);
    phone.halo.peer([Seat {
        key: home.clone(),
        halo: None,
        https: None,
        validator: false,
    }]);
    (phone, host)
}

async fn awaiting(
    context: &Context,
    home: &Arc<Router>,
    opened: Option<Opened>,
    web: &Web,
) -> Awaiting {
    let coordinating = PrivateKey::from_seed(9);
    let meeting = coordinating.public_key();
    let met_at = Router::new(Kind::Open, MEETING, &web.internet);
    let udp = met_at.behind(9100).unwrap().into();
    let coordinator = Coordinator::start(
        &context.child("meeting"),
        coordinating,
        udp,
        Introducer::unkept(NOTHING),
    )
    .unwrap();
    let (homes_door, entrance) = door(home);
    let entrance = Door { opened, ..entrance };
    let admission = Some(Arc::new(LetsIn) as Arc<dyn Admission>);
    let home = placed(
        &context.child("home"),
        1,
        home,
        Some(entrance),
        admission,
        web,
    );
    meets_at(&home, &meeting);
    let outside = home.router.public();
    let mut learned = home.halo.reached_at();
    learned
        .wait_for(|at| at.iter().any(|at| at.ip() == outside))
        .await
        .unwrap();
    Awaiting {
        home,
        homes_door,
        meeting,
        coordinator,
    }
}

async fn met(
    context: &Context,
    phone: &Arc<Router>,
    home: &Arc<Router>,
    opened: Option<Opened>,
    web: &Web,
) -> Met {
    let Awaiting {
        home,
        homes_door,
        meeting,
        coordinator,
    } = awaiting(context, home, opened, web).await;
    let (phone, phones_door) = calling(&context.child("phone"), phone, &meeting, &home.key, web);
    Met {
        phone,
        phones_door,
        home,
        homes_door,
        meeting,
        _coordinator: coordinator,
    }
}

async fn links(met: &Met) {
    let sought = met.phone.halo.sought(&met.home.key).await;
    assert!(sought.is_ok(), "{sought:?}");
    assert_eq!(met.phone.halo.path(&met.home.key), Some(Path::Direct));
    met.home.halo.direct(&met.phone.key).await;
}

#[test]
fn a_phone_whose_carrier_loses_its_answer_to_a_stranger_reaches_home_where_it_knew_home_to_be() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let router = Router::new(Kind::Cone, NODE, &web.internet);
        let awaiting = awaiting(&context, &router, None, &web).await;
        let home = &awaiting.home;
        let carrier = Router::new(Kind::Carrier, BOX, &web.internet);
        let phone = placed(&context.child("phone"), 2, &carrier, None, None, &web);
        phone.halo.peer_at(&home.key, vec![home.at.to_string()]);
        dropped_some(&router).await;
        meets_at(&phone, &awaiting.meeting);
        let sought = phone.halo.sought(&home.key).await;
        assert!(sought.is_ok(), "{sought:?}");
        assert_eq!(phone.halo.path(&home.key), Some(Path::Direct));
        assert_eq!(pulled(&phone, &home.key).await, PULLED);
    });
}

#[test]
fn a_coordinators_word_is_told_while_the_address_a_key_was_given_at_is_dialed_still() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let phone = Router::new(Kind::Cone, BOX, &web.internet);
        let home = Router::new(Kind::Cone, NODE, &web.internet);
        let met = met(&context, &phone, &home, None, &web).await;
        let absent = PrivateKey::from_seed(4).public_key();
        let nobody_there = SocketAddr::new(OTHER_NODE.into(), 9100);
        met.phone
            .halo
            .peer_at(&absent, vec![nobody_there.to_string()]);
        let sought = met.phone.halo.sought(&absent).await;
        assert_eq!(sought, Err(vec![(met.meeting.clone(), Unmet::Unlinked)]));
    });
}

#[test]
fn a_phone_behind_a_symmetric_router_reaches_home_over_ipv6() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let phone = Router::with_six(Kind::Symmetric, BOX, BOX_SIX, &web.internet);
        let home = Router::with_six(Kind::Cone, NODE, NODE_SIX, &web.internet);
        links(&met(&context, &phone, &home, None, &web).await).await;
    });
}

#[test]
fn a_phone_behind_a_symmetric_router_reaches_home_at_the_port_its_router_opened() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let phone = Router::new(Kind::Symmetric, BOX, &web.internet);
        let home = Router::new(Kind::Symmetric, NODE, &web.internet);
        let (says, opened) = watch::channel(None);
        let met = met(&context, &phone, &home, Some(opened), &web).await;
        dropped_some(&phone).await;
        dropped_some(&home).await;
        assert_eq!(met.phone.halo.path(&met.home.key), None);
        home.opens(DOOR);
        says.send_replace(Some(SocketAddr::new(NODE.into(), DOOR)));
        links(&met).await;
    });
}

#[test]
fn a_phone_behind_a_symmetric_router_reaches_home_at_the_port_a_person_opened() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let phone = Router::new(Kind::Symmetric, BOX, &web.internet);
        let home = Router::new(Kind::Cone, NODE, &web.internet);
        let nothing_opened = watch::channel(None).1;
        home.opens(DOOR);
        links(&met(&context, &phone, &home, Some(nothing_opened), &web).await).await;
    });
}

#[test]
fn a_stranger_is_turned_away_at_the_door_whatever_the_main_socket_takes() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let phone = Router::new(Kind::Cone, BOX, &web.internet);
        let home = Router::new(Kind::Cone, NODE, &web.internet);
        let met = met(&context, &phone, &home, None, &web).await;
        links(&met).await;
        home.opens(DOOR);
        home.opens(met.home.at.port());
        let stranger = PrivateKey::from_seed(3);
        let known = Arc::new(Members::default());
        known.seat([Seat {
            key: met.home.key.clone(),
            halo: None,
            https: None,
            validator: false,
        }]);
        let elsewhere = Router::new(Kind::Open, OTHER_BOX, &web.internet);
        let dialing = Quic::bind(elsewhere.behind(9100).unwrap(), &stranger, known).unwrap();
        let taken = async |port: u16| {
            let at = SocketAddr::new(NODE.into(), port);
            match dialing.dial(&met.home.key, at).await {
                Ok(link) => link.accept_uni().await.is_ok(),
                Err(_) => false,
            }
        };
        let linked = || {
            let connected = met.home.halo.connected();
            connected.iter().any(|to| to.key == stranger.public_key())
        };
        assert!(!taken(DOOR).await);
        assert!(!linked());
        assert!(taken(met.home.at.port()).await);
    });
}

async fn leads_to(member: &Member, peer: &PublicKey, there: SocketAddr) {
    let mut changes = member.halo.link_changes(peer);
    while member.halo.standing(peer) != Some(there) {
        let holds = !member.halo.paths(peer).is_empty();
        assert!(holds, "the old link went before another stood");
        changes.changed().await.unwrap();
    }
}

#[test]
fn a_phone_or_a_home_that_moves_is_linked_to_where_it_is_before_its_old_link_ends() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let first = Router::new(Kind::Cone, BOX, &web.internet);
        let home = Router::new(Kind::Cone, NODE, &web.internet);
        let met = met(&context, &first, &home, None, &web).await;
        links(&met).await;
        let (phone, home) = (&met.phone, &met.home);
        let nowhere = Router::new(Kind::Cone, MEETING, &Internet::default());
        let moves = [
            (phone, &met.phones_door, home, OTHER_BOX),
            (home, &met.homes_door, phone, OTHER_NODE),
        ];
        for (mover, door, far, public) in moves {
            let there = Router::new(Kind::Cone, public, &web.internet);
            for behind in [&nowhere, &there] {
                door.moves_behind(behind).unwrap();
                mover.host.moves_behind(behind).unwrap();
            }
            let there = SocketAddr::new(public.into(), mover.at.port());
            leads_to(far, &mover.key, there).await;
            mover.halo.direct(&far.key).await;
        }
    });
}

#[test]
fn a_home_or_a_phone_whose_router_started_again_untold_is_linked_to_before_its_old_link_ends() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let phone = Router::new(Kind::Cone, BOX, &web.internet);
        let home = Router::new(Kind::Cone, NODE, &web.internet);
        let met = met(&context, &phone, &home, None, &web).await;
        links(&met).await;
        let (phone, home) = (&met.phone, &met.home);
        let restarts = [
            (home, &met.homes_door, phone, OTHER_NODE),
            (phone, &met.phones_door, home, OTHER_BOX),
        ];
        for (moved, door, far, public) in restarts {
            let router = moved.router.started_again(public);
            door.moves_untold(&router).unwrap();
            moved.host.moves_untold(&router).unwrap();
            for (sender, to) in [(phone, home), (home, phone)] {
                let (bulk, to) = (sender.bulk.clone(), to.key.clone());
                tokio::spawn(async move {
                    let _ = bulk.open(&to, Class::Member, &PULLED.to_le_bytes()).await;
                });
            }
            let there = SocketAddr::new(public.into(), moved.at.port());
            leads_to(far, &moved.key, there).await;
            moved.halo.direct(&far.key).await;
        }
        assert_eq!(pulled(phone, &home.key).await, PULLED);
    });
}

#[test]
fn a_phone_that_let_its_coordinators_go_hears_that_it_moved_and_names_them_again() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let phone = Router::new(Kind::Cone, BOX, &web.internet);
        let home = Router::new(Kind::Cone, NODE, &web.internet);
        let met = met(&context, &phone, &home, None, &web).await;
        links(&met).await;
        met.phone.halo.coordinate([]);
        let router = Router::new(Kind::Cone, OTHER_BOX, &web.internet);
        met.phones_door.moves_behind(&router).unwrap();
        met.phone.host.moves_behind(&router).unwrap();
        met.phone.halo.strayed(&met.home.key).await;
        meets_at(&met.phone, &met.meeting);
        let there = SocketAddr::new(OTHER_BOX.into(), met.phone.at.port());
        leads_to(&met.home, &met.phone.key, there).await;
    });
}

#[test]
fn a_phone_gone_without_a_word_and_back_is_linked_to_before_its_old_link_ends() {
    runtime::Runner::default().start(|context| async move {
        let web = Web::new();
        let router = Router::new(Kind::Cone, BOX, &web.internet);
        let home = Router::new(Kind::Cone, NODE, &web.internet);
        let met = met(&context, &router, &home, None, &web).await;
        links(&met).await;
        let (gone, home) = (&met.phone, &met.home);
        let nowhere = Router::new(Kind::Cone, BOX, &Internet::default());
        met.phones_door.moves_behind(&nowhere).unwrap();
        gone.host.moves_behind(&nowhere).unwrap();
        let _its_port = router.behind(gone.at.port()).unwrap();
        let back = context.child("back");
        let (phone, _door) = calling(&back, &router, &met.meeting, &home.key, &web);
        let there = SocketAddr::new(BOX.into(), phone.at.port());
        leads_to(home, &phone.key, there).await;
        phone.halo.direct(&home.key).await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_coordinator_lets_go_of_the_link_of_a_caller_that_moved_to_another_router() {
    let internet = Internet::default();
    let behind = |kind, public| {
        let router = Router::new(kind, public, &internet);
        router.behind(9100).unwrap()
    };
    let coordinating = PrivateKey::from_seed(9);
    let coordinator = Quic::coordinating(
        behind(Kind::Open, NODE),
        &coordinating,
        Arc::new(Members::default()),
        0,
    )
    .unwrap();
    let phone = behind(Kind::Cone, BOX);
    let members = Arc::new(Members::default());
    members.coordinate([Seat {
        key: coordinating.public_key(),
        halo: None,
        https: None,
        validator: false,
    }]);
    let caller = Quic::bind(phone.clone(), &PrivateKey::from_seed(2), members).unwrap();
    let key = coordinating.public_key();
    let dialed = caller.dial(&key, SocketAddr::new(NODE.into(), 9100));
    let answered = async {
        coordinator
            .endpoint()
            .accept()
            .await
            .unwrap()
            .await
            .unwrap()
    };
    let (dialed, answered) = futures::join!(dialed, answered);
    let dialed = dialed.unwrap();
    phone
        .moves_behind(&Router::new(Kind::Cone, OTHER_BOX, &internet))
        .unwrap();
    let mut said = dialed.open_uni().await.unwrap();
    said.write_all(b"from elsewhere").await.unwrap();
    let heard = answered.accept_uni().await;
    assert!(
        heard.is_err(),
        "the coordinator followed a caller that moved"
    );
}

#[tokio::test(start_paused = true)]
async fn a_dial_whose_first_packets_are_lost_links_by_itself_once_they_pass() {
    let internet = Internet::default();
    let behind = |public| {
        let router = Router::new(Kind::Open, public, &internet);
        router.behind(9100).unwrap()
    };
    let called = PrivateKey::from_seed(9);
    let key = called.public_key();
    let members = Arc::new(Members::default());
    members.coordinate([Seat {
        key: key.clone(),
        halo: None,
        https: None,
        validator: false,
    }]);
    let phone = behind(BOX);
    let caller = Quic::bind(phone, &PrivateKey::from_seed(2), members).unwrap();
    let dialed = caller.dial(&key, SocketAddr::new(NODE.into(), 9100));
    let passed = async {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let node = behind(NODE);
        let node = Quic::coordinating(node, &called, Arc::new(Members::default()), 0).unwrap();
        let answered = node.endpoint().accept().await.unwrap().await;
        (node, answered.unwrap())
    };
    let (dialed, _answered) = futures::join!(dialed, passed);
    assert!(dialed.is_ok(), "the dial gave up: {:?}", dialed.err());
}
