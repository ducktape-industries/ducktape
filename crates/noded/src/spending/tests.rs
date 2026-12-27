use std::cell::Cell;
use std::convert::Infallible;

use axum::Router;
use axum::http::HeaderValue;
use axum::middleware::{from_fn, from_fn_with_state};
use axum::routing::get;
use futures::{FutureExt as _, StreamExt as _};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

use super::*;

thread_local! {
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

pub(super) fn processor() -> Duration {
    CLOCK.get()
}

fn works(us: u64) {
    CLOCK.set(CLOCK.get() + Duration::from_micros(us));
}

fn row(route: &str, by: By, answers: u64, cpu_us: u64) -> Served {
    Served {
        route: Some(route.to_owned()),
        by,
        answers,
        cpu_us,
        ..Served::default()
    }
}

fn no_asks(cpu_us: u64) -> Served {
    Served {
        by: By::Node,
        cpu_us,
        ..Served::default()
    }
}

async fn streams() -> Body {
    works(1);
    proved(|| By::Account);
    let on_another_thread = crate::offload(|| works(2));
    on_another_thread.await.unwrap();
    let in_a_task = onward(async { works(4) });
    tokio::spawn(in_a_task).await.unwrap();
    let pieces = futures::stream::iter(["four", "more"]).map(|piece| {
        works(10);
        Ok::<_, Infallible>(Bytes::from(piece))
    });
    Body::from_stream(pieces)
}

async fn waits() {
    works(7);
    std::future::pending().await
}

async fn sends_half_of_what_streams(request: Request, next: Next) -> Response {
    let mut answer = next.run(request).await;
    if answer.body().size_hint().exact().is_some() {
        return answer;
    }
    let coding = HeaderValue::from_static("half");
    answer
        .headers_mut()
        .insert(header::CONTENT_ENCODING, coding);
    answer.map(|body| {
        let halves = body.into_data_stream().map(|piece| {
            works(100);
            piece.map(|piece| piece.slice(..piece.len() / 2))
        });
        Body::from_stream(halves)
    })
}

fn routes(spending: &Arc<Spending>) -> Router {
    Router::new()
        .route("/streams", get(streams))
        .route("/whole", get(|| async { "whole" }))
        .route("/waits", get(waits))
        .layer(from_fn(made))
        .layer(from_fn(sends_half_of_what_streams))
        .layer(from_fn_with_state(spending.clone(), counted))
}

fn ask(route: &str) -> Request {
    Request::get(route).body(Body::empty()).unwrap()
}

#[test]
fn what_an_ask_does_for_another_is_the_others_alone_and_the_rest_is_for_no_ask() {
    let spending = Arc::new(Spending::default());
    Spending::default().parks();
    let session = spending.ask("/session".to_owned());
    let query = spending.ask("/query".to_owned());
    works(1);
    during(session, Part::Making, || {
        works(2);
        during(query, Part::Making, || works(4));
        works(8);
    });
    works(16);
    spending.parks();
    works(32);
    spending.parks();
    let told = [
        no_asks(49),
        row("/session", By::Stranger, 0, 10),
        row("/query", By::Stranger, 0, 4),
    ];
    assert_eq!(spending.told(), told);
}

#[tokio::test]
async fn an_answers_work_is_its_routes_whichever_thread_did_it_and_its_coding_is_told_apart() {
    let spending = Arc::new(Spending::default());
    let routes = routes(&spending);
    let answer = routes.clone().oneshot(ask("/streams")).await.unwrap();
    let sent = answer.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(sent, "fomo");
    let answer = routes.oneshot(ask("/whole")).await.unwrap();
    assert_eq!(answer.headers()[header::CONTENT_LENGTH], "5");
    let streamed = Served {
        bytes: 8,
        sent_bytes: 4,
        coding_cpu_us: 200,
        ..row("/streams", By::Account, 1, 227)
    };
    let whole = Served {
        bytes: 5,
        sent_bytes: 5,
        ..row("/whole", By::Stranger, 1, 0)
    };
    assert_eq!(spending.told(), [streamed, whole, no_asks(0)]);
}

#[tokio::test]
async fn an_ask_let_go_before_its_answer_is_told_for_what_it_took() {
    let spending = Arc::new(Spending::default());
    let left = routes(&spending).oneshot(ask("/waits")).now_or_never();
    assert!(left.is_none());
    let told = [row("/waits", By::Stranger, 0, 7), no_asks(0)];
    assert_eq!(spending.told(), told);
}

#[tokio::test]
async fn a_socket_is_told_while_it_is_open_as_whoever_proved_who_they_are_on_it() {
    let spending = Arc::new(Spending::default());
    let socket = spending.ask("/socket".to_owned());
    socket.placed_at_last();
    let mut serving = pin!(async {
        works(3);
        tokio::task::yield_now().await;
        proved(|| By::Halo);
        works(5);
        std::future::pending::<()>().await
    });
    for _ in 0..2 {
        poll_fn(|cx| {
            let polled = socket.clone().polls(serving.as_mut(), cx);
            assert!(polled.is_pending());
            Poll::Ready(())
        })
        .await;
    }
    socket.sends(9);
    let proven = Served {
        bytes: 9,
        sent_bytes: 9,
        ..row("/socket", By::Halo, 0, 5)
    };
    let told = [proven, row("/socket", By::Stranger, 0, 3), no_asks(0)];
    assert_eq!(spending.told(), told);
}
