//! HTTP request lifetime accounting; response heads and body completion are distinct.
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use http_body::{Body as _, Frame, SizeHint};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HttpTraffic {
    pub requests: u64,
    pub in_flight: u64,
    pub response_heads: u64,
    pub client_errors: u64,
    pub server_errors: u64,
    pub completed: u64,
    pub body_errors: u64,
    pub cancelled: u64,
}

#[derive(Default)]
struct Counts {
    requests: AtomicU64,
    in_flight: AtomicU64,
    response_heads: AtomicU64,
    client_errors: AtomicU64,
    server_errors: AtomicU64,
    completed: AtomicU64,
    body_errors: AtomicU64,
    cancelled: AtomicU64,
}

#[derive(Clone, Default)]
pub(crate) struct HttpLog(Arc<Counts>);

enum End {
    Completed,
    BodyError,
    Cancelled,
}

struct Active {
    counts: Arc<Counts>,
    method: Method,
    end: End,
}

struct Counted {
    body: Body,
    active: Option<Active>,
}

impl HttpLog {
    pub(crate) fn read(&self) -> HttpTraffic {
        let counts = &self.0;
        HttpTraffic {
            requests: counts.requests.load(Ordering::Relaxed),
            in_flight: counts.in_flight.load(Ordering::Relaxed),
            response_heads: counts.response_heads.load(Ordering::Relaxed),
            client_errors: counts.client_errors.load(Ordering::Relaxed),
            server_errors: counts.server_errors.load(Ordering::Relaxed),
            completed: counts.completed.load(Ordering::Relaxed),
            body_errors: counts.body_errors.load(Ordering::Relaxed),
            cancelled: counts.cancelled.load(Ordering::Relaxed),
        }
    }
}

pub(super) async fn counted(State(log): State<HttpLog>, request: Request, next: Next) -> Response {
    log.0.requests.fetch_add(1, Ordering::Relaxed);
    log.0.in_flight.fetch_add(1, Ordering::Relaxed);
    let active = Active {
        counts: log.0,
        method: request.method().clone(),
        end: End::Cancelled,
    };
    active.response(next.run(request).await)
}

impl Active {
    fn finish(mut self, end: End) {
        self.end = end;
    }

    fn response(self, response: Response) -> Response {
        self.counts.response_heads.fetch_add(1, Ordering::Relaxed);
        let status = response.status();
        if status.is_client_error() {
            self.counts.client_errors.fetch_add(1, Ordering::Relaxed);
        }
        if status.is_server_error() {
            self.counts.server_errors.fetch_add(1, Ordering::Relaxed);
        }
        let (head, body) = response.into_parts();
        let tunnel = self.method == Method::CONNECT && status.is_success();
        let no_body = self.method == Method::HEAD
            || tunnel
            || status.is_informational()
            || matches!(status, StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED);
        let completed = no_body || body.is_end_stream();
        if completed {
            self.finish(End::Completed);
            return Response::from_parts(head, body);
        }
        Response::from_parts(
            head,
            Body::new(Counted {
                body,
                active: Some(self),
            }),
        )
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        let counter = match self.end {
            End::Completed => &self.counts.completed,
            End::BodyError => &self.counts.body_errors,
            End::Cancelled => &self.counts.cancelled,
        };
        counter.fetch_add(1, Ordering::Relaxed);
        self.counts.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Counted {
    fn finish(&mut self, end: End) {
        if let Some(active) = self.active.take() {
            active.finish(end);
        }
    }
}

impl http_body::Body for Counted {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = self.get_mut();
        let frame = Pin::new(&mut this.body).poll_frame(cx);
        match &frame {
            Poll::Ready(None) => this.finish(End::Completed),
            Poll::Ready(Some(Err(_))) => this.finish(End::BodyError),
            Poll::Ready(Some(Ok(_))) => {
                if this.body.is_end_stream() {
                    this.finish(End::Completed);
                }
            }
            Poll::Pending => {}
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

#[cfg(test)]
mod tests;
