//! Cumulative lane payload accounting, separate from QUIC framing and connection health.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use commonware_cryptography::ed25519::PublicKey;

macro_rules! counters {
    ($($field:ident),* $(,)?) => {
        #[derive(Clone, Debug, Default, PartialEq, Eq)]
        pub struct Traffic { $(pub $field: u64,)* }

        #[derive(Default)]
        struct Counters { $($field: AtomicU64,)* }

        impl Meter {
            $(pub(crate) fn $field(&self, amount: u64) {
                if amount == 0 { return; }
                self.total.$field.fetch_add(amount, Ordering::Relaxed);
                self.row.$field.fetch_add(amount, Ordering::Relaxed);
            })*
        }

        impl Counters {
            fn read(&self) -> Traffic {
                Traffic { $($field: self.$field.load(Ordering::Relaxed),)* }
            }
        }
    };
}

counters!(
    bytes_received,
    bytes_sent,
    streams_opened,
    streams_active,
    datagrams_received,
    datagrams_sent,
    open_failures,
    read_failures,
    write_failures,
    datagram_failures,
    datagrams_dropped,
);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TrafficKey {
    pub lane: String,
    pub peer: PublicKey,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrafficRow {
    pub key: TrafficKey,
    pub traffic: Traffic,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrafficPage {
    pub total: Traffic,
    pub rows: Vec<TrafficRow>,
    pub next: Option<TrafficKey>,
}

#[derive(Default)]
pub(crate) struct TrafficLog {
    total: Arc<Counters>,
    rows: Mutex<BTreeMap<TrafficKey, Arc<Counters>>>,
}

#[derive(Clone)]
pub(crate) struct Meter {
    total: Arc<Counters>,
    row: Arc<Counters>,
}

pub(crate) struct Active(Meter);

impl TrafficLog {
    pub(crate) fn at(&self, lane: &str, peer: &PublicKey) -> Meter {
        let key = TrafficKey {
            lane: lane.to_owned(),
            peer: peer.clone(),
        };
        let row = self
            .rows
            .lock()
            .expect("the traffic lock is never poisoned")
            .entry(key)
            .or_default()
            .clone();
        Meter {
            total: self.total.clone(),
            row,
        }
    }

    pub(crate) fn page(&self, after: Option<&TrafficKey>, limit: usize) -> TrafficPage {
        use std::ops::Bound::{Excluded, Unbounded};
        let table = self
            .rows
            .lock()
            .expect("the traffic lock is never poisoned");
        let lower = after.map_or(Unbounded, Excluded);
        let mut entries = table.range((lower, Unbounded));
        let rows: Vec<_> = entries
            .by_ref()
            .take(limit)
            .map(|(key, counters)| TrafficRow {
                key: key.clone(),
                traffic: counters.read(),
            })
            .collect();
        let next = match entries.next() {
            Some(_) => rows.last().map(|row| row.key.clone()),
            None => None,
        };
        TrafficPage {
            total: self.total.read(),
            rows,
            next,
        }
    }
}

impl Meter {
    pub(crate) fn opened(self) -> Active {
        self.streams_opened(1);
        self.streams_active(1);
        Active(self)
    }
}

impl std::ops::Deref for Active {
    type Target = Meter;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        self.0.total.streams_active.fetch_sub(1, Ordering::Relaxed);
        self.0.row.streams_active.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests;
