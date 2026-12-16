use axum::http::Request;
use tower::ServiceExt as _;

use super::*;

async fn answered(path: &str) -> StatusCode {
    let source = Client::new("http://source.invalid".to_owned());
    let asked = Request::builder().uri(path).body(Body::empty()).unwrap();
    let Ok(answer) = routes(source).oneshot(asked).await;
    answer.status()
}

#[tokio::test]
async fn the_session_is_relayed_as_a_socket_like_the_heads_and_never_proxied_as_plain_http() {
    let heads = answered(route::HEADS).await;
    assert_ne!(heads, StatusCode::BAD_GATEWAY);
    assert_eq!(answered(route::SESSION).await, heads);
}
