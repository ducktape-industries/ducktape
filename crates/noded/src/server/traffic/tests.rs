use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use futures::channel::mpsc;
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

use super::*;

fn streaming(log: &HttpLog, body: Body) -> Router {
    let body = Arc::new(std::sync::Mutex::new(Some(body)));
    let routes = Router::new().route(
        "/",
        get(move || {
            let body = body.lock().unwrap().take().unwrap();
            async move { body }
        }),
    );
    observed(routes, log)
}

fn observed(routes: Router, log: &HttpLog) -> Router {
    routes.layer(axum::middleware::from_fn_with_state(log.clone(), counted))
}

#[tokio::test]
async fn streamed_heads_are_not_completion_and_eof_closes_once() {
    let log = HttpLog::default();
    let (send, receive) = mpsc::unbounded::<Result<Bytes, std::io::Error>>();
    let response = streaming(&log, Body::from_stream(receive))
        .oneshot(Request::new(Body::empty()))
        .await
        .unwrap();
    assert_eq!(
        log.read(),
        HttpTraffic {
            requests: 1,
            in_flight: 1,
            response_heads: 1,
            ..HttpTraffic::default()
        }
    );
    send.unbounded_send(Ok(Bytes::from_static(b"payload")))
        .unwrap();
    drop(send);
    let body = response.into_body().collect().await.unwrap();
    assert_eq!(body.to_bytes(), Bytes::from_static(b"payload"));
    assert_eq!(
        log.read(),
        HttpTraffic {
            requests: 1,
            response_heads: 1,
            completed: 1,
            ..HttpTraffic::default()
        }
    );
}

#[tokio::test]
async fn body_errors_and_unfinished_drops_have_different_terminal_outcomes() {
    let log = HttpLog::default();
    let (send, receive) = mpsc::unbounded::<Result<Bytes, std::io::Error>>();
    let response = streaming(&log, Body::from_stream(receive))
        .oneshot(Request::new(Body::empty()))
        .await
        .unwrap();
    assert_eq!(log.read().in_flight, 1);
    send.unbounded_send(Err(std::io::Error::other("body failed")))
        .unwrap();
    assert!(response.into_body().collect().await.is_err());
    assert_eq!(log.read().in_flight, 0);
    let body = Body::from_stream(futures::stream::pending::<Result<Bytes, std::io::Error>>());
    let response = streaming(&log, body)
        .oneshot(Request::new(Body::empty()))
        .await
        .unwrap();
    assert_eq!(log.read().in_flight, 1);
    drop(response);
    assert_eq!(
        log.read(),
        HttpTraffic {
            requests: 2,
            response_heads: 2,
            body_errors: 1,
            cancelled: 1,
            ..HttpTraffic::default()
        }
    );
}

#[tokio::test]
async fn empty_answers_and_http_status_errors_are_distinct_from_body_failure() {
    let log = HttpLog::default();
    for status in [
        StatusCode::NO_CONTENT,
        StatusCode::BAD_REQUEST,
        StatusCode::INTERNAL_SERVER_ERROR,
    ] {
        let routes = Router::new().route("/", get(move || async move { status }));
        let response = observed(routes, &log)
            .oneshot(Request::new(Body::empty()))
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        drop(response);
    }
    assert_eq!(
        log.read(),
        HttpTraffic {
            requests: 3,
            response_heads: 3,
            client_errors: 1,
            server_errors: 1,
            completed: 3,
            ..HttpTraffic::default()
        }
    );
}

#[tokio::test]
async fn dropping_a_handler_before_headers_cancels_the_actual_request() {
    let log = HttpLog::default();
    let routes = Router::new().route("/", get(std::future::pending::<Response>));
    let mut request = Box::pin(observed(routes, &log).oneshot(Request::new(Body::empty())));
    assert!(futures::poll!(request.as_mut()).is_pending());
    assert_eq!(
        log.read(),
        HttpTraffic {
            requests: 1,
            in_flight: 1,
            ..HttpTraffic::default()
        }
    );
    drop(request);
    assert_eq!(
        log.read(),
        HttpTraffic {
            requests: 1,
            cancelled: 1,
            ..HttpTraffic::default()
        }
    );
}

#[tokio::test]
async fn the_last_data_frame_keeps_size_hints_and_completes_without_an_extra_eof_poll() {
    let log = HttpLog::default();
    let response = streaming(&log, Body::from("payload"))
        .oneshot(Request::new(Body::empty()))
        .await
        .unwrap();
    let mut body = response.into_body();
    assert_eq!(body.size_hint().exact(), Some(7));
    let frame = body.frame().await.unwrap().unwrap();
    assert_eq!(frame.into_data().unwrap(), Bytes::from_static(b"payload"));
    assert!(body.is_end_stream());
    assert_eq!(log.read().completed, 1);
    assert_eq!(log.read().in_flight, 0);
    drop(body);
    assert_eq!(log.read().cancelled, 0);
}

#[tokio::test]
async fn protocol_no_body_answers_complete_at_headers_without_polling_or_cancellation() {
    use axum::http::Method;
    use axum::routing::any;

    let log = HttpLog::default();
    for (method, status) in [
        (Method::HEAD, StatusCode::OK),
        (Method::HEAD, StatusCode::INTERNAL_SERVER_ERROR),
        (Method::GET, StatusCode::NO_CONTENT),
        (Method::GET, StatusCode::NOT_MODIFIED),
        (Method::GET, StatusCode::SWITCHING_PROTOCOLS),
        (Method::CONNECT, StatusCode::OK),
    ] {
        let routes = Router::new().route("/", any(move || async move { (status, "payload") }));
        let request = Request::builder()
            .method(method.clone())
            .body(Body::empty())
            .unwrap();
        let response = observed(routes, &log).oneshot(request).await.unwrap();
        assert_eq!(response.status(), status);
        if method == Method::HEAD {
            assert_eq!(response.headers()["content-length"], "7");
            assert!(response.body().is_end_stream());
        }
        drop(response);
        let snapshot = log.read();
        assert_eq!(snapshot.completed, snapshot.requests);
        assert_eq!(snapshot.in_flight, 0);
        assert_eq!(snapshot.cancelled, 0);
    }
    assert_eq!(log.read().server_errors, 1);
}
