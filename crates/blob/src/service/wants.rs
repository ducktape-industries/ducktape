// The blobs this node wants and lacks. A want is asked of the members, then rests on why its round
// missed; only an event that changes that fact makes it due again: no want is asked on a timer.

use std::collections::{BTreeMap, HashMap};

use abi::BlobId;
use commonware_cryptography::ed25519::PublicKey;

use super::Wanting;
use crate::contract::Entry;

/// Why a round ended without the blob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Missed {
    /// This node's own lane table serves no blobs lane, so no member was asked.
    Unlaned,
    /// Every member answered that it lacks the blob.
    Unheld,
    /// These members could not be asked, each with the count of its offer changes the round saw.
    Unreached(BTreeMap<PublicKey, u64>),
    /// This node could not read or write its own blob files.
    Unstored,
}

impl Missed {
    pub(super) fn reason(&self) -> &'static str {
        match self {
            Missed::Unlaned => "no_lane",
            Missed::Unheld => "unheld",
            Missed::Unreached(_) => "unreached",
            Missed::Unstored => "unstored",
        }
    }

    pub(super) fn awaits(&self) -> &'static str {
        match self {
            Missed::Unlaned => {
                "this node's lane table serves no blobs lane; it asks for the blob once it does"
            }
            Missed::Unheld => {
                "every member lacks a blob this node wants; it asks again once a bundle naming it is recorded, a member relays its put or the members change"
            }
            Missed::Unreached(_) => {
                "members that may hold a blob this node wants could not be asked; it asks again once a link to one of them or the lanes it serves change"
            }
            Missed::Unstored => {
                "this node could not read or write its own blob files; it asks again once a bundle naming the blob is recorded, a member relays its put or the members change"
            }
        }
    }
}

/// An event that may change why a resting want missed.
#[derive(Debug)]
pub(super) enum Wake<'a> {
    /// The seated members changed.
    Members,
    /// This node's lane table changed.
    Served,
    /// A member's link or the lanes it serves changed.
    Member(&'a PublicKey),
}

/// Where a want stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Standing {
    /// The next free gatherer asks for it.
    Due,
    /// A round or the adopter holds it; woken, an event came that its round may not have seen.
    Pulling { woken: bool },
    /// Its last round missed it for this reason, and no event has changed that since.
    Resting(Missed),
}

/// A blob this node wants: its bundle's entry for it when one names it, and where it stands.
struct Want {
    declared: Option<Entry>,
    standing: Standing,
}

impl Want {
    fn wake(&mut self) -> bool {
        match &mut self.standing {
            Standing::Due => false,
            Standing::Pulling { woken } => {
                *woken = true;
                false
            }
            Standing::Resting(_) => {
                self.standing = Standing::Due;
                true
            }
        }
    }
}

fn wakes(standing: &Standing, wake: &Wake) -> bool {
    match standing {
        Standing::Due => false,
        Standing::Pulling { .. } => wakes_a_round(wake),
        Standing::Resting(missed) => wakes_a_rest(missed, wake),
    }
}

fn wakes_a_round(wake: &Wake) -> bool {
    match wake {
        Wake::Members => true,
        Wake::Served => true,
        Wake::Member(_) => false,
    }
}

fn wakes_a_rest(missed: &Missed, wake: &Wake) -> bool {
    match wake {
        Wake::Members => true,
        Wake::Served => *missed == Missed::Unlaned,
        Wake::Member(key) => match missed {
            Missed::Unreached(seen) => seen.contains_key(*key),
            Missed::Unlaned | Missed::Unheld | Missed::Unstored => false,
        },
    }
}

/// Every blob this node wants, and how often each member's offer changed.
#[derive(Default)]
pub(super) struct Wants {
    wants: BTreeMap<BlobId, Want>,
    offers_changed: HashMap<PublicKey, u64>,
}

impl Wants {
    pub(super) fn contains(&self, id: &BlobId) -> bool {
        self.wants.contains_key(id)
    }

    pub(super) fn ids(&self) -> impl Iterator<Item = &BlobId> {
        self.wants.keys()
    }

    pub(super) fn remove(&mut self, id: &BlobId) {
        self.wants.remove(id);
    }

    pub(super) fn want(&mut self, id: BlobId, declared: Entry) -> bool {
        let Some(want) = self.wants.get_mut(&id) else {
            let want = Want {
                declared: Some(declared),
                standing: Standing::Due,
            };
            self.wants.insert(id, want);
            return true;
        };
        want.declared = Some(declared);
        want.wake()
    }

    pub(super) fn named<'a>(&mut self, ids: impl IntoIterator<Item = &'a BlobId>) -> bool {
        let mut due = false;
        for id in ids {
            if let Some(want) = self.wants.get_mut(id) {
                due |= want.wake();
            }
        }
        due
    }

    pub(super) fn sought(&mut self, id: BlobId, declared: Option<Entry>) -> bool {
        let std::collections::btree_map::Entry::Vacant(vacant) = self.wants.entry(id) else {
            return false;
        };
        vacant.insert(Want {
            declared,
            standing: Standing::Pulling { woken: false },
        });
        true
    }

    pub(super) fn next(&mut self) -> Option<(BlobId, Option<Entry>)> {
        let (id, want) = self
            .wants
            .iter_mut()
            .find(|(_, want)| want.standing == Standing::Due)?;
        want.standing = Standing::Pulling { woken: false };
        Some((*id, want.declared.clone()))
    }

    pub(super) fn adopt(&mut self, id: &BlobId) -> Wanting {
        let Some(want) = self.wants.get_mut(id) else {
            return Wanting::Unwanted;
        };
        if let Standing::Pulling { .. } = want.standing {
            return Wanting::Pulling;
        }
        want.standing = Standing::Pulling { woken: false };
        Wanting::Adopting
    }

    pub(super) fn unadopted(&mut self, id: &BlobId) -> bool {
        let Some(want) = self.wants.get_mut(id) else {
            return false;
        };
        want.standing = Standing::Due;
        true
    }

    pub(super) fn offer_seen(&self, member: &PublicKey) -> u64 {
        self.offers_changed.get(member).copied().unwrap_or(0)
    }

    pub(super) fn missed(&mut self, id: &BlobId, missed: Missed) -> Option<Missed> {
        let offer_changed_while_asked = match &missed {
            Missed::Unreached(seen) => seen
                .iter()
                .any(|(member, at)| self.offer_seen(member) != *at),
            Missed::Unlaned | Missed::Unheld | Missed::Unstored => false,
        };
        let want = self.wants.get_mut(id)?;
        let Standing::Pulling { woken } = want.standing else {
            return None;
        };
        let asks_again = woken || offer_changed_while_asked;
        if asks_again {
            want.standing = Standing::Due;
            return None;
        }
        want.standing = Standing::Resting(missed.clone());
        Some(missed)
    }

    pub(super) fn wake(&mut self, wake: &Wake) -> bool {
        if let Wake::Member(member) = wake {
            *self.offers_changed.entry((*member).clone()).or_default() += 1;
        }
        let mut due = false;
        for want in self.wants.values_mut() {
            if wakes(&want.standing, wake) {
                due |= want.wake();
            }
        }
        due
    }
}

#[cfg(test)]
mod tests;
