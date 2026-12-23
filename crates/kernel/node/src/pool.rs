// The frames a node has taken that no applied block has carried and whose anchor is still recent,
// in the order the node took them. Each held frame is in the node's `Verified` for as long as it
// is held, and only a frame the pool adds goes in. `Mempool` holds it.

use std::collections::{BTreeMap, HashMap};

use abi::Receipt;
use bytes::Bytes;
use host::{Submission, SubmissionId};

use crate::Source;
use crate::frame::Checked;
use crate::verified::Verified;

#[derive(Clone, Debug)]
pub struct Held {
    pub id: SubmissionId,
    checked: Checked,
    pub prediction: Option<Receipt>,
    arrival: u64,
}

impl Held {
    pub fn frame(&self) -> &[u8] {
        self.checked.frame()
    }

    pub fn shared(&self) -> Bytes {
        self.checked.shared()
    }

    pub fn submission(&self) -> &Submission {
        self.checked.submission()
    }

    pub fn preconfirmed(&self) -> bool {
        self.prediction.is_some()
    }
}

#[derive(Debug)]
pub struct Pool {
    verified: Verified,
    arrivals: u64,
    held: HashMap<SubmissionId, Held>,
    arrived: BTreeMap<u64, SubmissionId>,
    given: BTreeMap<u64, SubmissionId>,
}

impl Pool {
    pub fn new(verified: Verified) -> Pool {
        Pool {
            verified,
            arrivals: 0,
            held: HashMap::new(),
            arrived: BTreeMap::new(),
            given: BTreeMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.held.len()
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    pub fn get(&self, id: &SubmissionId) -> Option<&Held> {
        self.held.get(id)
    }

    pub fn admit(&mut self, checked: Checked, prediction: Option<Receipt>, source: Source) {
        let id = checked.submission().id();
        if self.held.contains_key(&id) {
            return;
        }
        self.verified.insert(&checked);
        let arrival = self.arrivals;
        self.arrivals += 1;
        self.arrived.insert(arrival, id);
        match source {
            Source::Client => {
                self.given.insert(arrival, id);
            }
            Source::Peer => {}
        }
        let held = Held {
            id,
            checked,
            prediction,
            arrival,
        };
        self.held.insert(id, held);
    }

    pub fn predict(&mut self, id: &SubmissionId, prediction: Receipt) {
        if let Some(held) = self.held.get_mut(id) {
            held.prediction = Some(prediction);
        }
    }

    pub fn order(&self) -> impl Iterator<Item = &Held> {
        self.arrived.values().map(|id| &self.held[id])
    }

    pub fn remove(&mut self, ids: &[SubmissionId]) {
        for id in ids {
            if let Some(held) = self.held.remove(id) {
                self.arrived.remove(&held.arrival);
                self.given.remove(&held.arrival);
                self.verified.remove(held.frame());
            }
        }
    }

    pub fn given_by_clients(&self, from: u64) -> impl Iterator<Item = (u64, Bytes)> {
        self.given
            .range(from..)
            .map(|(arrival, id)| (*arrival, self.held[id].shared()))
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        for held in self.held.values() {
            self.verified.remove(held.frame());
        }
    }
}
