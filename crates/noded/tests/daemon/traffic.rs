use super::*;
use noded::wire::route;
use noded::wire::traffic::{Ask, HaloKey, Page};

async fn read(http: &reqwest::Client, client: &Client, ask: &Ask) -> Page {
    let response = http
        .post(format!("{}{}", client.base(), route::TRAFFIC))
        .body(abi::encode(ask))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    abi::decode(&response.bytes().await.unwrap()).unwrap()
}

#[test]
fn actual_traffic_route_keeps_lifetimes_bounds_and_peer_connectivity_separate_from_votes() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let seat = Seat::new(root.path(), "n0");
    let other = Seat::new(root.path(), "n1");
    let founded = founding(root.path(), &[&seat, &other], EPOCH_LENGTH);
    seat.init(&founded);
    let live = seat.start();
    let client = live.client.clone();
    client_runtime().block_on(async {
        let http = reqwest::Client::new();
        let first = read(
            &http,
            &client,
            &Ask {
                halo_limit: 1,
                peer_limit: 1,
                egress_limit: 1,
                ..Ask::default()
            },
        )
        .await;
        assert_eq!(first.node_key, seat.identity.public_key().as_ref().to_vec());
        assert!(first.observed_at_ms >= first.node_started_at_ms);
        assert_eq!(first.peers.total, 2);
        assert_eq!(first.peers.rows.len(), 1);
        assert_eq!(
            first.peers.next.as_ref(),
            Some(&first.peers.rows[0].status.key)
        );
        assert!(first.halo.rows.len() <= 1);
        assert!(first.egress.rows.len() <= 1);
        assert!(first.http.in_flight >= 1);
        let second = read(
            &http,
            &client,
            &Ask {
                peer_after: first.peers.next.clone(),
                peer_limit: 1,
                ..Ask::default()
            },
        )
        .await;
        assert_eq!(second.peers.total, 2);
        assert_eq!(second.peers.rows.len(), 1);
        assert_eq!(second.peers.next, None);
        assert!(second.halo.rows.is_empty());
        assert_eq!(second.halo.next, None);
        assert!(second.egress.rows.is_empty());
        assert_eq!(second.egress.next, None);
        assert!(second.peers.rows[0].status.key > first.peers.rows[0].status.key);
        assert_eq!(first.node_started_at_ms, second.node_started_at_ms);
        assert_eq!(first.node_started_at_height, second.node_started_at_height);
        assert_eq!(first.node_key, second.node_key);
        let members = client.network().await.unwrap().members;
        for peer in first.peers.rows.iter().chain(&second.peers.rows) {
            assert!(members.iter().any(|member| member.key == peer.status.key));
            assert_eq!(peer.local, peer.status.key == first.node_key);
            assert_eq!(peer.paths, Some(Vec::new()));
        }
        let invalid = Ask {
            halo_after: Some(HaloKey {
                lane: "lane".to_owned(),
                peer: Vec::new(),
            }),
            halo_limit: 1,
            ..Ask::default()
        };
        let response = http
            .post(format!("{}{}", client.base(), route::TRAFFIC))
            .body(abi::encode(&invalid))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        let refusal: abi::Refusal = abi::decode(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(refusal.reason, reason::INVALID_INPUT);
        let response = http
            .post(format!("{}{}", client.base(), route::TRAFFIC))
            .body(vec![255])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        let _: abi::Refusal = abi::decode(&response.bytes().await.unwrap()).unwrap();
        let totals = read(&http, &client, &Ask::default()).await;
        assert_eq!(totals.peers.total, 2);
        assert!(totals.peers.rows.is_empty());
        assert_eq!(totals.peers.next, None);
        assert!(totals.halo.rows.is_empty());
        assert_eq!(totals.halo.next, None);
        assert!(totals.egress.rows.is_empty());
        assert_eq!(totals.egress.next, None);
        assert!(totals.http.requests >= first.http.requests + 5);
        assert!(totals.http.client_errors >= first.http.client_errors + 2);
        seat.admin(&client, Admin::Shutdown).await;
    });
    live.thread.join().unwrap();
}
