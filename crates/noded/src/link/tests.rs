use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Router;
use axum::routing::get;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use commonware_runtime::mocks::Channel;
use commonware_runtime::telemetry::metrics::raw;
use commonware_runtime::{
    Clock as _, Error, IoBufs, Listener as _, Metrics as _, Network as _, Runner as _, Sink as _,
    Spawner as _, Stream as _, Supervisor as _, deterministic,
};
use commonware_stream::Upgrader as _;
use connections::Connections;
use connections::http::{Caller, Listening, Upgrade};
use futures::{SinkExt as _, StreamExt as _};
use node::Steady;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_tungstenite::tungstenite::Message;

use super::{Linked, Port, Sink, Stream};
use crate::handshake::tests::started_a_day_ahead;
use crate::handshake::upgrade;
use crate::mesh::{LINK_TIMEOUT, PING_FREQUENCY};
use crate::transport;

const IDLE: Duration = Duration::from_secs(20);

fn message(len: usize) -> Vec<u8> {
    (0..len).map(|at| at as u8).collect()
}

fn seconds_since(context: &deterministic::Context, start: std::time::SystemTime) -> u64 {
    context.current().duration_since(start).unwrap().as_secs()
}

#[test]
fn a_message_that_keeps_arriving_is_received_however_long_it_takes() {
    deterministic::Runner::default().start(|context| async move {
        let (mut sender, receiver) = Channel::init();
        let mut stream = Stream {
            inner: receiver,
            clock: context.child("link"),
            idle: IDLE,
            bytes: context.register("bytes", "bytes moved", raw::Counter::default()),
        };
        let sent = message(64 << 10);
        let trickle = sent.clone();
        let _sending = context.child("sender").spawn(move |context| async move {
            for piece in trickle.chunks(1 << 10) {
                sender.send(IoBufs::from(piece.to_vec())).await.unwrap();
                context.sleep(Duration::from_secs(1)).await;
            }
            sender
        });
        let start = context.current();

        let received = stream.recv(sent.len()).await.unwrap();

        assert_eq!(received.coalesce().as_ref(), sent.as_slice());
        assert!(seconds_since(&context, start) >= 63);
    });
}

#[test]
fn a_link_that_falls_silent_mid_message_dies_after_the_idle_limit() {
    deterministic::Runner::default().start(|context| async move {
        let (mut sender, receiver) = Channel::init();
        let mut stream = Stream {
            inner: receiver,
            clock: context.child("link"),
            idle: IDLE,
            bytes: context.register("bytes", "bytes moved", raw::Counter::default()),
        };
        sender.send(IoBufs::from(message(1 << 10))).await.unwrap();
        let start = context.current();

        let refused = stream.recv(64 << 10).await;

        assert!(matches!(refused, Err(Error::Timeout)), "{refused:?}");
        assert_eq!(seconds_since(&context, start), IDLE.as_secs());
        drop(sender);
    });
}

#[test]
fn a_send_to_a_peer_that_keeps_reading_finishes_however_long_it_takes() {
    deterministic::Runner::default().start(|context| async move {
        let (sender, mut receiver) = Channel::init_with_buffer_size(1 << 10);
        let mut sink = Sink {
            inner: sender,
            clock: context.child("link"),
            idle: IDLE,
            bytes: context.register("bytes", "bytes moved", raw::Counter::default()),
        };
        let sent = message(1 << 20);
        let len = sent.len();
        let reader = context.child("reader").spawn(move |context| async move {
            let mut received = Vec::new();
            while received.len() < len {
                let piece = (len - received.len()).min(8 << 10);
                received.extend_from_slice(receiver.recv(piece).await.unwrap().coalesce().as_ref());
                context.sleep(Duration::from_secs(1)).await;
            }
            received
        });
        let start = context.current();

        sink.send(IoBufs::from(sent.clone())).await.unwrap();

        assert!(seconds_since(&context, start) >= 120);
        assert_eq!(reader.await.unwrap(), sent);
    });
}

#[test]
fn a_send_to_a_peer_that_stops_reading_dies_after_the_idle_limit() {
    deterministic::Runner::default().start(|context| async move {
        let (sender, receiver) = Channel::init_with_buffer_size(1 << 10);
        let mut sink = Sink {
            inner: sender,
            clock: context.child("link"),
            idle: IDLE,
            bytes: context.register("bytes", "bytes moved", raw::Counter::default()),
        };
        let start = context.current();

        let refused = sink.send(IoBufs::from(message(1 << 20))).await;

        assert!(matches!(refused, Err(Error::Timeout)), "{refused:?}");
        assert_eq!(seconds_since(&context, start), IDLE.as_secs());
        drop(receiver);
    });
}

#[test]
fn a_silent_link_dies_after_its_timeout() {
    deterministic::Runner::default().start(|context| async move {
        let linked = Linked::new(context.child("linked"), LINK_TIMEOUT);
        let address = SocketAddr::from(([127, 0, 0, 1], 9000));
        let mut listener = linked.bind(address).await.unwrap();
        let (dialed, _) = linked.dial(address).await.unwrap();
        let (_, _, mut stream) = listener.accept().await.unwrap();
        let start = context.current();

        let refused = stream.recv(1).await;

        assert!(matches!(refused, Err(Error::Timeout)), "{refused:?}");
        assert_eq!(seconds_since(&context, start), LINK_TIMEOUT.as_secs());
        drop(dialed);
    });
}

#[test]
fn an_idle_link_pinged_at_its_frequency_stays_up() {
    deterministic::Runner::default().start(|context| async move {
        let linked = Linked::new(context.child("linked"), LINK_TIMEOUT);
        let address = SocketAddr::from(([127, 0, 0, 1], 9000));
        let mut listener = linked.bind(address).await.unwrap();
        let (mut pinger, _) = linked.dial(address).await.unwrap();
        let (_, _, mut stream) = listener.accept().await.unwrap();
        let pings = 12;
        let _pinging = context.child("pinger").spawn(move |context| async move {
            for _ in 0..pings {
                context.sleep(PING_FREQUENCY).await;
                pinger.send(IoBufs::from(vec![0u8])).await.unwrap();
            }
            pinger
        });
        let start = context.current();

        for _ in 0..pings {
            stream.recv(1).await.unwrap();
        }

        let pinged = PING_FREQUENCY * pings;
        assert_eq!(seconds_since(&context, start), pinged.as_secs());
    });
}

#[test]
fn a_redial_the_mesh_waits_for_comes_on_time_when_the_clock_is_set_back_before_it() {
    deterministic::Runner::timed(Duration::from_secs(60)).start(|context| async move {
        let (node, ahead) = started_a_day_ahead(&context);
        let mesh = Linked::new(node, IDLE);
        let start = context.current();
        let redial = mesh.current() + Duration::from_secs(2);
        ahead.store(0, Ordering::Relaxed);

        mesh.sleep_until(redial).await;

        assert_eq!(seconds_since(&context, start), 2);
    });
}

fn bound() -> std::net::TcpListener {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap()
}

#[test]
fn an_arrival_counts_as_a_strangers_until_the_mesh_writes_to_it_as_to_a_member() {
    commonware_runtime::tokio::Runner::default().start(|context| async move {
        let node = Steady::new(context);
        let connections: Arc<Connections> = Arc::default();
        let listener = bound();
        let at = listener.local_addr().unwrap();
        let (port, _carrying) = Port::new(listener, connections.clone());
        let linked = Linked::handing(node.child("linked"), IDLE, port);
        let mut door = linked.bind(at).await.unwrap();
        let (sink, stream) = node.dial(at).await.unwrap();
        let (_, answers, greeted) = door.accept().await.unwrap();
        let counted = || connections.held().1;
        assert_eq!(counted(), 1);

        let (dialer, listener) = (PrivateKey::from_seed(1), PrivateKey::from_seed(2));
        let dialed = listener.public_key();
        let dial = upgrade(dialer, node.child("dates")).dial(
            node.child("dial"),
            b"mesh",
            1024,
            dialed,
            stream,
            sink,
        );
        let listen = upgrade(listener, node.child("dates")).listen(
            node.child("listen"),
            b"mesh",
            1024,
            |_| async { true },
            greeted,
            answers,
        );
        let (dialed, listened) = futures::join!(dial, listen);
        let (_member, (_, mut mesh, _)) = (dialed.unwrap(), listened.unwrap());
        assert_eq!(counted(), 1, "anyone who greets it is answered");
        mesh.send(vec![7; 8]).await.unwrap();
        assert_eq!(counted(), 0, "and only who proved itself hears more");
    });
}

#[test]
fn what_another_door_carries_here_reaches_the_mesh_as_one_connection() {
    commonware_runtime::tokio::Runner::default().start(|context| async move {
        let connections: Arc<Connections> = Arc::default();
        let listener = bound();
        let at = listener.local_addr().unwrap();
        let (port, carrying) = Port::new(listener, connections.clone());
        let linked = Linked::handing(context.child("linked"), IDLE, port);
        let mut door = linked.bind(at).await.unwrap();

        let tls = transport::served(bound()).unwrap();
        let tls_at = tls.local_addr().unwrap();
        let acceptor = transport::acceptor().unwrap();
        let carried = transport::inbound_tls(connections.clone(), tls, acceptor, carrying.clone());
        tokio::spawn(carried);
        let member = tokio::net::TcpStream::connect(tls_at).await.unwrap();
        let from = member.local_addr().unwrap();
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let connector = tokio_rustls::TlsConnector::from(transport::dialer().unwrap());
        let mut member = connector.connect(name, member).await.unwrap();
        let (address, mut to_member, mut from_member) = door.accept().await.unwrap();
        assert_eq!(address, from);
        assert_eq!(connections.held().1, 1);
        member.write_all(b"hello").await.unwrap();
        assert_eq!(
            from_member.recv(5).await.unwrap().coalesce().as_ref(),
            b"hello"
        );
        to_member.send(b"there".to_vec()).await.unwrap();
        let mut answer = [0; 5];
        member.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"there");
        drop((to_member, from_member));
        while connections.held().1 > 0 {
            tokio::task::yield_now().await;
        }

        let http = transport::served(bound()).unwrap();
        let http_at = http.local_addr().unwrap();
        let mesh = move |upgrade: Upgrade| async move {
            upgrade.on_upgrade(move |socket| transport::inbound_websocket(socket, carrying))
        };
        let app = Router::new().route("/", get(mesh));
        let app = app.into_make_service_with_connect_info::<Caller>();
        let http = connections::http::Port {
            listener: http,
            connections: connections.clone(),
        };
        tokio::spawn(async move { axum::serve(Listening(http), app).await });
        let url = format!("ws://{http_at}/");
        let (mut member, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let (_, mut to_member, mut from_member) = door.accept().await.unwrap();
        assert_eq!(connections.held().1, 1);
        member
            .send(Message::Binary(b"hello".to_vec()))
            .await
            .unwrap();
        assert_eq!(
            from_member.recv(5).await.unwrap().coalesce().as_ref(),
            b"hello"
        );
        to_member.send(b"there".to_vec()).await.unwrap();
        let answer = member.next().await.unwrap().unwrap();
        assert_eq!(answer, Message::Binary(b"there".to_vec()));
        drop((to_member, from_member));
        assert!(member.next().await.unwrap().unwrap().is_close());
    });
}

#[test]
fn a_dial_over_the_nodes_own_socket_carries_bytes_both_ways() {
    commonware_runtime::tokio::Runner::default().start(|context| async move {
        let (port, _carrying) = Port::new(bound(), Arc::default());
        let linked = Linked::handing(context, IDLE, port);
        let member = transport::served(bound()).unwrap();
        let at = member.local_addr().unwrap();
        let (mut sink, mut stream) = linked.dial(at).await.unwrap();
        let (mut dialed, _) = member.accept().await.unwrap();
        sink.send(vec![7; 5]).await.unwrap();
        let mut heard = [0; 5];
        dialed.read_exact(&mut heard).await.unwrap();
        assert_eq!(heard, [7; 5]);
        dialed.write_all(&heard).await.unwrap();
        let answer = stream.recv(5).await.unwrap().coalesce();
        assert_eq!(answer.as_ref(), heard);
    });
}

#[test]
fn a_connection_is_counted_with_its_bytes_whichever_side_dialed_it() {
    commonware_runtime::tokio::Runner::default().start(|context| async move {
        let listener = bound();
        let at = listener.local_addr().unwrap();
        let (port, _carrying) = Port::new(listener, Arc::default());
        let linked = Linked::handing(context.child("mesh"), IDLE, port);
        let mut door = linked.bind(at).await.unwrap();
        let (mut there, mut answers) = linked.dial(at).await.unwrap();
        let (_, mut back, mut arrives) = door.accept().await.unwrap();

        there.send(vec![7; 5]).await.unwrap();
        arrives.recv(5).await.unwrap();
        back.send(vec![7; 3]).await.unwrap();
        answers.recv(3).await.unwrap();

        let told = context.encode();
        for counted in [
            "mesh_connections_dialed_total 1",
            "mesh_connections_arrived_total 1",
            "mesh_bytes_out_total 8",
            "mesh_bytes_in_total 8",
        ] {
            assert!(
                told.lines().any(|line| line == counted),
                "{counted}: {told}"
            );
        }
        let untold = ["runtime_inbound_", "runtime_outbound_"];
        let empty = untold.iter().find(|name| told.contains(*name));
        assert_eq!(empty, None, "a count nothing adds to says there is nothing");
    });
}
