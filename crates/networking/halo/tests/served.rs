// halo's relay on a listener of its own: a member seated at only its ws:// address is linked and
// opened to through it, and the listener answers no route but the relay.

use std::net::SocketAddr;
use std::sync::Arc;

use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
use halo::{Class, Config, Halo, Lane, Links, Queues, Seat, Streams};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

type Context = runtime::Context;

const ECHO: &str = "echo";

struct Node {
    key: PublicKey,
    halo: Arc<Halo>,
    echo: Arc<Streams<Arc<Links>>>,
}

fn node(context: &Context, seed: u64) -> Node {
    let identity = PrivateKey::from_seed(seed);
    let key = identity.public_key();
    let config = Config {
        chain: "test".to_owned(),
        egress_bytes_per_sec: None,
        udp: std::net::UdpSocket::bind("127.0.0.1:0").unwrap().into(),
        reach: halo::Https::shared(),
        queues: Queues::default(),
    };
    let halo = Arc::new(Halo::start(context, identity, config).unwrap());
    halo.plane().lanes(vec![Lane {
        name: ECHO.into(),
        id: 0,
        cap: Class::Critical,
        enabled: true,
        pinned: false,
        since: 0,
    }]);
    let echo = Arc::new(
        halo.plane()
            .streams(ECHO, 64)
            .unwrap_or_else(|_| unreachable!()),
    );
    Node { key, halo, echo }
}

async fn relay_listener(halo: &Halo) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(halo.relaying().serve(listener));
    address
}

fn serve_echo(node: &Node) {
    let served = node.echo.clone();
    tokio::spawn(async move {
        while let Some(inbound) = served.accept().await {
            let mut stream = inbound.stream;
            tokio::spawn(async move {
                let _ = stream.write_all(&inbound.meta).await;
                let _ = stream.shutdown().await;
            });
        }
    });
}

#[test]
fn a_member_seated_at_only_its_web_address_is_linked_and_opened_to_through_its_relay_listener() {
    runtime::Runner::default().start(|context| async move {
        let member = node(&context.child("member"), 1);
        let dialer = node(&context.child("dialer"), 2);
        let relay = relay_listener(&member.halo).await;
        let seats = [
            Seat {
                key: member.key.clone(),
                halo: None,
                https: Some(format!("ws://{relay}")),
                validator: true,
            },
            Seat {
                key: dialer.key.clone(),
                halo: None,
                https: None,
                validator: true,
            },
        ];
        member.halo.seat(seats.clone());
        dialer.halo.seat(seats);
        serve_echo(&member);
        let mut stream = dialer
            .echo
            .open(&member.key, Class::Member, b"over the web")
            .await
            .unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).await.unwrap();
        assert_eq!(answer, b"over the web");
    });
}

#[test]
fn the_relay_listener_answers_no_route_but_the_relay() {
    runtime::Runner::default().start(|context| async move {
        let member = node(&context.child("member"), 1);
        let relay = relay_listener(&member.halo).await;
        let client = reqwest::Client::new();
        let mut statuses = Vec::new();
        for path in ["/", "/v1/status", "/v1/seen", "/v1/changes/chat"] {
            let asked = client.get(format!("http://{relay}{path}")).send().await;
            statuses.push(asked.unwrap().status().as_u16());
        }
        assert_eq!(statuses, [404, 404, 404, 404]);
    });
}
