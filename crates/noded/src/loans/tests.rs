use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes, HttpBody as _};
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use futures::StreamExt as _;
use tokio::sync::watch;
use tower::ServiceExt as _;

use super::{Loans, bounded, lent};
use crate::view::tests::{Founded, founded};
use crate::view::{Current, Held};

/// Answers that read `state` for as long as they last: one of pieces with no end, one that is never
/// made, and one that is whole at once.
fn routes(loans: &Arc<Loans>, state: &Arc<()>) -> Router {
    let (sent, unmade) = (state.clone(), state.clone());
    let pieces = move || {
        let state = sent.clone();
        async move {
            let first = futures::stream::iter([Ok(Bytes::from_static(b"first"))]);
            let rest = futures::stream::once(async move {
                let _state = state;
                std::future::pending::<std::io::Result<Bytes>>().await
            });
            Body::from_stream(first.chain(rest))
        }
    };
    let unmade = move || {
        let state = unmade.clone();
        async move {
            let _state = state;
            std::future::pending::<&'static str>().await
        }
    };
    Router::new()
        .route("/pieces", get(pieces))
        .route("/unmade", get(unmade))
        .route("/whole", get(|| async { "whole" }))
        .layer(axum::middleware::from_fn_with_state(loans.clone(), lent))
}

async fn asked(routes: &Router, path: &str) -> Response {
    let request = Request::get(path).body(Body::empty()).unwrap();
    routes.clone().oneshot(request).await.unwrap()
}

fn standing(loans: &Loans) -> usize {
    loans.open().loans.len()
}

struct Asking {
    loans: Arc<Loans>,
    state: Arc<()>,
    routes: Router,
    idle: usize,
}

impl Asking {
    fn new() -> Asking {
        let (loans, state) = (Arc::new(Loans::default()), Arc::new(()));
        let routes = routes(&loans, &state);
        Asking {
            idle: Arc::strong_count(&state),
            loans,
            state,
            routes,
        }
    }

    fn read_by(&self) -> usize {
        Arc::strong_count(&self.state) - self.idle
    }
}

#[tokio::test]
async fn an_answer_its_reader_never_takes_goes_once_the_disk_lost_more_than_it_has_left() {
    let asking = Asking::new();
    let answer = asked(&asking.routes, "/pieces").await;
    assert_eq!(asking.read_by(), 1);
    assert_eq!(asking.loans.measured(100), 0);
    assert_eq!(asking.loans.measured(50), 0, "it lost what it has left");
    assert_eq!(asking.read_by(), 1);
    assert_eq!(asking.loans.measured(49), 1);
    assert_eq!(asking.read_by(), 0, "nothing polled the answer");
    let mut pieces = answer.into_body().into_data_stream();
    assert!(pieces.next().await.unwrap().is_err(), "it breaks off");
}

#[tokio::test]
async fn a_request_whose_answer_is_never_made_ends_too() {
    let asking = Asking::new();
    let mut unmade = Box::pin(asked(&asking.routes, "/unmade"));
    assert!(futures::poll!(unmade.as_mut()).is_pending());
    assert!(
        asking.read_by() > 0,
        "its handler and the copy that made it"
    );
    asking.loans.measured(100);
    assert_eq!(asking.loans.measured(10), 1);
    assert_eq!(unmade.await.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!((asking.read_by(), standing(&asking.loans)), (0, 0));
}

#[test]
fn a_pin_its_reader_never_lets_go_goes_and_a_read_there_hears_it_is_stale() {
    founded(|Founded { next, .. }| async move {
        const PIN: u64 = 7;
        let (loans, current) = (Arc::new(Loans::default()), Current::new());
        let pins = current.pins.clone();
        let pinned = move || {
            let pinning = pins.pin(PIN, Held::Head(next.clone()));
            async move { Body::from_stream(pinning.held()) }
        };
        let routes = Router::new()
            .route("/pin", get(pinned))
            .layer(axum::middleware::from_fn_with_state(loans.clone(), lent));
        let _answer = asked(&routes, "/pin").await;
        loans.measured(100);
        assert!(current.pins.view(PIN).is_ok());
        loans.measured(49);
        let unheld = current.pins.view(PIN).err().unwrap();
        assert_eq!(unheld.reason, abi::reason::STALE);
    });
}

#[tokio::test]
async fn what_a_socket_reads_for_its_client_ends_as_a_request_does() {
    let (loans, state) = (Arc::new(Loans::default()), Arc::new(()));
    let held = state.clone();
    let mut seeding = Box::pin(loans.lending(async move {
        let _held = held;
        std::future::pending::<()>().await
    }));
    assert!(futures::poll!(seeding.as_mut()).is_pending());
    loans.measured(100);
    loans.measured(49);
    assert_eq!(seeding.await, None);
    assert_eq!(Arc::strong_count(&state), 1);
    assert_eq!(loans.lending(async { "seeded" }).await, Some("seeded"));
    assert_eq!(standing(&loans), 0);
}

#[tokio::test]
async fn a_request_that_began_since_stands_beside_one_that_ends() {
    let asking = Asking::new();
    let _old = asked(&asking.routes, "/pieces").await;
    asking.loans.measured(100);
    let new = asked(&asking.routes, "/pieces").await;
    assert_eq!(asking.loans.measured(60), 0);
    assert_eq!(asking.loans.measured(45), 1);
    assert_eq!(asking.read_by(), 1);
    let mut pieces = new.into_body().into_data_stream();
    assert_eq!(pieces.next().await.unwrap().unwrap(), "first");
}

#[tokio::test]
async fn room_the_disk_gets_back_counts_from_the_most_it_had() {
    let asking = Asking::new();
    let _answer = asked(&asking.routes, "/pieces").await;
    for (available, ended) in [(20, 0), (100, 0), (60, 0), (40, 1)] {
        assert_eq!(asking.loans.measured(available), ended, "{available}");
    }
}

#[tokio::test]
async fn any_number_of_requests_end_together() {
    let asking = Asking::new();
    let mut answers = Vec::new();
    for _ in 0..500 {
        answers.push(asked(&asking.routes, "/pieces").await);
    }
    asking.loans.measured(100);
    assert_eq!(asking.loans.measured(49), 500);
    assert_eq!(asking.read_by(), 0);
}

#[tokio::test]
async fn a_request_that_ended_by_itself_leaves_nothing_behind() {
    let asking = Asking::new();
    let whole = asked(&asking.routes, "/whole").await;
    assert_eq!(standing(&asking.loans), 0);
    assert_eq!(whole.body().size_hint().exact(), Some(5));
    let pieces = asked(&asking.routes, "/pieces").await;
    assert_eq!(standing(&asking.loans), 1);
    drop(pieces);
    assert_eq!((asking.read_by(), standing(&asking.loans)), (0, 0));
}

#[tokio::test]
async fn a_node_that_throws_its_state_away_ends_every_request() {
    let asking = Asking::new();
    let _answer = asked(&asking.routes, "/pieces").await;
    asking.loans.end_all();
    assert_eq!((asking.read_by(), standing(&asking.loans)), (0, 0));
}

#[tokio::test]
async fn the_disk_is_measured_at_each_block() {
    let dir = tempfile::tempdir().unwrap();
    let loans = Arc::new(Loans::default());
    let _loan = loans.lend();
    let (tips, heard) = watch::channel(0);
    tips.send(1).unwrap();
    drop(tips);
    bounded(loans.clone(), dir.path().to_path_buf(), heard).await;
    let open = loans.open();
    let measured = open.loans.values().map(|loan| loan.roomiest);
    assert!(measured.min().unwrap() > 0);
}
