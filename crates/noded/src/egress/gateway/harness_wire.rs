//! A gateway service answers harness in the harness wire: each ask is spelled in its provider's
//! wire with model-wire's adapt steps, and the provider's answer is read back into the harness
//! wire, a streamed answer's events as they fold.
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use abi::role::egress::http::{Head, Method};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use bytes::Bytes;
use model_gateway::Pin;
use model_wire::adapt::{self, Ask, Folding, Provider};
use model_wire::{
    Class, Event, Failure, LISTED, MODELS, Request, SUMMARY, Summarized, SummaryEvent, TURN,
    Target, event_data, sse, summary_sse,
};

use crate::egress::stream::Splitter;
use crate::egress::traffic::Incoming;

const EVENT_STREAM: &str = "text/event-stream";
const JSON: &str = "application/json";
const UNRELAYED: [&str; 5] = [
    "content-length",
    "content-type",
    "content-encoding",
    "transfer-encoding",
    "connection",
];

/// A harness-wire ask, read from the request harness sent a gateway service.
pub(super) struct Asking {
    provider: Provider,
    ask: Ask,
    request: Request,
    events: bool,
}

/// The provider's request for an ask, and whether its answer streams.
pub(super) struct Spelled {
    pub(super) head: Head,
    pub(super) body: Bytes,
    streams: bool,
}

impl Asking {
    pub(super) fn of(name: &str, head: &Head, body: &[u8]) -> Result<Asking, Failure> {
        let word = name.split('.').next().unwrap_or(name);
        let Some(provider) = Provider::named(word) else {
            let words = format!("{name} is named for no provider the harness wire is adapted to");
            return Err(Failure::new(Class::Wire, words));
        };
        let path = head.target.split('?').next().unwrap_or_default();
        let ask = match (path, path.strip_prefix(MODELS)) {
            (TURN, _) => Ask::Turn,
            (SUMMARY, _) => Ask::Summary,
            (LISTED, _) => Ask::Models,
            (_, Some(model)) => Ask::Model {
                name: model.to_owned(),
            },
            (_, None) => {
                let words = format!("nothing answers {path} in the harness wire");
                return Err(Failure::new(Class::Wire, words));
            }
        };
        let asks_a_prompt = matches!(ask, Ask::Turn | Ask::Summary);
        let request = match asks_a_prompt {
            true => serde_json::from_slice(body).map_err(|error| {
                let words = format!("the request is not the harness wire: {error}");
                Failure::new(Class::Wire, words)
            })?,
            false => Request::default(),
        };
        if ask == Ask::Summary {
            adapt::unblank(&request)?;
        }
        let events = head.headers.iter().any(|(name, value)| {
            let accepts = name.eq_ignore_ascii_case("accept");
            accepts && value.contains(EVENT_STREAM)
        });
        Ok(Asking {
            provider,
            ask,
            request,
            events,
        })
    }

    pub(super) fn pin(&self) -> Pin {
        match &self.request.target {
            Target::Pinned { account, .. } => Pin::Only(account.clone()),
            Target::Preferred { account, .. } => Pin::Prefer(account.clone()),
            Target::Unnamed | Target::Unpinned => Pin::Any,
        }
    }

    pub(super) fn known(&self) -> Option<Incoming> {
        let model = adapt::known(self.provider, &self.ask)?;
        let body = serde_json::to_vec(&model).unwrap_or_default();
        Some(whole(200, Vec::new(), JSON, body))
    }

    pub(super) fn spelled(&self) -> Result<Spelled, Failure> {
        let spelled = adapt::spell(self.provider, &self.ask, &self.request)?;
        let method = match spelled.head.method.as_str() {
            "GET" => Method::Get,
            _ => Method::Post,
        };
        let mut headers = spelled.head.headers;
        headers.push(("accept-encoding".to_owned(), "identity".to_owned()));
        Ok(Spelled {
            head: Head {
                method,
                target: spelled.head.target,
                headers,
            },
            body: Bytes::from(spelled.body),
            streams: spelled.head.streams,
        })
    }

    pub(super) async fn answered(
        self,
        incoming: Incoming,
        spelled: &Spelled,
        account: &str,
        pool: Vec<String>,
    ) -> Incoming {
        let status = incoming.status().as_u16();
        let provider_headers: Vec<(String, String)> = incoming
            .headers()
            .iter()
            .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_owned())))
            .collect();
        let budget = adapt::budget(
            self.provider,
            &provider_headers,
            Some(account.to_owned()),
            Some(pool),
        );
        let headers: Vec<(String, String)> = provider_headers
            .iter()
            .filter(|(name, _)| {
                !UNRELAYED
                    .iter()
                    .any(|unrelayed| name.eq_ignore_ascii_case(unrelayed))
            })
            .cloned()
            .chain(budget)
            .collect();
        let streamed = status == 200 && spelled.streams;
        if !streamed {
            let bytes = incoming.bytes().await.unwrap_or_default();
            let model = &self.request.model;
            let now = now();
            let read = adapt::read(
                self.provider,
                &self.ask,
                model,
                status,
                &provider_headers,
                &bytes,
                now,
            );
            return whole(read.status, headers, JSON, read.body);
        }
        let summary = self.ask == Ask::Summary;
        let folding = Folding::new(self.provider, &self.request.model);
        let summary_whole = summary && !self.events;
        if summary_whole {
            let read = Folded::new(incoming, folding, true).summarized().await;
            return match read {
                Ok(summary) => {
                    let body = serde_json::to_vec(&summary).unwrap_or_default();
                    whole(200, headers, JSON, body)
                }
                Err(failure) => whole(502, headers, JSON, adapt::failed(&failure)),
            };
        }
        let folded = Folded::new(incoming, folding, summary);
        let stream = futures::stream::unfold(folded, |mut folded| async move {
            let lines = folded.next().await?;
            Some((Ok::<Bytes, std::io::Error>(Bytes::from(lines)), folded))
        });
        answer(
            200,
            headers,
            EVENT_STREAM,
            reqwest::Body::wrap_stream(stream),
        )
    }
}

pub(super) fn refused(status: u16, failure: &Failure) -> Incoming {
    whole(status, Vec::new(), JSON, adapt::failed(failure))
}

/// A provider's stream folded into harness-wire lines, event by event as its bytes arrive.
struct Folded {
    incoming: Incoming,
    folding: Folding,
    split: Option<Splitter>,
    pending: VecDeque<Vec<u8>>,
    summary: bool,
    ended: Option<Event>,
    done: bool,
}

impl Folded {
    fn new(incoming: Incoming, folding: Folding, summary: bool) -> Folded {
        Folded {
            incoming,
            folding,
            split: Some(Splitter::default()),
            pending: VecDeque::new(),
            summary,
            ended: None,
            done: false,
        }
    }

    async fn next(&mut self) -> Option<String> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                let lines = self.lines(&event);
                if lines.is_empty() {
                    continue;
                }
                return Some(lines);
            }
            let Some(split) = self.split.as_mut() else {
                if self.done {
                    return None;
                }
                self.done = true;
                return Some(self.last());
            };
            let (events, open) = match self.incoming.chunk().await {
                Ok(Some(bytes)) => (split.push(&bytes), true),
                Ok(None) | Err(_) => (std::mem::take(split).finish(), false),
            };
            self.pending.extend(events);
            if !open {
                self.split = None;
            }
        }
    }

    async fn summarized(mut self) -> Result<Summarized, Failure> {
        self.done = true;
        while self.next().await.is_some() {}
        self.ending();
        adapt::summary_of(self.ended.take(), self.folding.reported_usage())
    }

    fn ending(&mut self) -> Option<Event> {
        if self.ended.is_some() {
            return None;
        }
        self.ended = self.folding.end();
        self.ended.clone()
    }

    fn lines(&mut self, event: &[u8]) -> String {
        let folded = event_data(event)
            .map(|data| self.folding.event(&data))
            .unwrap_or_default();
        let mut lines = String::new();
        for event in folded {
            if self.ended.is_some() {
                break;
            }
            let ends = event.ends();
            if !self.summary {
                lines.push_str(&sse(&event));
            }
            if ends {
                self.ended = Some(event);
            }
        }
        let quiet = lines.is_empty() && self.ended.is_none();
        if quiet {
            lines = format!(": {}\n\n", named(event));
        }
        lines
    }

    fn last(&mut self) -> String {
        let mut lines = String::new();
        let ending = self.ending();
        if !self.summary {
            lines.extend(ending.as_ref().map(sse));
        }
        if self.summary {
            let read = adapt::summary_of(self.ended.take(), self.folding.reported_usage());
            lines.push_str(&summary_sse(&SummaryEvent::from(read)).unwrap_or_default());
        }
        lines
    }
}

fn named(event: &[u8]) -> String {
    let text = String::from_utf8_lossy(event);
    let name = text
        .split(['\n', '\r'])
        .find_map(|line| line.strip_prefix("event:"))
        .map(str::trim)
        .filter(|name| !name.is_empty());
    name.unwrap_or("event").to_owned()
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

fn whole(status: u16, headers: Vec<(String, String)>, kind: &str, body: Vec<u8>) -> Incoming {
    answer(status, headers, kind, reqwest::Body::from(body))
}

fn answer(
    status: u16,
    headers: Vec<(String, String)>,
    kind: &str,
    body: reqwest::Body,
) -> Incoming {
    let mut response = axum::http::Response::new(body);
    *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    let named = response.headers_mut();
    let typed = ("content-type".to_owned(), kind.to_owned());
    for (name, value) in headers.into_iter().chain([typed]) {
        let name = HeaderName::from_bytes(name.as_bytes());
        let value = HeaderValue::from_str(&value);
        if let (Ok(name), Ok(value)) = (name, value) {
            named.append(name, value);
        }
    }
    Incoming::relayed(reqwest::Response::from(response))
}

#[cfg(test)]
mod tests;
