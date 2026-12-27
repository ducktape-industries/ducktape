// Which open bundles name each blob and which of them each blob this node lacks holds open, so a
// look at the store is only for the blobs that landed since the look before, and whether an open
// bundle names a blob is one lookup.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use abi::BlobId;

use super::{Due, Open, Says, State};
use crate::contract::{Bundle, Custody, Entry, quorum};

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Tally {
    /// Open bundles.
    pub(super) open: usize,
    /// Open bundles lacking a blob here.
    pub(super) lacking: usize,
    /// Those of them the network does not hold either.
    pub(super) unheld: usize,
    /// Blobs some open bundle lacks here.
    pub(super) blobs: usize,
}

impl State {
    /// The blobs bundle n still lacks, if it is open naming these same blobs.
    pub(super) fn lacking(&self, n: u64, bundle: &Bundle) -> Option<BTreeSet<BlobId>> {
        let open = self.open.get(&n)?;
        let same = open.bundle.blobs == bundle.blobs;
        same.then(|| open.missing.clone())
    }

    /// Opens bundle n lacking `missing`, or takes its new record; a receipt posted for it
    /// already is kept.
    pub(super) fn track(&mut self, n: u64, bundle: Bundle, missing: BTreeSet<BlobId>) {
        self.touched.insert(n);
        let closed = self.close(n);
        let (posted, lacked) = closed
            .map(|open| (open.posted, open.missing))
            .unwrap_or_default();
        for id in &missing {
            self.awaiting.entry(*id).or_default().insert(n);
        }
        for entry in &bundle.blobs {
            self.naming.entry(entry.id).or_default().insert(n);
        }
        let open = Open {
            bundle,
            posted,
            missing,
        };
        self.open.insert(n, open);
        self.unwant(&lacked);
    }

    pub(super) fn forget(&mut self, n: u64) {
        let Some(closed) = self.close(n) else {
            return;
        };
        self.unwant(&closed.missing);
    }

    /// Closes each open bundle the state's records no longer hold.
    pub(super) fn keep_only(&mut self, recorded: &BTreeSet<u64>) {
        let gone: Vec<u64> = self
            .open
            .keys()
            .filter(|n| !recorded.contains(n))
            .copied()
            .collect();
        for n in gone {
            self.forget(n);
        }
    }

    fn unwant(&mut self, lacked: &BTreeSet<BlobId>) {
        for id in lacked {
            let awaited = self.awaiting.contains_key(id);
            if !awaited {
                self.wanted.remove(id);
            }
        }
    }

    fn close(&mut self, n: u64) -> Option<Open> {
        self.touched.insert(n);
        let open = self.open.remove(&n)?;
        for id in &open.missing {
            self.unawait(id, n);
        }
        for entry in &open.bundle.blobs {
            let_go(&mut self.naming, &entry.id, n);
        }
        Some(open)
    }

    pub(super) fn naming(&self, id: &BlobId) -> impl Iterator<Item = (&Open, &Entry)> {
        let bundles = self.naming.get(id).into_iter().flatten();
        bundles.filter_map(move |n| {
            let open = self.open.get(n)?;
            let entry = open.bundle.blobs.iter().find(|entry| entry.id == *id)?;
            Some((open, entry))
        })
    }

    fn unawait(&mut self, id: &BlobId, n: u64) {
        let_go(&mut self.awaiting, id, n);
    }

    /// Notes that blob id landed, and tells whoever looks at it where an open bundle awaits it.
    pub(super) fn arrived(&mut self, id: BlobId) {
        self.wanted.remove(&id);
        let awaited = self.awaiting.contains_key(&id);
        if awaited {
            self.arrived.insert(id);
            self.arrivals.notify_one();
        }
    }

    /// Takes the blobs noted as landed: each open bundle that lacks one, with its entry for it.
    pub(super) fn landed(&mut self) -> Vec<(u64, Entry)> {
        let arrived = std::mem::take(&mut self.arrived);
        let mut landed = Vec::new();
        for id in arrived {
            let Some(bundles) = self.awaiting.get(&id) else {
                continue;
            };
            for n in bundles {
                let entry = self
                    .open
                    .get(n)
                    .and_then(|open| open.bundle.blobs.iter().find(|entry| entry.id == id));
                landed.extend(entry.map(|entry| (*n, entry.clone())));
            }
        }
        landed
    }

    /// Bundle n lacks blob id no more.
    pub(super) fn holds(&mut self, n: u64, id: &BlobId) {
        let Some(open) = self.open.get_mut(&n) else {
            return;
        };
        open.missing.remove(id);
        self.unawait(id, n);
    }

    /// Bundle n lacks blob id again: it left the store after it landed.
    pub(super) fn lacks(&mut self, n: u64, id: BlobId) {
        let Some(open) = self.open.get_mut(&n) else {
            return;
        };
        open.missing.insert(id);
        self.awaiting.entry(id).or_default().insert(n);
    }

    /// Of `bundles`, closes each this node holds whole that the network holds, and, on a validator,
    /// answers each other whole one `me` owes a receipt, or owes it again: with the receipt
    /// posted for it, or, none posted yet, its blobs to look at once more before it is owed.
    pub(super) fn settle(
        &mut self,
        bundles: BTreeSet<u64>,
        me: &[u8],
        validators: &[Vec<u8>],
    ) -> Vec<(u64, Due, Vec<Entry>)> {
        let validator = validators.iter().any(|key| key == me);
        let mut settled = Vec::new();
        let mut owed = Vec::new();
        for n in bundles {
            let Some(open) = self.open.get(&n) else {
                continue;
            };
            let whole = open.missing.is_empty();
            if !whole {
                continue;
            }
            if open.bundle.held() {
                settled.push(n);
                continue;
            }
            let owes = validator && owes_a_receipt(&open.bundle, me, validators);
            if !owes {
                continue;
            }
            let blobs = match open.posted {
                Some(_) => Vec::new(),
                None => open.bundle.blobs.clone(),
            };
            let due = Due {
                says: Says::Receipt(n),
                posted: open.posted.clone(),
            };
            owed.push((n, due, blobs));
        }
        for n in settled {
            self.close(n);
        }
        owed
    }

    pub(super) fn touched(&mut self) -> BTreeMap<u64, bool> {
        std::mem::take(&mut self.touched)
            .into_iter()
            .map(|n| (n, self.open.contains_key(&n)))
            .collect()
    }

    pub(super) fn tally(&self) -> Tally {
        let lacking = || self.open.values().filter(|open| !open.missing.is_empty());
        Tally {
            open: self.open.len(),
            lacking: lacking().count(),
            unheld: lacking().filter(|open| !open.bundle.held()).count(),
            blobs: self.awaiting.len(),
        }
    }
}

fn let_go(bundles_of: &mut HashMap<BlobId, BTreeSet<u64>>, id: &BlobId, n: u64) {
    let Some(bundles) = bundles_of.get_mut(id) else {
        return;
    };
    bundles.remove(&n);
    if bundles.is_empty() {
        bundles_of.remove(id);
    }
}

/// A receipt already on the chain is owed again once validators left and those who stay sent
/// enough: the chain counts receipts only as one arrives.
fn owes_a_receipt(bundle: &Bundle, me: &[u8], validators: &[Vec<u8>]) -> bool {
    if !bundle.receipted_by(me) {
        return true;
    }
    let Custody::Receipted(keys) = &bundle.custody else {
        return false;
    };
    let counted = keys.iter().filter(|key| validators.contains(key)).count();
    counted >= quorum(validators.len())
}

#[cfg(test)]
mod tests;
