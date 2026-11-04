use super::*;

#[tokio::test]
async fn whole_payload_observations_match_actual_bodies_not_encoded_answers() {
    let base = target().await;
    let serving = served(config(&base, Reach::Private));
    let payload = b"payload";
    let first = output(ask(&serving, &post("ccs", "/named", Vec::new()), payload).await);
    let named = serving.traffic.read(None, 1);
    assert_eq!(named.total.requests, 1);
    assert_eq!(named.total.completed, 1);
    assert_eq!(named.total.in_flight, 0);
    assert_eq!(named.total.bytes_sent, payload.len() as u64);
    assert_eq!(named.total.bytes_received, first.body.len() as u64);
    assert_eq!(named.rows[0].service, "ccs");
    let second = output(
        ask(
            &serving,
            &post(HTTP, &format!("{base}/public"), Vec::new()),
            b"two",
        )
        .await,
    );
    let all = serving.traffic.read(None, 2);
    assert_eq!(all.total.requests, 2);
    assert_eq!(all.total.completed, 2);
    assert_eq!(all.total.response_heads, 2);
    assert_eq!(all.total.bytes_sent, (payload.len() + 3) as u64);
    assert_eq!(
        all.total.bytes_received,
        (first.body.len() + second.body.len()) as u64
    );
    assert_eq!(all.rows[0].counts, named.total);
    assert_eq!(all.rows[1].service, HTTP);
    let refused = ask(
        &serving,
        &post("unknown", "/", Vec::new()),
        b"not dispatched",
    )
    .await;
    assert!(matches!(refused, Answer::Declined(_)));
    assert_eq!(serving.traffic.read(None, 2), all);
}

#[tokio::test]
async fn connection_refusal_does_not_charge_an_unpolled_request_body() {
    let serving = served(config(&format!("http://{}", closed()), Reach::Private));
    let reply = ask(&serving, &post("ccs", "/", Vec::new()), b"never sent").await;
    assert!(matches!(reply, Answer::Failed(_)));
    let counts = serving.traffic.read(None, 1).total;
    assert_eq!(counts.requests, 1);
    assert_eq!(counts.failed, 1);
    assert_eq!(counts.in_flight, 0);
    assert_eq!(counts.response_heads, 0);
    assert_eq!(counts.bytes_sent, 0);
    assert_eq!(counts.bytes_received, 0);
}

#[tokio::test]
async fn unread_nonempty_responses_cancel_but_known_empty_bodies_are_complete() {
    let base = target().await;
    let serving = served(config(&base, Reach::Private));
    let request = post("ccs", "/events", Vec::new());
    let Request::Http { head, .. } = &request else {
        unreachable!()
    };
    let response = to_service(
        &serving,
        &CALLER,
        "ccs",
        head,
        bytes::Bytes::new(),
        None,
        &mut Unretried,
    )
    .await
    .unwrap();
    assert_eq!(serving.traffic.read(None, 1).total.in_flight, 1);
    assert_eq!(serving.traffic.read(None, 1).total.bytes_received, 0);
    drop(response);
    let counts = serving.traffic.read(None, 1).total;
    assert_eq!(counts.cancelled, 1);
    assert_eq!(counts.completed, 0);
    assert_eq!(counts.in_flight, 0);
    let request = post("ccs", "/moved", Vec::new());
    let Request::Http { head, .. } = &request else {
        unreachable!()
    };
    let response = to_service(
        &serving,
        &CALLER,
        "ccs",
        head,
        bytes::Bytes::new(),
        None,
        &mut Unretried,
    )
    .await
    .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(serving.traffic.read(None, 1).total.in_flight, 0);
    drop(response);
    let counts = serving.traffic.read(None, 1).total;
    assert_eq!(counts.requests, 2);
    assert_eq!(counts.response_heads, 2);
    assert_eq!(counts.completed, 1);
    assert_eq!(counts.cancelled, 1);
    assert_eq!(counts.bytes_received, 0);
}

#[tokio::test]
async fn a_truncated_whole_body_keeps_the_payload_observed_before_failure() {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(&mut socket);
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
        }
        drop(reader);
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\npar")
            .await
            .unwrap();
        socket.shutdown().await.unwrap();
    });
    let serving = served(config(&base, Reach::Private));
    let reply = ask(&serving, &post("ccs", "/", Vec::new()), b"").await;
    assert!(matches!(reply, Answer::Failed(_)));
    server.await.unwrap();
    let counts = serving.traffic.read(None, 1).total;
    assert_eq!(counts.requests, 1);
    assert_eq!(counts.response_heads, 1);
    assert_eq!(counts.failed, 1);
    assert_eq!(counts.completed, 0);
    assert_eq!(counts.cancelled, 0);
    assert_eq!(counts.in_flight, 0);
    assert_eq!(counts.bytes_received, b"par".len() as u64);
}

#[tokio::test]
async fn status_errors_with_consumed_bodies_are_completed_not_transport_failures() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/client",
            any(|| async { (axum::http::StatusCode::BAD_REQUEST, "client") }),
        )
        .route(
            "/server",
            any(|| async { (axum::http::StatusCode::SERVICE_UNAVAILABLE, "server") }),
        );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let serving = served(config(&base, Reach::Private));
    for (path, status) in [("/client", 400), ("/server", 503)] {
        let response = output(ask(&serving, &post("ccs", path, Vec::new()), b"").await);
        assert_eq!(response.status, status);
    }
    let counts = serving.traffic.read(None, 1).total;
    assert_eq!(counts.requests, 2);
    assert_eq!(counts.response_heads, 2);
    assert_eq!(counts.client_errors, 1);
    assert_eq!(counts.server_errors, 1);
    assert_eq!(counts.completed, 2);
    assert_eq!(counts.failed, 0);
    assert_eq!(counts.cancelled, 0);
    assert_eq!(counts.in_flight, 0);
    assert_eq!(
        counts.bytes_received,
        (b"client".len() + b"server".len()) as u64
    );
}
