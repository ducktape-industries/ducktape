// A placed program's lanes on halo's sim medium: a peer's stream is announced and read by the
// program's asks, its own streams and batches reach the peers, routes and pipes forward with no
// run, a run's streams go when it ends, and a run ends when the stream it was handed does. A feed one
// run says is written to a stream another run let hear it, once both the run and its code are gone.
use std::sync::{Arc, Mutex};

use abi::reason;
use abi::role::halo::{Arrived, Batch, Coordinator, Event, HttpAsked, KeptPeer, LaneAsk, StreamId};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use halo::nat::Internet;
use halo::sim::{SimLink, SimNet};
use halo::{Class, Error, Lane, LaneId, Members, Pacer, Plane, Refusal, Seat};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio_util::sync::CancellationToken;

use super::{
    ARRIVALS, Arrival, Custody, Doors, Feeds, Held, Knock, Lanes, Lived, Peer, Reaching, Whole,
};
use crate::reach::tests::HOME;

const LIVE: &str = "huddle/live";
const OTHER: &str = "tour/live";

struct Net {
    planes: Vec<Plane<SimLink>>,
    keys: Vec<PublicKey>,
}

#[derive(Default)]
struct Told {
    peered: Mutex<Vec<(PublicKey, String)>>,
    kept: Mutex<Vec<(Vec<Seat>, Vec<Seat>)>>,
}

impl Reaching for Told {
    fn peer(&self, key: PublicKey, at: String) {
        self.peered.lock().unwrap().push((key, at));
    }

    fn keep(&self, peers: Vec<Seat>, coordinators: Vec<Seat>) {
        self.kept.lock().unwrap().push((peers, coordinators));
    }

    fn let_go(&self) {
        self.peered.lock().unwrap().clear();
        self.kept.lock().unwrap().clear();
    }
}

type Peered = Arc<Told>;

fn lane(name: &str, id: LaneId) -> Lane {
    Lane {
        name: name.into(),
        id,
        cap: Class::Client,
        enabled: true,
        pinned: false,
        since: 0,
    }
}

fn net(nodes: u64) -> Net {
    let keys: Vec<PublicKey> = (1..=nodes)
        .map(|seed| PrivateKey::from_seed(seed).public_key())
        .collect();
    let members = Arc::new(Members::default());
    members.seat(keys.iter().cloned().map(|key| Seat {
        key,
        halo: Some("localhost:1".into()),
        https: None,
        validator: true,
    }));
    let sim = SimNet::new();
    let planes = keys
        .iter()
        .map(|key| {
            let plane = Plane::new(
                Arc::new(sim.join(key.clone())),
                members.clone(),
                Pacer::unlimited(),
            );
            plane.lanes(vec![lane(LIVE, 1), lane(OTHER, 2)]);
            plane
        })
        .collect();
    Net { planes, keys }
}

type Binding = (Lanes<SimLink>, mpsc::UnboundedReceiver<Arrival>, Peered);

fn bound(net: &Net) -> Binding {
    bound_as(net, "huddle", &[])
}

fn bound_as(net: &Net, program: &str, earlier: &[String]) -> Binding {
    let peered: Peered = Arc::default();
    let peer: Peer = peered.clone();
    let (lanes, arrivals) = Lanes::unbound(
        net.planes[0].clone(),
        peer,
        program,
        earlier,
        Doors::default(),
    );
    lanes.reconcile();
    (lanes, arrivals, peered)
}

async fn next(arrivals: &mut mpsc::UnboundedReceiver<Arrival>) -> (String, Arrived) {
    match arrivals.recv().await.map(|arrival| arrival.event) {
        Some(Event::Lane { lane, arrived }) => (lane, arrived),
        other => panic!("a lane event, not {other:?}"),
    }
}

type Streamed = (StreamId, Vec<u8>, Vec<u8>, Custody);

async fn opened(arrivals: &mut mpsc::UnboundedReceiver<Arrival>) -> Streamed {
    let arrival = arrivals.recv().await.unwrap();
    match arrival.event {
        Event::Lane {
            lane,
            arrived: Arrived::Opened { stream, from, meta },
        } => {
            assert_eq!(lane, LIVE);
            (stream, from, meta, arrival.custody)
        }
        other => panic!("an opened stream, not {other:?}"),
    }
}

fn handed_stream(event: &Event) -> StreamId {
    match event {
        Event::Lane {
            arrived: Arrived::Opened { stream, .. },
            ..
        } => *stream,
        other => panic!("an opened stream, not {other:?}"),
    }
}

async fn read(held: &Held<'_, SimLink>, stream: StreamId) -> Vec<u8> {
    held.asked(LaneAsk::Read { stream }).await.unwrap()
}

async fn write(held: &Held<'_, SimLink>, stream: StreamId, bytes: &[u8]) {
    let wrote = LaneAsk::Write {
        stream,
        bytes: bytes.to_vec(),
    };
    held.asked(wrote).await.unwrap();
}

async fn open(held: &Held<'_, SimLink>, to: &PublicKey, at: Option<&str>) -> StreamId {
    let open = LaneAsk::Open {
        lane: LIVE.into(),
        to: to.as_ref().to_vec(),
        at: at.map(str::to_owned),
        meta: b"meta".to_vec(),
    };
    abi::decode(&held.asked(open).await.unwrap()).unwrap()
}

fn batch(datagrams: &[&[u8]]) -> Batch {
    let mut batch = Batch::default();
    for datagram in datagrams {
        batch.push(datagram);
    }
    batch
}

fn keyed(keys: &[PublicKey]) -> Vec<Vec<u8>> {
    keys.iter().map(|key| key.as_ref().to_vec()).collect()
}

#[tokio::test]
async fn a_peers_stream_is_announced_then_read_and_answered_by_the_programs_asks() {
    let net = net(2);
    let (lanes, mut arrivals, _) = bound(&net);
    let peer = net.planes[1].streams(LIVE, 4).unwrap();
    let mut stream = peer
        .open(&net.keys[0], Class::Client, b"hello")
        .await
        .unwrap();
    stream.write_all(b"ping").await.unwrap();

    let (opened, from, meta, _custody) = opened(&mut arrivals).await;
    let held = lanes.held(&Feeds::default());
    assert_eq!(from, net.keys[1].as_ref().to_vec());
    assert_eq!(meta, b"hello".to_vec());
    assert_eq!(read(&held, opened).await, b"ping".to_vec());

    write(&held, opened, b"pong").await;
    let mut answer = [0; 4];
    stream.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"pong");

    stream.shutdown().await.unwrap();
    assert_eq!(read(&held, opened).await, Vec::<u8>::new());
}

#[tokio::test]
async fn a_streams_read_half_goes_at_its_end_and_its_write_half_still_answers() {
    let net = net(2);
    let (lanes, mut arrivals, _) = bound(&net);
    let peer = net.planes[1].streams(LIVE, 4).unwrap();
    let mut stream = peer.open(&net.keys[0], Class::Client, b"").await.unwrap();
    stream.shutdown().await.unwrap();

    let (opened, _, _, _custody) = opened(&mut arrivals).await;
    let held = lanes.held(&Feeds::default());
    assert_eq!(read(&held, opened).await, Vec::<u8>::new());
    let reread = held.asked(LaneAsk::Read { stream: opened }).await;
    assert_eq!(reread.unwrap_err().reason, abi::reason::NOT_FOUND);

    write(&held, opened, b"told").await;
    let mut answer = [0; 4];
    stream.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"told");
}

#[tokio::test]
async fn the_streams_a_run_was_handed_and_opened_go_when_it_ends() {
    let net = net(2);
    let (lanes, mut arrivals, _) = bound(&net);
    let peer = net.planes[1].streams(LIVE, 4).unwrap();
    let _stream = peer.open(&net.keys[0], Class::Client, b"").await.unwrap();
    let (handed, _, _, custody) = opened(&mut arrivals).await;
    let mine = {
        let run = lanes.held(&Feeds::default());
        open(&run, &net.keys[1], None).await
    };
    drop(custody);

    let later = lanes.held(&Feeds::default());
    for stream in [handed, mine] {
        let wrote = LaneAsk::Write {
            stream,
            bytes: b"late".to_vec(),
        };
        let refused = later.asked(wrote).await.unwrap_err();
        assert_eq!(refused.reason, abi::reason::NOT_FOUND);
    }
}

#[tokio::test]
async fn a_lane_outside_the_programs_name_is_left_unbound() {
    let net = net(2);
    let (_lanes, _arrivals, _) = bound(&net);
    let peer = net.planes[1].streams(OTHER, 4).unwrap();
    let refused = peer.open(&net.keys[0], Class::Client, b"").await;
    let reason = match refused {
        Err(Error::Refused { reason, .. }) => Some(reason),
        _ => None,
    };
    assert_eq!(reason, Some(Refusal::Unbound));
}

#[tokio::test]
async fn a_renamed_program_binds_the_lanes_named_under_an_id_it_had_before() {
    let net = net(2);
    let earlier = ["huddle".to_owned()];
    let (lanes, mut arrivals, _) = bound_as(&net, "ducktape-industries/huddle", &earlier);
    let peer = net.planes[1].streams(LIVE, 4).unwrap();
    let mut stream = peer.open(&net.keys[0], Class::Client, b"").await.unwrap();
    stream.write_all(b"ping").await.unwrap();
    let (opened, _, _, _custody) = opened(&mut arrivals).await;
    let held = lanes.held(&Feeds::default());
    assert_eq!(read(&held, opened).await, b"ping".to_vec());

    let other = net.planes[1].streams(OTHER, 4).unwrap();
    let refused = other.open(&net.keys[0], Class::Client, b"").await;
    let reason = match refused {
        Err(Error::Refused { reason, .. }) => Some(reason),
        _ => None,
    };
    assert_eq!(reason, Some(Refusal::Unbound));
}

#[tokio::test]
async fn a_stream_the_program_opens_carries_its_meta_and_reads_the_answer() {
    let net = net(2);
    let (lanes, _arrivals, peered) = bound(&net);
    let held = lanes.held(&Feeds::default());
    let peer = net.planes[1].streams(LIVE, 4).unwrap();
    let stream = open(&held, &net.keys[1], Some("far.example:9100")).await;
    write(&held, stream, b"ask").await;

    let mut inbound = peer.accept().await.unwrap();
    assert_eq!(inbound.from, net.keys[0]);
    assert_eq!(inbound.meta, b"meta".to_vec());
    let mut got = [0; 3];
    inbound.stream.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"ask");
    inbound.stream.write_all(b"told").await.unwrap();

    assert_eq!(read(&held, stream).await, b"told".to_vec());
    let told = peered.peered.lock().unwrap().clone();
    assert_eq!(
        told,
        vec![(net.keys[1].clone(), "far.example:9100".to_owned())]
    );
}

#[tokio::test]
async fn a_stream_that_does_not_open_is_refused_as_away_only_where_the_peer_is_gone() {
    let net = net(2);
    let (lanes, _arrivals, _) = bound(&net);
    let held = lanes.held(&Feeds::default());
    let refused = async |lane: &str, to: &PublicKey| {
        let open = LaneAsk::Open {
            lane: lane.into(),
            to: to.as_ref().to_vec(),
            at: None,
            meta: Vec::new(),
        };
        held.asked(open).await.unwrap_err().reason
    };
    let gone = PrivateKey::from_seed(9).public_key();
    assert_eq!(refused(LIVE, &gone).await, reason::AWAY);
    assert_eq!(
        refused(LIVE, &net.keys[1]).await,
        reason::WRONG_STATE,
        "it answered that it binds no such lane"
    );
    assert_eq!(
        refused(OTHER, &gone).await,
        reason::NOT_FOUND,
        "this end binds no such lane"
    );
}

#[tokio::test]
async fn a_keep_hands_the_halo_its_peers_with_or_without_an_address_and_their_coordinators() {
    let net = net(3);
    let (lanes, _arrivals, peered) = bound(&net);
    let held = lanes.held(&Feeds::default());
    let coordinating = PrivateKey::from_seed(9).public_key();
    let keep = LaneAsk::Keep {
        peers: vec![
            KeptPeer {
                key: net.keys[1].as_ref().to_vec(),
                at: None,
            },
            KeptPeer {
                key: net.keys[2].as_ref().to_vec(),
                at: Some("far.example:9100".into()),
            },
        ],
        coordinators: vec![Coordinator {
            key: coordinating.as_ref().to_vec(),
            at: "relay.example:9100".into(),
        }],
    };
    held.asked(keep).await.unwrap();
    let seat = |key: &PublicKey, halo: Option<&str>| Seat {
        key: key.clone(),
        halo: halo.map(str::to_owned),
        https: None,
        validator: false,
    };
    let peers = vec![
        seat(&net.keys[1], None),
        seat(&net.keys[2], Some("far.example:9100")),
    ];
    let coordinators = vec![seat(&coordinating, Some("relay.example:9100"))];
    assert_eq!(*peered.kept.lock().unwrap(), vec![(peers, coordinators)]);
    let unreadable = LaneAsk::Keep {
        peers: vec![KeptPeer {
            key: vec![1, 2, 3],
            at: None,
        }],
        coordinators: Vec::new(),
    };
    assert!(held.asked(unreadable).await.is_err());
    assert_eq!(
        peered.kept.lock().unwrap().len(),
        1,
        "an unreadable key keeps nothing"
    );
}

#[test]
fn a_placement_that_keeps_other_networks_relays_has_its_halo_welcome_strangers_while_it_lives() {
    use commonware_runtime::Runner as _;
    commonware_runtime::tokio::Runner::default().start(|context| async move {
        let (udp, _) = crate::reach::tests::open(HOME, &Internet::default());
        let config = halo::Config {
            egress_bytes_per_sec: None,
            udp,
            door: None,
            queues: halo::Queues::default(),
            reach: halo::Https::shared(),
            admission: None,
            connections: Arc::default(),
            lanes: None,
        };
        let halo = halo::Halo::start(&context, PrivateKey::from_seed(1), config).unwrap();
        let welcomes = || halo.members().welcomes_strangers();
        let placed = super::peer_through(&halo.peering());
        let opened = PrivateKey::from_seed(2).public_key();
        placed.peer(opened, "127.0.0.1:1".to_owned());
        assert!(!welcomes(), "a peer a stream is opened to is no network");
        for lets_go in [super::Reaching::let_go, |_: &dyn super::Reaching| {}] {
            placed.keep(Vec::new(), Vec::new());
            assert!(welcomes(), "a network linked with none yet is met too");
            lets_go(&*placed);
        }
        drop(placed);
        assert!(!welcomes());
    });
}

#[tokio::test]
async fn one_send_carries_the_whole_batch_to_every_peer_named() {
    let net = net(3);
    let (lanes, _arrivals, _) = bound(&net);
    let held = lanes.held(&Feeds::default());
    let peers = [
        net.planes[1].datagrams(LIVE, 8).unwrap(),
        net.planes[2].datagrams(LIVE, 8).unwrap(),
    ];
    let send = LaneAsk::Send {
        lane: LIVE.into(),
        to: keyed(&net.keys[1..]),
        batch: batch(&[b"one", b"two"]),
    };
    held.asked(send).await.unwrap();
    for peer in &peers {
        let mut got = vec![peer.recv().await.1, peer.recv().await.1];
        got.sort();
        assert_eq!(got, vec![b"one".to_vec(), b"two".to_vec()]);
    }
}

#[tokio::test]
async fn a_batch_whose_ends_fall_outside_its_bytes_is_refused() {
    let net = net(2);
    let (lanes, _arrivals, _) = bound(&net);
    let held = lanes.held(&Feeds::default());
    let send = LaneAsk::Send {
        lane: LIVE.into(),
        to: keyed(&net.keys[1..]),
        batch: Batch {
            bytes: b"ab".to_vec(),
            ends: vec![1, 9],
        },
    };
    let refused = held.asked(send).await.unwrap_err();
    assert_eq!(refused.reason, abi::reason::INVALID_INPUT);
}

#[tokio::test]
async fn a_routed_datagram_is_forwarded_by_the_host_and_the_rest_handed_on() {
    let net = net(3);
    let (lanes, mut arrivals, _) = bound(&net);
    let held = lanes.held(&Feeds::default());
    let sender = net.planes[1].datagrams(LIVE, 8).unwrap();
    let subscriber = net.planes[2].datagrams(LIVE, 8).unwrap();
    let route = LaneAsk::Route {
        lane: LIVE.into(),
        prefix: b"t1".to_vec(),
        to: keyed(&net.keys[1..]),
    };
    held.asked(route).await.unwrap();

    sender.send(&net.keys[0], b"t1-frame").await.unwrap();
    sender.send(&net.keys[0], b"t2-frame").await.unwrap();

    assert_eq!(
        subscriber.recv().await,
        (net.keys[0].clone(), b"t1-frame".to_vec())
    );
    let (_, arrived) = next(&mut arrivals).await;
    assert_eq!(
        arrived,
        Arrived::Datagrams {
            from: keyed(&net.keys[1..2]),
            batch: batch(&[b"t2-frame"]),
        }
    );
}

#[tokio::test]
async fn a_piped_stream_is_copied_after_the_programs_header_and_finished_with_it() {
    let net = net(3);
    let (lanes, mut arrivals, _) = bound(&net);
    let publisher = net.planes[1].streams(LIVE, 4).unwrap();
    let subscriber = net.planes[2].streams(LIVE, 4).unwrap();
    let mut published = publisher
        .open(&net.keys[0], Class::Client, b"")
        .await
        .unwrap();
    let (from, _, _, _custody) = opened(&mut arrivals).await;
    let held = lanes.held(&Feeds::default());
    let to = open(&held, &net.keys[2], None).await;
    write(&held, to, b"H").await;
    let pipe = LaneAsk::Pipe { from, to: vec![to] };
    held.asked(pipe).await.unwrap();

    published.write_all(b"group").await.unwrap();
    published.shutdown().await.unwrap();

    let mut inbound = subscriber.accept().await.unwrap();
    let mut got = Vec::new();
    inbound.stream.read_to_end(&mut got).await.unwrap();
    assert_eq!(got, b"Hgroup".to_vec());
}

#[tokio::test]
async fn a_released_binding_frees_its_lanes_while_its_owner_is_still_held() {
    let net = net(2);
    let (old, _arrivals, _) = bound(&net);
    let (taken, _, _) = bound(&net);
    assert!(taken.bound(LIVE).is_err());
    drop(taken);
    old.release().await;
    let (new, _, _) = bound(&net);
    assert!(new.bound(LIVE).is_ok());
    drop(old);
}

#[tokio::test]
async fn a_relayed_stream_reaches_a_placement_naming_no_key_and_a_plain_binding_refuses_it() {
    let net = net(3);
    let (_lanes, mut arrivals, _) = bound(&net);
    let _plain = net.planes[2].streams(OTHER, 4).unwrap();
    let relayed = net.planes[1].open_relayed(LIVE, &net.keys[0], Class::Client, b"ask");
    relayed.await.unwrap();
    let (_, from, meta, _custody) = opened(&mut arrivals).await;
    assert_eq!((from, meta), (Vec::new(), b"ask".to_vec()));
    let refused = net.planes[1].open_relayed(OTHER, &net.keys[2], Class::Client, b"ask");
    match refused.await {
        Err(Error::Refused { reason, .. }) => assert_eq!(reason, Refusal::Unrelayed),
        Err(other) => panic!("refused unrelayed, not {other}"),
        Ok(_) => panic!("a plain binding took a relayed stream"),
    }
}

#[tokio::test]
async fn a_run_handed_a_stream_ends_once_its_peer_lets_the_stream_go_and_its_permit_comes_back() {
    let net = net(2);
    let (_lanes, mut arrivals, _) = bound(&net);
    let peer = net.planes[1].streams(LIVE, 4).unwrap();
    let stream = peer.open(&net.keys[0], Class::Client, b"").await.unwrap();
    let arrival = arrivals.recv().await.unwrap();
    let permits = Arc::new(Semaphore::new(1));
    let permit = permits.clone().try_acquire_owned().unwrap();
    let custody = arrival.custody;
    let parked_for_good = async move {
        std::future::pending::<()>().await;
        drop(custody);
        drop(permit);
    };
    let lived = tokio::spawn(arrival.life.lived(parked_for_good));

    drop(stream);
    assert_eq!(lived.await.unwrap(), Lived::Outlived);
    assert!(permits.try_acquire().is_ok());
}

#[tokio::test]
async fn a_run_whose_stream_is_gone_before_it_starts_ends_without_running_and_lets_it_go() {
    let net = net(2);
    let (lanes, mut arrivals, _) = bound(&net);
    let peer = net.planes[1].streams(LIVE, 4).unwrap();
    drop(peer.open(&net.keys[0], Class::Client, b"").await.unwrap());
    let arrival = arrivals.recv().await.unwrap();
    let handed = handed_stream(&arrival.event);
    let custody = arrival.custody;
    let never_started = async move {
        drop(custody);
        panic!("a run whose stream had gone was started");
    };
    assert_eq!(arrival.life.lived(never_started).await, Lived::Outlived);

    let wrote = LaneAsk::Write {
        stream: handed,
        bytes: b"late".to_vec(),
    };
    let refused = lanes
        .held(&Feeds::default())
        .asked(wrote)
        .await
        .unwrap_err();
    assert_eq!(refused.reason, abi::reason::NOT_FOUND);
}

#[tokio::test]
async fn a_run_whose_peer_only_finished_writing_lives_to_answer_it() {
    let net = net(2);
    let (lanes, mut arrivals, _) = bound(&net);
    let peer = net.planes[1].streams(LIVE, 4).unwrap();
    let mut stream = peer.open(&net.keys[0], Class::Client, b"").await.unwrap();
    stream.write_all(b"ask").await.unwrap();
    stream.shutdown().await.unwrap();
    let arrival = arrivals.recv().await.unwrap();
    let handed = handed_stream(&arrival.event);
    let _custody = arrival.custody;
    let held = lanes.held(&Feeds::default());
    let answered = async {
        assert_eq!(read(&held, handed).await, b"ask".to_vec());
        assert_eq!(read(&held, handed).await, Vec::<u8>::new());
        write(&held, handed, b"told").await;
    };

    assert_eq!(arrival.life.lived(answered).await, Lived::Ran(()));
    let mut answer = [0; 4];
    stream.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"told");
}

#[tokio::test]
async fn a_stream_let_hear_a_feed_is_told_it_whole_once_the_run_and_the_code_that_let_it_are_gone()
{
    let net = net(2);
    let (lanes, mut arrivals, _) = bound(&net);
    let feeds = Feeds::default();
    let peer = net.planes[1].streams(LIVE, 4).unwrap();
    let mut listener = peer.open(&net.keys[0], Class::Client, b"").await.unwrap();
    let (stream, _, _, custody) = opened(&mut arrivals).await;
    let feed = b"answer 7".to_vec();
    let hear = LaneAsk::Hear {
        feed: feed.clone(),
        stream,
    };
    let hearing = lanes.held(&feeds);
    hearing.asked(hear).await.unwrap();
    drop(hearing);
    drop(custody);
    lanes.release().await;

    let (after, _arrivals, _) = bound(&net);
    let saying = after.held(&feeds);
    for word in [b"one ".to_vec(), b"two".to_vec()] {
        let feed = feed.clone();
        let say = LaneAsk::Say { feed, bytes: word };
        saying.asked(say).await.unwrap();
    }
    drop(saying);
    let mut heard = Vec::new();
    listener.read_to_end(&mut heard).await.unwrap();
    assert_eq!(heard, b"one two");
}

#[tokio::test]
async fn a_stream_let_hear_a_feed_takes_no_write_after() {
    let net = net(2);
    let (lanes, mut arrivals, _) = bound(&net);
    let peer = net.planes[1].streams(LIVE, 4).unwrap();
    let _listener = peer.open(&net.keys[0], Class::Client, b"").await.unwrap();
    let (stream, _, _, _custody) = opened(&mut arrivals).await;
    let held = lanes.held(&Feeds::default());
    let feed = b"answer 7".to_vec();
    held.asked(LaneAsk::Hear { feed, stream }).await.unwrap();
    let bytes = b"late".to_vec();
    let refused = held.asked(LaneAsk::Write { stream, bytes }).await;
    assert_eq!(refused.unwrap_err().reason, abi::reason::NOT_FOUND);
}

fn bound_at(net: &Net, doors: &Doors) -> (Lanes<SimLink>, mpsc::UnboundedReceiver<Arrival>) {
    let peer: Peer = Arc::new(Told::default());
    let (lanes, arrivals) =
        Lanes::unbound(net.planes[0].clone(), peer, "huddle", &[], doors.clone());
    lanes.reconcile();
    (lanes, arrivals)
}

#[tokio::test]
async fn the_code_after_another_binds_its_lanes_once_the_one_before_let_go_of_them() {
    let net = net(1);
    let (before, _arrivals, _) = bound(&net);
    let bound_now = |lanes: &Lanes<SimLink>| lanes.shared.bound().len();
    let held = bound_now(&before);
    assert!(held > 0);
    let peer: Peer = Arc::new(Told::default());
    let doors = Doors::default();
    let (after, _arrivals) = Lanes::unbound(net.planes[0].clone(), peer, "huddle", &[], doors);
    assert_eq!(bound_now(&after), 0);
    before.release().await;
    after.reconcile();
    assert_eq!(bound_now(&after), held);
}

#[tokio::test]
async fn a_knock_at_a_bound_lanes_door_is_handed_as_http_and_its_stream_read_and_written_by_asks() {
    let net = net(1);
    let doors = Doors::default();
    let (lanes, mut arrivals) = bound_at(&net, &doors);
    let held = lanes.held(&Feeds::default());
    let (knocks, path) = doors.entered("huddle/live/http/rooms").unwrap();
    assert_eq!(path, "/rooms");
    let asked = HttpAsked {
        method: "POST".into(),
        path,
        query: "at=1".into(),
        headers: vec![("authorization".into(), b"Bearer t".to_vec())],
    };
    let (mut door, stream) = tokio::io::duplex(64);
    let knock = Knock {
        asked: asked.clone(),
        stream,
        gone: CancellationToken::new(),
        whole: Whole::default(),
    };
    let whole = knock.whole.clone();
    knocks.send(knock).await.unwrap();
    let Arrival {
        event,
        custody: _custody,
        ..
    } = arrivals.recv().await.unwrap();
    let (lane, stream, handed) = match event {
        Event::Lane {
            lane,
            arrived: Arrived::Http { stream, asked },
        } => (lane, stream, asked),
        other => panic!("an HTTP request, not {other:?}"),
    };
    assert_eq!(lane, LIVE);
    assert_eq!(handed, asked);
    door.write_all(b"ping").await.unwrap();
    door.shutdown().await.unwrap();
    assert_eq!(read(&held, stream).await, b"ping");
    write(&held, stream, b"pong").await;
    assert!(!whole.said());
    held.asked(LaneAsk::Finish { stream }).await.unwrap();
    assert!(whole.said());
    let mut answer = Vec::new();
    door.read_to_end(&mut answer).await.unwrap();
    assert_eq!(answer, b"pong");
}

#[tokio::test]
async fn a_bound_lane_opens_its_door_and_releasing_the_lanes_closes_it() {
    let net = net(1);
    let doors = Doors::default();
    let (lanes, _arrivals) = bound_at(&net, &doors);
    assert!(doors.entered("huddle/live/http").is_some());
    assert!(doors.entered("tour/live/http").is_none());
    lanes.release().await;
    assert!(doors.entered("huddle/live/http").is_none());
}

async fn knock(doors: &Doors) -> (DuplexStream, Whole) {
    let (knocks, path) = doors.entered("huddle/live/http").unwrap();
    let asked = HttpAsked {
        method: "POST".into(),
        path,
        query: String::new(),
        headers: Vec::new(),
    };
    let (client, stream) = tokio::io::duplex(4);
    let knock = Knock {
        asked,
        stream,
        gone: CancellationToken::new(),
        whole: Whole::default(),
    };
    let whole = knock.whole.clone();
    knocks.send(knock).await.unwrap();
    (client, whole)
}

fn knocked(event: &Event) -> StreamId {
    match event {
        Event::Lane {
            arrived: Arrived::Http { stream, .. },
            ..
        } => *stream,
        other => panic!("an HTTP request, not {other:?}"),
    }
}

fn leave_room_for(lanes: &Lanes<SimLink>, arrivals: usize) -> OwnedSemaphorePermit {
    let taken = u32::try_from(ARRIVALS - arrivals).unwrap();
    let room = lanes.shared.unfinished.clone();
    room.try_acquire_many_owned(taken).unwrap()
}

async fn settled<T>(mut pending: std::pin::Pin<&mut impl Future<Output = T>>) {
    for _ in 0..ARRIVALS {
        assert!(futures::poll!(&mut pending).is_pending());
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn a_full_placement_lets_go_of_the_request_whose_client_it_waits_for_longest() {
    let net = net(2);
    let doors = Doors::default();
    let (lanes, mut arrivals) = bound_at(&net, &doors);
    let _others = leave_room_for(&lanes, 3);
    let peer = net.planes[1].streams(LIVE, 4).unwrap();
    let _quiet = peer.open(&net.keys[0], Class::Client, b"").await.unwrap();
    let from_a_peer = arrivals.recv().await.unwrap();
    let _sends_nothing = knock(&doors).await;
    let first = arrivals.recv().await.unwrap();
    let (_takes_nothing, answered) = knock(&doors).await;
    let second = arrivals.recv().await.unwrap();

    let held = lanes.held(&Feeds::default());
    let (quiet, sends, takes) = (
        handed_stream(&from_a_peer.event),
        knocked(&first.event),
        knocked(&second.event),
    );
    let mut of_the_peer = Box::pin(from_a_peer.life.lived(read(&held, quiet)));
    settled(of_the_peer.as_mut()).await;
    let mut slow_to_send = Box::pin(first.life.lived(read(&held, sends)));
    settled(slow_to_send.as_mut()).await;
    let mut slow_to_take = Box::pin(
        second
            .life
            .lived(write(&held, takes, b"more than it takes")),
    );
    settled(slow_to_take.as_mut()).await;

    let _next = knock(&doors).await;
    assert_eq!(slow_to_send.await, Lived::Outlived);
    drop((first.custody, first.room));
    let _third = arrivals.recv().await.unwrap();

    let _another = peer.open(&net.keys[0], Class::Client, b"").await.unwrap();
    assert_eq!(slow_to_take.await, Lived::Outlived);
    drop((second.custody, second.room));
    assert!(
        !answered.said(),
        "an answer let go of midway is no whole one"
    );
    handed_stream(&arrivals.recv().await.unwrap().event);
    settled(of_the_peer.as_mut()).await;
}

#[tokio::test]
async fn an_answer_is_whole_once_its_run_ended_by_itself_and_not_once_it_was_dropped() {
    let net = net(1);
    let doors = Doors::default();
    let (_lanes, mut arrivals) = bound_at(&net, &doors);
    let (_client, whole) = knock(&doors).await;
    arrivals.recv().await.unwrap().custody.ran();
    assert!(whole.said());
    let (_client, whole) = knock(&doors).await;
    drop(arrivals.recv().await.unwrap());
    assert!(!whole.said());
}

#[tokio::test]
async fn a_full_placement_that_waits_for_no_client_keeps_what_it_holds_until_it_waits_for_one() {
    let net = net(1);
    let doors = Doors::default();
    let (lanes, mut arrivals) = bound_at(&net, &doors);
    let _others = leave_room_for(&lanes, 1);
    let (mut client, _) = knock(&doors).await;
    let working = arrivals.recv().await.unwrap();
    let held = lanes.held(&Feeds::default());
    let stream = knocked(&working.event);
    client.write_all(b"body").await.unwrap();
    assert_eq!(read(&held, stream).await, b"body");

    let _next = knock(&doors).await;
    let mut next = Box::pin(arrivals.recv());
    settled(next.as_mut()).await;
    let read_on = working.life.lived(read(&held, stream)).await;
    assert_eq!(read_on, Lived::Outlived);
    drop((working.custody, working.room));
    assert!(next.await.is_some());
}

#[tokio::test]
async fn a_placement_holds_so_many_arrivals_and_takes_the_next_once_one_ends() {
    let net = net(2);
    let (lanes, mut arrivals, _) = bound(&net);
    let room = lanes.shared.unfinished.clone();
    assert_eq!(room.available_permits(), ARRIVALS);
    let peer = net.planes[1].datagrams(LIVE, 4).unwrap();
    peer.send(&net.keys[0], b"one").await.unwrap();
    let first = arrivals.recv().await.unwrap();
    let free = u32::try_from(room.available_permits()).unwrap();
    let _others = room.try_acquire_many_owned(free).unwrap();
    peer.send(&net.keys[0], b"two").await.unwrap();
    let mut second = Box::pin(arrivals.recv());
    for _ in 0..ARRIVALS {
        assert!(futures::poll!(&mut second).is_pending(), "no room is left");
        tokio::task::yield_now().await;
    }
    drop(first);
    assert!(second.await.is_some());
}
