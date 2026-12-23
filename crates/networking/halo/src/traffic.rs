//! Cumulative lane payload accounting, separate from QUIC framing and connection health: a total for
//! the process, and a row per lane of each key this node links or may dial, forgotten with the key.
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
    pub peer: PublicKey,
    pub lane: String,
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

type Lanes = BTreeMap<String, Arc<Counters>>;

#[derive(Default)]
pub(crate) struct TrafficLog {
    total: Arc<Counters>,
    peers: Mutex<BTreeMap<PublicKey, Lanes>>,
}

#[derive(Clone)]
pub(crate) struct Meter {
    total: Arc<Counters>,
    row: Arc<Counters>,
}

pub(crate) struct Active(Meter);

impl TrafficLog {
    pub(crate) fn at(&self, lane: &str, peer: &PublicKey, known: impl Fn() -> bool) -> Meter {
        let mut peers = self
            .peers
            .lock()
            .expect("the traffic lock is never poisoned");
        let row = match known() {
            true => {
                let lanes = peers.entry(peer.clone()).or_default();
                lanes.entry(lane.to_owned()).or_default().clone()
            }
            false => Arc::default(),
        };
        Meter {
            total: self.total.clone(),
            row,
        }
    }

    pub(crate) fn forget(&self, peer: &PublicKey) {
        self.peers
            .lock()
            .expect("the traffic lock is never poisoned")
            .remove(peer);
    }

    pub(crate) fn page(&self, after: Option<&TrafficKey>, limit: usize) -> TrafficPage {
        use std::ops::Bound::{Excluded, Included, Unbounded};
        let peers = self
            .peers
            .lock()
            .expect("the traffic lock is never poisoned");
        let from = after.map_or(Unbounded, |after| Included(&after.peer));
        let standing = peers.range::<PublicKey, _>((from, Unbounded));
        let mut entries = standing.flat_map(|(peer, lanes)| {
            let paged = after.filter(|after| after.peer == *peer);
            let from = paged.map_or(Unbounded, |after| Excluded(after.lane.as_str()));
            let lanes = lanes.range::<str, _>((from, Unbounded));
            lanes.map(move |(lane, counters)| (peer, lane, counters))
        });
        let rows: Vec<_> = entries
            .by_ref()
            .take(limit)
            .map(|(peer, lane, counters)| TrafficRow {
                key: TrafficKey {
                    peer: peer.clone(),
                    lane: lane.clone(),
                },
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
