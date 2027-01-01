// A lane's HTTP door: a request to a bound lane knocks with its head and body and streams back
// what the placement wrote; a client that leaves midway is told to who answers it; an unbound lane, a
// stopped placement and a missing answer are refused.
use std::time::Duration;

use abi::role::halo::{HttpAnswer, HttpAsked};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, Uri};
use axum::routing::post;
use futures::StreamExt as _;
use node_client::sim;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::sync::mpsc;
use tower::ServiceExt as _;

use super::{Doors, Knock, routes};

const LANE: &str = "connect/mcp";

fn knocked_at(lane: &str) -> (Doors, mpsc::Receiver<Knock>) {
    let doors = Doors::default();
    let (knocks, knocked) = mpsc::channel(1);
    doors.open(lane, knocks);
    (doors, knocked)
}

fn posted(uri: &str, body: &'static str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("authorization", "Bearer t")
        .body(Body::from(body))
        .unwrap()
}

async fn answer(
    stream: &mut DuplexStream,
    status: u16,
    headers: Vec<(String, Vec<u8>)>,
    body: &[u8],
) {
    let head = abi::encode(&HttpAnswer { status, headers });
    let length = u32::try_from(head.len()).unwrap();
    stream.write_all(&length.to_le_bytes()).await.unwrap();
    stream.write_all(&head).await.unwrap();
    stream.write_all(body).await.unwrap();
    stream.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_request_to_a_bound_lane_knocks_with_its_head_and_body_and_streams_back_the_answer() {
    let (doors, mut knocked) = knocked_at(LANE);
    let placement = tokio::spawn(async move {
        let Knock {
            asked,
            mut stream,
            gone: _gone,
            whole,
        } = knocked.recv().await.unwrap();
        let mut body = Vec::new();
        stream.read_to_end(&mut body).await.unwrap();
        let typed = vec![("content-type".to_owned(), b"application/json".to_vec())];
        whole.say();
        answer(&mut stream, 201, typed, b"{\"ok\":true}").await;
        (asked, body)
    });
    let request = posted(
        "/v1/lane/connect/mcp/http/mcp?at=1",
        "{\"jsonrpc\":\"2.0\"}",
    );
    let response = routes::<()>(doors).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(response.headers()["content-type"], "application/json");
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], b"{\"ok\":true}");
    let (asked, sent): (HttpAsked, Vec<u8>) = placement.await.unwrap();
    assert_eq!(asked.method, "POST");
    assert_eq!(asked.path, "/mcp");
    assert_eq!(asked.query, "at=1");
    let authorization = ("authorization".to_owned(), b"Bearer t".to_vec());
    assert!(asked.headers.contains(&authorization));
    assert_eq!(sent, b"{\"jsonrpc\":\"2.0\"}");
}

#[tokio::test]
async fn a_client_that_leaves_before_its_answer_is_gone_however_much_of_its_body_it_sent() {
    let (doors, mut knocked) = knocked_at(LANE);
    let halo = sim::way(routes(doors));
    for sent in [
        "content-length: 9\r\n\r\n",
        "content-length: 9\r\n\r\npart",
        "content-length: 9\r\n\r\nthe whole",
        "transfer-encoding: chunked\r\n\r\n4\r\npart\r\n",
        "transfer-encoding: chunked\r\n\r\nno length",
    ] {
        let mut client = halo.open(&Uri::from_static("/")).await.unwrap();
        let head = format!("POST /v1/lane/{LANE}/http HTTP/1.1\r\nhost: here\r\n{sent}");
        client.write_all(head.as_bytes()).await.unwrap();
        let knock = knocked.recv().await.unwrap();
        drop(client);
        let gone = tokio::time::timeout(Duration::from_secs(10), knock.gone.cancelled());
        assert!(gone.await.is_ok(), "held for a client that left: {sent:?}");
    }
}

#[tokio::test]
async fn a_path_that_names_no_bound_lane_is_refused_and_nothing_knocks() {
    let (doors, mut knocked) = knocked_at(LANE);
    for uri in ["/v1/lane/other/http/mcp", "/v1/lane/connect/mcp/httpx"] {
        let response = routes::<()>(doors.clone())
            .oneshot(posted(uri, ""))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    assert!(knocked.try_recv().is_err());
}

#[tokio::test]
async fn a_door_beside_a_nodes_own_lane_route_leaves_that_route_its_own() {
    let (doors, mut knocked) = knocked_at("call");
    let node = Router::new()
        .route("/v1/lane/call", post(|| async { "called" }))
        .merge(routes(doors));
    let response = node.oneshot(posted("/v1/lane/call", "")).await.unwrap();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], b"called");
    assert!(knocked.try_recv().is_err());
}

#[tokio::test]
async fn a_lane_whose_placement_stopped_is_unavailable() {
    let (doors, knocked) = knocked_at(LANE);
    drop(knocked);
    let request = posted("/v1/lane/connect/mcp/http", "");
    let response = routes::<()>(doors).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn a_lane_whose_placement_holds_all_it_can_is_unavailable_at_once() {
    let (doors, mut knocked) = knocked_at(LANE);
    let waiting = routes::<()>(doors.clone()).oneshot(posted("/v1/lane/connect/mcp/http", ""));
    let mut waiting = Box::pin(waiting);
    assert!(futures::poll!(&mut waiting).is_pending());
    let request = posted("/v1/lane/connect/mcp/http", "");
    let response = routes::<()>(doors).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        knocked.try_recv().is_ok(),
        "the one that waits still knocks"
    );
}

#[tokio::test]
async fn a_placement_that_finishes_without_an_answer_head_is_a_bad_gateway() {
    let (doors, mut knocked) = knocked_at(LANE);
    tokio::spawn(async move {
        let knock = knocked.recv().await.unwrap();
        drop(knock);
    });
    let request = posted("/v1/lane/connect/mcp/http/mcp", "{}");
    let response = routes::<()>(doors).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn an_answer_that_broke_off_never_reaches_its_client_as_a_whole_one() {
    let (doors, mut knocked) = knocked_at(LANE);
    tokio::spawn(async move {
        let mut knock = knocked.recv().await.unwrap();
        answer(&mut knock.stream, 200, Vec::new(), b"half of").await;
    });
    let request = posted("/v1/lane/connect/mcp/http/mcp", "{}");
    let response = routes::<()>(doors).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    assert_eq!(&body.next().await.unwrap().unwrap()[..], b"half of");
    assert!(body.next().await.unwrap().is_err());
}
