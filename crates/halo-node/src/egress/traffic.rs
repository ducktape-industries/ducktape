//! Egress HTTP payload and attempt observations, retained across configuration changes.
use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Unbounded};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

mod io;
pub(super) use io::Incoming;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrafficCounts {
    pub requests: u64,
    pub in_flight: u64,
    pub response_heads: u64,
    pub completed: u64,
    pub failed: u64,
    pub cancelled: u64,
    pub client_errors: u64,
    pub server_errors: u64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrafficRow {
    pub service: String,
    pub counts: TrafficCounts,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrafficPage {
    pub total: TrafficCounts,
    pub rows: Vec<TrafficRow>,
    pub next: Option<String>,
}

#[derive(Default)]
struct Counts {
    requests: AtomicU64,
    in_flight: AtomicU64,
    response_heads: AtomicU64,
    completed: AtomicU64,
    failed: AtomicU64,
    cancelled: AtomicU64,
    client_errors: AtomicU64,
    server_errors: AtomicU64,
    bytes_sent: AtomicU64,
    bytes_received: AtomicU64,
}

#[derive(Default)]
struct Observed {
    total: Arc<Counts>,
    services: Mutex<BTreeMap<String, Arc<Counts>>>,
}

#[derive(Clone, Default)]
pub(super) struct Traffic(Arc<Observed>);

#[derive(Clone)]
pub(super) struct Counters {
    total: Arc<Counts>,
    service: Arc<Counts>,
}

enum End {
    Completed,
    Failed,
    Cancelled,
}

pub(super) struct Attempt {
    counters: Counters,
    end: End,
}

impl Counts {
    fn read(&self) -> TrafficCounts {
        TrafficCounts {
            requests: self.requests.load(Ordering::Relaxed),
            in_flight: self.in_flight.load(Ordering::Relaxed),
            response_heads: self.response_heads.load(Ordering::Relaxed),
            completed: self.completed.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            cancelled: self.cancelled.load(Ordering::Relaxed),
            client_errors: self.client_errors.load(Ordering::Relaxed),
            server_errors: self.server_errors.load(Ordering::Relaxed),
            bytes_sent: self.bytes_sent.load(Ordering::Relaxed),
            bytes_received: self.bytes_received.load(Ordering::Relaxed),
        }
    }
}

impl Traffic {
    pub(super) fn read(&self, after: Option<&str>, limit: usize) -> TrafficPage {
        let mut page = TrafficPage {
            total: self.0.total.read(),
            rows: Vec::new(),
            next: None,
        };
        if limit == 0 {
            return page;
        }
        let services = self
            .0
            .services
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bounds = (after.map_or(Unbounded, Excluded), Unbounded);
        let mut rows = services.range::<str, _>(bounds);
        page.rows = rows
            .by_ref()
            .take(limit)
            .map(|(service, counts)| TrafficRow {
                service: service.clone(),
                counts: counts.read(),
            })
            .collect();
        if rows.next().is_some() {
            page.next = page.rows.last().map(|row| row.service.clone());
        }
        page
    }

    pub(super) fn service(&self, name: &str) -> Counters {
        let mut services = self
            .0
            .services
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let service = services.entry(name.to_owned()).or_default().clone();
        Counters {
            total: self.0.total.clone(),
            service,
        }
    }
}

impl Counters {
    fn add(&self, field: fn(&Counts) -> &AtomicU64, value: u64) {
        field(&self.total).fetch_add(value, Ordering::Relaxed);
        field(&self.service).fetch_add(value, Ordering::Relaxed);
    }

    pub(super) fn start(&self) -> Attempt {
        self.add(|counts| &counts.requests, 1);
        self.add(|counts| &counts.in_flight, 1);
        Attempt {
            counters: self.clone(),
            end: End::Cancelled,
        }
    }
}

impl Attempt {
    pub(super) fn body(&self, bytes: bytes::Bytes) -> reqwest::Body {
        io::outgoing(bytes, self.counters.clone())
    }

    pub(super) fn incoming(self, response: reqwest::Response) -> Incoming {
        Incoming::new(response, self)
    }

    pub(super) fn failed(self) {
        self.finish(End::Failed);
    }

    fn finish(mut self, end: End) {
        self.end = end;
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        let counter: fn(&Counts) -> &AtomicU64 = match self.end {
            End::Completed => |counts| &counts.completed,
            End::Failed => |counts| &counts.failed,
            End::Cancelled => |counts| &counts.cancelled,
        };
        self.counters.add(counter, 1);
        self.counters
            .total
            .in_flight
            .fetch_sub(1, Ordering::Relaxed);
        self.counters
            .service
            .in_flight
            .fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests;
