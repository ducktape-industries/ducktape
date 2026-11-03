//! Payload observations follow real body polls and response chunks, not declared lengths.
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use http_body::{Frame, SizeHint};
use http_body_util::{BodyExt as _, Full, StreamBody};

use super::{Attempt, Counters, End};

struct Outgoing {
    body: Full<Bytes>,
    counters: Counters,
}

pub(in crate::egress) struct Incoming {
    response: reqwest::Response,
    active: Option<Attempt>,
}

pub(super) fn outgoing(bytes: Bytes, counters: Counters) -> reqwest::Body {
    reqwest::Body::wrap(Outgoing {
        body: Full::new(bytes),
        counters,
    })
}

impl http_body::Body for Outgoing {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        let frame = Pin::new(&mut this.body).poll_frame(cx);
        let Poll::Ready(Some(Ok(piece))) = &frame else {
            return frame;
        };
        let Some(data) = piece.data_ref() else {
            return frame;
        };
        this.counters
            .add(|counts| &counts.bytes_sent, data.len() as u64);
        frame
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
}

impl Incoming {
    pub(super) fn new(response: reqwest::Response, active: Attempt) -> Incoming {
        active.counters.add(|counts| &counts.response_heads, 1);
        let status = response.status();
        if status.is_client_error() {
            active.counters.add(|counts| &counts.client_errors, 1);
        }
        if status.is_server_error() {
            active.counters.add(|counts| &counts.server_errors, 1);
        }
        if response.content_length() == Some(0) {
            active.finish(End::Completed);
            return Incoming {
                response,
                active: None,
            };
        }
        Incoming {
            response,
            active: Some(active),
        }
    }

    pub(in crate::egress) fn relayed(response: reqwest::Response) -> Incoming {
        Incoming {
            response,
            active: None,
        }
    }

    pub(in crate::egress) fn status(&self) -> reqwest::StatusCode {
        self.response.status()
    }

    pub(in crate::egress) fn headers(&self) -> &reqwest::header::HeaderMap {
        self.response.headers()
    }

    pub(in crate::egress) async fn chunk(&mut self) -> Result<Option<Bytes>, reqwest::Error> {
        let read = self.response.chunk().await;
        match &read {
            Ok(Some(bytes)) => {
                if let Some(active) = &self.active {
                    active
                        .counters
                        .add(|counts| &counts.bytes_received, bytes.len() as u64);
                }
            }
            Ok(None) => self.finish(End::Completed),
            Err(_) => self.finish(End::Failed),
        }
        read
    }

    pub(in crate::egress) async fn bytes(self) -> Result<Bytes, reqwest::Error> {
        let chunks = futures::stream::try_unfold(self, |mut response| async move {
            response
                .chunk()
                .await
                .map(|chunk| chunk.map(|bytes| (Frame::data(bytes), response)))
        });
        let collected = StreamBody::new(chunks).collect().await?;
        Ok(collected.to_bytes())
    }

    fn finish(&mut self, end: End) {
        if let Some(active) = self.active.take() {
            active.finish(end);
        }
    }
}
