//! The content coding an answer leaves the node in, whichever door it was asked at: brotli, or gzip for
//! a reader that names no brotli, as a browser does to a plain-HTTP node. One that names neither reads
//! the answer's own bytes.
use std::io;

use async_compression::Level;
use async_compression::brotli::EncoderParams;
use async_compression::tokio::bufread::{BrotliEncoder, GzipEncoder};
use axum::Router;
use axum::body::{Body, HttpBody as _};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures::TryStreamExt as _;
use tokio_util::io::{ReaderStream, StreamReader};

const BROTLI_QUALITY: i32 = 5;
const BROTLI_WINDOW_BITS: i32 = 20;
const LEAST_THAT_SHRINKS: u64 = 512;
const LEAST_THAT_TELLS: u64 = 1 << 16;
const HTTP2_DEFAULT_FRAME: usize = 1 << 14;
const NO_TRANSFORM: &str = "no-transform";

#[derive(Clone, Copy)]
enum Coding {
    Brotli,
    Gzip,
}

pub(super) fn coded(routes: Router) -> Router {
    routes.layer(axum::middleware::from_fn(answered))
}

pub(super) fn taken(headers: &HeaderMap) -> bool {
    Coding::taken(headers).is_some()
}

/// What the bodies of an answer measure, and what they take where they are kept packed. A short one
/// may shrink more beside its like than it does alone, so what it takes says nothing.
#[derive(Default)]
pub(super) struct Kept {
    whole: u64,
    packed: u64,
}

impl Kept {
    pub(super) fn holds(&mut self, body: u64, takes: u64) {
        self.whole += body;
        if body >= LEAST_THAT_TELLS {
            self.packed += takes;
        }
    }

    /// Whether they would lose less than a tenth. Archives, pictures and films lose a few hundredths,
    /// text and code more than half.
    pub(super) fn stays(&self) -> bool {
        self.packed * 10 > self.whole * 9
    }
}

pub(super) fn as_it_is(answer: impl IntoResponse) -> Response {
    let mut answer = answer.into_response();
    let kept = HeaderValue::from_static(NO_TRANSFORM);
    answer.headers_mut().insert(header::CACHE_CONTROL, kept);
    answer
}

async fn answered(request: Request, next: Next) -> Response {
    let coding = Coding::taken(request.headers());
    let mut answer = next.run(request).await;
    if !codable(&answer) {
        return answer;
    }
    let varies = HeaderValue::from_static("accept-encoding");
    answer.headers_mut().append(header::VARY, varies);
    match coding {
        Some(coding) => coding.of(answer),
        None => answer,
    }
}

fn codable(answer: &Response) -> bool {
    let headers = answer.headers();
    let settled = [header::CONTENT_ENCODING, header::CONTENT_RANGE]
        .iter()
        .any(|name| headers.contains_key(name));
    let kept = said(headers, header::CACHE_CONTROL)
        .any(|directive| directive.trim().eq_ignore_ascii_case(NO_TRANSFORM));
    let size = answer.body().size_hint().exact();
    let shrinks = size.is_none_or(|size| size >= LEAST_THAT_SHRINKS);
    shrinks && !settled && !kept
}

fn said(headers: &HeaderMap, name: header::HeaderName) -> impl Iterator<Item = &str> {
    let values = headers.get_all(name).iter();
    values
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
}

fn takes(entry: &str, coding: &str) -> bool {
    let mut said = entry.split(';').map(str::trim);
    let named = said
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case(coding));
    let refused = said
        .filter_map(|said| said.strip_prefix("q="))
        .any(|weight| weight.parse() == Ok(0.0));
    named && !refused
}

impl Coding {
    fn taken(headers: &HeaderMap) -> Option<Coding> {
        [Coding::Brotli, Coding::Gzip].into_iter().find(|coding| {
            said(headers, header::ACCEPT_ENCODING).any(|entry| takes(entry, coding.name()))
        })
    }

    fn name(self) -> &'static str {
        match self {
            Coding::Brotli => "br",
            Coding::Gzip => "gzip",
        }
    }

    fn of(self, answer: Response) -> Response {
        let (mut head, body) = answer.into_parts();
        let plain = StreamReader::new(body.into_data_stream().map_err(io::Error::other));
        let body = match self {
            Coding::Brotli => {
                let params = EncoderParams::default()
                    .quality(Level::Precise(BROTLI_QUALITY))
                    .window_size(BROTLI_WINDOW_BITS);
                let coded = BrotliEncoder::with_params(plain, params);
                Body::from_stream(ReaderStream::with_capacity(coded, HTTP2_DEFAULT_FRAME))
            }
            Coding::Gzip => {
                let coded = GzipEncoder::new(plain);
                Body::from_stream(ReaderStream::with_capacity(coded, HTTP2_DEFAULT_FRAME))
            }
        };
        head.headers.remove(header::CONTENT_LENGTH);
        head.headers.remove(header::ACCEPT_RANGES);
        let name = HeaderValue::from_static(self.name());
        head.headers.insert(header::CONTENT_ENCODING, name);
        Response::from_parts(head, body)
    }
}

#[cfg(test)]
mod tests;
