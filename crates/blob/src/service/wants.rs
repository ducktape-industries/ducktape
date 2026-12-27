// The blobs this node lacks: a want its gatherers ask for, and a fetch a caller waits on. Each is
// asked of the members, then rests on why its round missed; only an event that changes that fact
// makes it due again: nothing is asked on a timer.

use std::collections::{BTreeMap, BTreeSet, HashMap};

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
    /// These members could not be asked or serve no blobs, each with the count of its offer
    /// changes the round saw.
    Unreached(BTreeMap<PublicKey, u64>),
    /// As [Missed::Unreached], though one of them may yet answer on the link this node holds to it,
    /// or a storage that may have the blob did not answer, so no event is sure to follow.
    Unanswered(BTreeMap<PublicKey, u64>),
    /// This node could not read or write its own blob files.
    Unstored,
}

impl Missed {
    pub(super) fn reason(&self) -> &'static str {
        match self {
            Missed::Unlaned => "no_lane",
            Missed::Unheld => "unheld",
            Missed::Unreached(_) => "unreached",
            Missed::Unanswered(_) => "unanswered",
            Missed::Unstored => "unstored",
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
    /// The network's storages changed, or one started or stopped.
    Storages,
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

/// A blob a caller waits for, pulled by that caller at its own class.
struct Fetch {
    id: BlobId,
    standing: Standing,
}

impl Standing {
    fn wake(&mut self) -> bool {
        match self {
            Standing::Due => false,
            Standing::Pulling { woken } => {
                *woken = true;
                false
            }
            Standing::Resting(_) => {
                *self = Standing::Due;
                true
            }
        }
    }

    fn missed(&mut self, missed: Missed, offer_changed_while_asked: bool) -> Option<Missed> {
        let Standing::Pulling { woken } = *self else {
            return None;
        };
        let asks_again = woken || offer_changed_while_asked;
        if asks_again {
            *self = Standing::Due;
            return None;
        }
        *self = Standing::Resting(missed.clone());
        Some(missed)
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
        Wake::Storages => true,
        Wake::Member(_) => false,
    }
}

fn wakes_a_rest(missed: &Missed, wake: &Wake) -> bool {
    match wake {
        Wake::Members => true,
        Wake::Served => *missed == Missed::Unlaned,
        Wake::Storages => true,
        Wake::Member(key) => match missed {
            Missed::Unreached(seen) | Missed::Unanswered(seen) => seen.contains_key(*key),
            Missed::Unlaned | Missed::Unheld | Missed::Unstored => false,
        },
    }
}

/// Every blob this node wants or fetches, and how often each member's offer changed.
#[derive(Default)]
pub(super) struct Wants {
    wants: BTreeMap<BlobId, Want>,
    fetches: BTreeMap<u64, Fetch>,
    fetches_begun: u64,
    unstored: BTreeSet<BlobId>,
    unanswered: BTreeSet<BlobId>,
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
        want.standing.wake()
    }

    pub(super) fn named<'a>(&mut self, ids: impl IntoIterator<Item = &'a BlobId>) -> bool {
        let mut due = false;
        for id in ids {
            if let Some(want) = self.wants.get_mut(id) {
                due |= want.standing.wake();
            }
            due |= self.staged(id);
        }
        due
    }

    pub(super) fn staged(&mut self, id: &BlobId) -> bool {
        let mut due = false;
        for fetch in self.fetches.values_mut() {
            if fetch.id == *id {
                due |= fetch.standing.wake();
            }
        }
        due
    }

    pub(super) fn fetching(&mut self, id: BlobId) -> u64 {
        self.fetches_begun += 1;
        let fetch = Fetch {
            id,
            standing: Standing::Due,
        };
        self.fetches.insert(self.fetches_begun, fetch);
        self.fetches_begun
    }

    pub(super) fn fetched(&mut self, number: u64) {
        self.fetches.remove(&number);
    }

    pub(super) fn wake_fetch(&mut self, number: u64) {
        if let Some(fetch) = self.fetches.get_mut(&number) {
            fetch.standing.wake();
        }
    }

    pub(super) fn fetch_rests(&self, number: u64) -> bool {
        self.fetches
            .get(&number)
            .is_some_and(|fetch| matches!(fetch.standing, Standing::Resting(_)))
    }

    pub(super) fn fetch_pulled(&mut self, number: u64) {
        if let Some(fetch) = self.fetches.get_mut(&number) {
            fetch.standing = Standing::Pulling { woken: false };
        }
    }

    pub(super) fn fetch_missed(&mut self, number: u64, missed: Missed, source_failed: bool) {
        let offer_changed = self.offer_changed_while_asked(&missed);
        let Some(fetch) = self.fetches.get_mut(&number) else {
            return;
        };
        let id = fetch.id;
        let Some(missed) = fetch.standing.missed(missed, offer_changed) else {
            return;
        };
        self.rests(id, &missed);
        if source_failed {
            self.unanswered.insert(id);
        }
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

    pub(super) fn lost(&mut self, id: BlobId, declared: Option<Entry>) {
        self.wants.entry(id).or_insert(Want {
            declared,
            standing: Standing::Due,
        });
    }

    pub(super) fn stored(&mut self) -> bool {
        let unstored = std::mem::take(&mut self.unstored);
        self.named(&unstored)
    }

    pub(super) fn went_on(&mut self) -> bool {
        let unanswered = std::mem::take(&mut self.unanswered);
        self.named(&unanswered)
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

    fn offer_changed_while_asked(&self, missed: &Missed) -> bool {
        match missed {
            Missed::Unreached(seen) | Missed::Unanswered(seen) => seen
                .iter()
                .any(|(member, at)| self.offer_seen(member) != *at),
            Missed::Unlaned | Missed::Unheld | Missed::Unstored => false,
        }
    }

    pub(super) fn missed(&mut self, id: &BlobId, missed: Missed) -> Option<Missed> {
        let offer_changed = self.offer_changed_while_asked(&missed);
        let want = self.wants.get_mut(id)?;
        let missed = want.standing.missed(missed, offer_changed)?;
        self.rests(*id, &missed);
        Some(missed)
    }

    fn rests(&mut self, id: BlobId, missed: &Missed) {
        match missed {
            Missed::Unstored => self.unstored.insert(id),
            Missed::Unanswered(_) => self.unanswered.insert(id),
            Missed::Unlaned | Missed::Unheld | Missed::Unreached(_) => false,
        };
    }

    pub(super) fn wake(&mut self, wake: &Wake) -> bool {
        if let Wake::Member(member) = wake {
            *self.offers_changed.entry((*member).clone()).or_default() += 1;
        }
        let wants = self.wants.values_mut().map(|want| &mut want.standing);
        let fetches = self.fetches.values_mut().map(|fetch| &mut fetch.standing);
        let mut due = false;
        for standing in wants.chain(fetches) {
            if wakes(standing, wake) {
                due |= standing.wake();
            }
        }
        due
    }
}

#[cfg(test)]
mod tests;
