use super::*;

#[tokio::test]
async fn service_deadline_overwrites_a_configured_header_and_tracks_current_blocks() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().fallback(any(|headers: HeaderMap| async move {
        header(&headers, DEADLINE).to_owned()
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut configuration = config(&format!("http://{address}"), Reach::Private);
    configuration
        .services
        .get_mut("ccs")
        .unwrap()
        .secrets
        .push((DEADLINE.into(), "999999".into()));
    let serving = served(configuration);
    let request = post("ccs", "/", Vec::new());
    let mut blocks = Chain {
        tip: 10,
        expiry: 74,
        listens: None,
    };
    assert_eq!(
        text(output(ask_at(&serving, &request, b"", &mut blocks).await)),
        "62000"
    );
    blocks.tip = 20;
    assert_eq!(
        text(output(ask_at(&serving, &request, b"", &mut blocks).await)),
        "52000"
    );
}

#[tokio::test]
async fn no_service_call_starts_after_its_answer_window_closes() {
    let serving = served(config(&target().await, Reach::Private));
    let request = post("ccs", "/", Vec::new());
    let mut blocks = Chain {
        tip: 72,
        expiry: 74,
        listens: None,
    };
    assert!(matches!(
        ask_at(&serving, &request, b"", &mut blocks).await,
        Answer::Failed(_)
    ));
}

#[tokio::test]
async fn the_deadline_header_stays_reserved_for_the_serving_node() {
    let serving = served(config(&target().await, Reach::Private));
    let request = post("ccs", "/", vec![(DEADLINE, "999999")]);
    let mut blocks = Chain {
        tip: 10,
        expiry: 74,
        listens: None,
    };
    assert!(matches!(
        ask_at(&serving, &request, b"", &mut blocks).await,
        Answer::Failed(_)
    ));
}
