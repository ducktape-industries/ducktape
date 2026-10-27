//! Lane payload totals survive handle and table changes, with bounded peer/lane pages.
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use halo::sim::{SimLink, SimNet};
use halo::{Class, Error, Lane, Members, Pacer, Plane, Seat};
use std::sync::Arc;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

struct Pair {
    server: Plane<SimLink>,
    client: Plane<SimLink>,
    server_key: PublicKey,
    client_key: PublicKey,
}

fn pair() -> Pair {
    let server_key = PrivateKey::from_seed(1).public_key();
    let client_key = PrivateKey::from_seed(2).public_key();
    let members = Arc::new(Members::default());
    members.seat([server_key.clone(), client_key.clone()].map(|key| Seat {
        key,
        halo: Some("localhost:1".into()),
        https: None,
        validator: true,
    }));
    let net = SimNet::new();
    let server = Plane::new(
        Arc::new(net.join(server_key.clone())),
        members.clone(),
        Pacer::unlimited(),
    );
    let client = Plane::new(
        Arc::new(net.join(client_key.clone())),
        members,
        Pacer::unlimited(),
    );
    let lanes = ["blob", "egress"]
        .into_iter()
        .enumerate()
        .map(|(id, name)| Lane {
            name: name.into(),
            id: id as u8,
            cap: Class::Critical,
            enabled: true,
            pinned: false,
            since: 0,
        })
        .collect::<Vec<_>>();
    server.lanes(lanes.clone());
    client.lanes(lanes);
    Pair {
        server,
        client,
        server_key,
        client_key,
    }
}

#[tokio::test]
async fn stream_payload_excludes_hello_and_tracks_the_handle_lifetime() {
    let pair = pair();
    let server = pair.server.streams("blob", 1).unwrap();
    let client = pair.client.streams("blob", 1).unwrap();
    let mut sent = client
        .open(&pair.server_key, Class::Member, b"metadata")
        .await
        .unwrap();
    let mut received = server.accept().await.unwrap().stream;
    assert_eq!(pair.client.traffic(None, 1).total.bytes_sent, 0);
    assert_eq!(pair.server.traffic(None, 1).total.bytes_received, 0);
    sent.write_all(b"hello").await.unwrap();
    let mut first = [0; 2];
    received.read_exact(&mut first).await.unwrap();
    assert_eq!(pair.server.traffic(None, 1).total.bytes_received, 2);
    let mut rest = [0; 3];
    received.read_exact(&mut rest).await.unwrap();
    received.write_all(b"ok").await.unwrap();
    sent.read_exact(&mut first).await.unwrap();
    let page = pair.client.traffic(None, 1);
    assert_eq!(page.total.bytes_sent, 5);
    assert_eq!(page.total.bytes_received, 2);
    assert_eq!(page.total.streams_active, 1);
    assert_eq!(page.total.streams_opened, 1);
    assert_eq!(page.rows[0].key.peer, pair.server_key);
    assert_eq!(page.rows[0].traffic, page.total);
    drop(sent.into_inner());
    drop(received);
    assert_eq!(pair.client.traffic(None, 1).total.streams_active, 0);
    assert_eq!(pair.server.traffic(None, 1).total.bytes_received, 5);
}

#[tokio::test]
async fn datagrams_count_payload_and_queue_loss_without_double_counting_pages() {
    let pair = pair();
    let receiving = pair.server.datagrams("blob", 1).unwrap();
    let barrier = pair.server.datagrams("egress", 1).unwrap();
    let sending = pair.client.datagrams("blob", 1).unwrap();
    let ordered = pair.client.datagrams("egress", 1).unwrap();
    sending.send(&pair.server_key, b"old").await.unwrap();
    sending.send(&pair.server_key, b"newer").await.unwrap();
    ordered.send(&pair.server_key, b"x").await.unwrap();
    assert_eq!(
        barrier.recv().await,
        (pair.client_key.clone(), b"x".to_vec())
    );
    assert_eq!(receiving.recv().await, (pair.client_key, b"newer".to_vec()));
    let first = pair.server.traffic(None, 1);
    assert_eq!(first.total.bytes_received, 9);
    assert_eq!(first.total.datagrams_received, 3);
    assert_eq!(first.total.datagrams_dropped, 1);
    assert_eq!(first.rows[0].key.lane, "blob");
    assert_eq!(first.rows[0].traffic.bytes_received, 8);
    assert_eq!(first.rows[0].traffic.datagrams_dropped, receiving.dropped());
    let next = pair.server.traffic(first.next.as_ref(), 1);
    assert_eq!(next.rows[0].key.lane, "egress");
    assert_eq!(next.rows[0].traffic.bytes_received, 1);
    assert!(next.next.is_none());
    assert_eq!(first.total, next.total);
    let sender = pair.client.traffic(None, usize::MAX);
    assert_eq!(sender.total.bytes_sent, 9);
    assert_eq!(sender.total.datagrams_sent, 3);
    let zero = pair.server.traffic(None, 0);
    assert!(zero.rows.is_empty());
    assert!(zero.next.is_none());
    assert_eq!(zero.total, first.total);
}

#[tokio::test]
async fn refused_opens_are_not_active_and_table_replacement_keeps_counters() {
    let pair = pair();
    let bound = pair.client.streams("blob", 1).unwrap();
    pair.client.lanes(Vec::new());
    assert!(matches!(
        bound.open(&pair.server_key, Class::Member, &[]).await,
        Err(Error::NoLane(_))
    ));
    let page = pair.client.traffic(None, 1);
    assert_eq!(page.total.open_failures, 1);
    assert_eq!(page.total.streams_active, 0);
    assert_eq!(page.total.streams_opened, 0);
    assert_eq!(page.rows[0].traffic, page.total);
    drop(bound);
    assert_eq!(pair.client.traffic(None, 1), page);
}
