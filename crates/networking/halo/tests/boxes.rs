// Keys no one seated holding streams to one member: two on one host each get every large answer
// through while the other writes, and one moved to a fresh UDP port or let go reaches it again.

use std::sync::Arc;

use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
use halo::{Class, Config, Halo, Lane, Links, Queues, Seat, Streams};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const LANE: &str = "box";
const ANSWERS: usize = 24;

fn table() -> Vec<Lane> {
    vec![Lane {
        name: LANE.into(),
        id: 0,
        cap: Class::Member,
        enabled: true,
        pinned: false,
        since: 0,
    }]
}

fn started(context: &runtime::Context, seed: u64) -> (PublicKey, Arc<Halo>, Seat) {
    let identity = PrivateKey::from_seed(seed);
    let key = identity.public_key();
    let config = Config {
        chain: "test".to_owned(),
        egress_bytes_per_sec: None,
        udp: std::net::UdpSocket::bind("0.0.0.0:0").unwrap().into(),
        reach: halo::Https::shared(),
        queues: Queues::default(),
    };
    let halo = Arc::new(Halo::start(context, identity, config).unwrap());
    halo.plane().lanes(table());
    let seat = Seat {
        key: key.clone(),
        halo: Some(format!("127.0.0.1:{}", halo.udp().unwrap().port())),
        https: None,
        validator: true,
    };
    (key, halo, seat)
}

fn acknowledge_every_answer(lane: Streams<Arc<Links>>) {
    tokio::spawn(async move {
        while let Some(inbound) = lane.accept().await {
            let mut stream = inbound.stream;
            tokio::spawn(async move {
                loop {
                    let Ok(len) = stream.read_u32_le().await else {
                        return;
                    };
                    let mut answer = vec![0u8; len as usize];
                    if stream.read_exact(&mut answer).await.is_err() {
                        return;
                    }
                    let mark = answer[0];
                    let whole = answer.iter().all(|byte| *byte == mark);
                    let ack = if whole { len } else { 0 };
                    if stream.write_u8(mark).await.is_err() {
                        return;
                    }
                    if stream.write_u32_le(ack).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
}

async fn answer_from_a_box(halo: Arc<Halo>, relay: PublicKey, mark: u8) -> Vec<(u8, u32)> {
    let lane = halo.plane().streams(LANE, 0).unwrap();
    let mut stream = lane.open(&relay, Class::Member, b"").await.unwrap();
    let mut acknowledged = Vec::new();
    for answer in 0..ANSWERS {
        let len = (2 << 10) + answer * (16 << 10);
        let mut framed = (len as u32).to_le_bytes().to_vec();
        framed.extend(std::iter::repeat_n(mark, len));
        stream.write_all(&framed).await.unwrap();
        let marked = stream.read_u8().await.unwrap();
        acknowledged.push((marked, stream.read_u32_le().await.unwrap()));
    }
    acknowledged
}

#[test]
fn two_unseated_boxes_on_one_host_each_get_every_large_answer_through_one_member() {
    runtime::Runner::default().start(|context| async move {
        let (relay, relay_halo, relay_seat) = started(&context.child("relay"), 1);
        relay_halo.seat([relay_seat.clone()]);
        acknowledge_every_answer(relay_halo.plane().streams(LANE, 64).unwrap());
        let (_, first, _) = started(&context.child("first"), 2);
        let (_, second, _) = started(&context.child("second"), 3);
        first.seat([relay_seat.clone()]);
        second.seat([relay_seat]);
        let firsts = tokio::spawn(answer_from_a_box(first, relay.clone(), 1));
        let seconds = tokio::spawn(answer_from_a_box(second, relay, 2));
        let wanted = |mark: u8| -> Vec<(u8, u32)> {
            (0..ANSWERS)
                .map(|answer| (mark, ((2 << 10) + answer * (16 << 10)) as u32))
                .collect()
        };
        assert_eq!(firsts.await.unwrap(), wanted(1));
        assert_eq!(seconds.await.unwrap(), wanted(2));
    });
}

#[test]
fn a_halo_node_moved_to_a_fresh_port_reaches_its_member_again_from_it() {
    runtime::Runner::default().start(|context| async move {
        let (relay, relay_halo, relay_seat) = started(&context.child("relay"), 1);
        relay_halo.seat([relay_seat.clone()]);
        acknowledge_every_answer(relay_halo.plane().streams(LANE, 64).unwrap());
        let (_, boxed, _) = started(&context.child("box"), 2);
        boxed.seat([relay_seat]);
        let before = boxed.udp().unwrap();
        let first = answer_from_a_box(boxed.clone(), relay.clone(), 1).await;
        let fresh = std::net::UdpSocket::bind(std::net::SocketAddr::new(before.ip(), 0)).unwrap();
        boxed.rebind(fresh).unwrap();
        let after = boxed.udp().unwrap();
        assert_ne!(after.port(), before.port());
        let second = answer_from_a_box(boxed, relay, 2).await;
        assert_eq!(first.len(), ANSWERS);
        assert!(second.iter().all(|(mark, _)| *mark == 2), "{second:?}");
    });
}

#[test]
fn a_halo_node_that_lets_its_member_go_reaches_it_again_on_a_fresh_link() {
    runtime::Runner::default().start(|context| async move {
        let (relay, relay_halo, relay_seat) = started(&context.child("relay"), 1);
        relay_halo.seat([relay_seat.clone()]);
        acknowledge_every_answer(relay_halo.plane().streams(LANE, 64).unwrap());
        let (_, boxed, _) = started(&context.child("box"), 2);
        boxed.seat([relay_seat]);
        let first = answer_from_a_box(boxed.clone(), relay.clone(), 1).await;
        boxed.unlink(&relay);
        boxed.unlinked(&relay).await;
        let second = answer_from_a_box(boxed, relay, 2).await;
        assert_eq!(first.len(), ANSWERS);
        assert!(second.iter().all(|(mark, _)| *mark == 2), "{second:?}");
    });
}
