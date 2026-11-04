use super::*;

#[tokio::test]
async fn remote_blocks_follow_the_request_expiry_and_updated_tip() {
    let (clock, receive) = watch::channel(Clock {
        tip: 10,
        expiries: HashMap::from([(7, 74)]),
    });
    let mut blocks = RemoteBlocks {
        clock: receive,
        id: 7,
        block_time_ms: 1000,
    };
    assert_eq!(blocks.block_time_ms(), Some(1000));
    assert_eq!(blocks.expiry().await, Some(74));
    assert_eq!(blocks.tip(), 10);
    clock.send_replace(Clock {
        tip: 11,
        expiries: HashMap::from([(7, 90)]),
    });
    assert!(blocks.changed().await);
    assert_eq!(blocks.tip(), 11);
    assert_eq!(blocks.expiry().await, Some(90));
    clock.send_replace(Clock::default());
    assert_eq!(blocks.expiry().await, None);
}

#[tokio::test]
async fn the_box_passes_the_relay_deadline_to_its_service() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().fallback(post(|headers: axum::http::HeaderMap| async move {
        headers
            .get("ducktape-deadline-ms")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned()
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (_dir, mut server) = server(&format!("http://{address}"));
    let (mut relay, stream) = Relay::new();
    let relaying = async move {
        relay.hello().await;
        relay.body(7, "").await;
        relay.reading(10, vec![whole(7)]).await;
        let (_, op) = relay.op(Verdict::Pending).await;
        let (_, response) = output(op);
        assert_eq!(String::from_utf8(response.body).unwrap(), "62000");
    };
    let (served, ()) = tokio::join!(server.session(stream), relaying);
    assert!(served);
}
