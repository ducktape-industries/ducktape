use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::time::Duration;

use commonware_runtime::mocks::Channel;
use commonware_runtime::{
    Clock as _, Error, IoBufs, Listener as _, Network as _, Runner as _, Sink as _, Spawner as _,
    Stream as _, Supervisor as _, deterministic,
};

use super::{Linked, Sink, Stream};
use crate::handshake::tests::started_a_day_ahead;
use crate::mesh::{LINK_TIMEOUT, PING_FREQUENCY};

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
