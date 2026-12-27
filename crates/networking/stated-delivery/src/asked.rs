//! The stated requests a requester waits on: each by its token until it is answered or lost, and by the
//! link it was queued on, whose end loses it. None has a deadline. How many wait at each peer is counted
//! here, for a requester leaves no more there than its channel has room for (`Stated::asks`).
#[cfg(test)]
mod tests;

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};
use std::hash::Hash;

use crate::{Fate, Link, Refusal, Token};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
    Unsent,
    Unread,
    Cut,
}

struct Waiting<P> {
    peer: P,
    token: Token,
    link: Option<Link>,
}

pub struct Asked<P, Id> {
    ids: HashMap<Token, Id>,
    waiting: HashMap<Id, Waiting<P>>,
    queued: HashMap<Link, BTreeSet<Id>>,
    unanswered: HashMap<P, usize>,
}

impl<P, Id> Default for Asked<P, Id> {
    fn default() -> Self {
        Asked {
            ids: HashMap::new(),
            waiting: HashMap::new(),
            queued: HashMap::new(),
            unanswered: HashMap::new(),
        }
    }
}

impl<P: Clone + Hash + Eq, Id: Copy + Hash + Ord> Asked<P, Id> {
    pub fn sent(&mut self, id: Id, peer: P, token: Token) {
        *self.unanswered.entry(peer.clone()).or_default() += 1;
        self.ids.insert(token, id);
        let link = None;
        self.waiting.insert(id, Waiting { peer, token, link });
    }

    pub fn unanswered(&self, peer: &P) -> usize {
        self.unanswered.get(peer).copied().unwrap_or_default()
    }

    pub fn holds(&self, id: Id) -> bool {
        self.waiting.contains_key(&id)
    }

    pub fn forget(&mut self, id: Id) {
        let Some(Waiting { peer, token, link }) = self.waiting.remove(&id) else {
            return;
        };
        self.ids.remove(&token);
        if let Entry::Occupied(mut unanswered) = self.unanswered.entry(peer) {
            *unanswered.get_mut() -= 1;
            if *unanswered.get() == 0 {
                unanswered.remove();
            }
        }
        let Some(link) = link else {
            return;
        };
        if let Some(ids) = self.queued.get_mut(&link) {
            ids.remove(&id);
            if ids.is_empty() {
                self.queued.remove(&link);
            }
        }
    }

    pub fn told(&mut self, fate: &Fate<P>) -> Vec<(Id, Lost)> {
        let lost: Vec<(Id, Lost)> = match fate {
            Fate::Queued { token, link, .. } => {
                self.queue(*token, *link);
                Vec::new()
            }
            Fate::Refused { token, why, .. } => {
                let lost = match why {
                    Refusal::NoSubchannel => Lost::Unread,
                    Refusal::NoLink | Refusal::NotStated | Refusal::Closed => Lost::Unsent,
                };
                self.ids
                    .get(token)
                    .map(|id| (*id, lost))
                    .into_iter()
                    .collect()
            }
            Fate::Ended { link, .. } => {
                let queued = self.queued.get(link).into_iter().flatten();
                queued.map(|id| (*id, Lost::Cut)).collect()
            }
            Fate::Credited { .. } => Vec::new(),
        };
        for (id, _) in &lost {
            self.forget(*id);
        }
        lost
    }

    fn queue(&mut self, token: Token, link: Link) {
        let Some(id) = self.ids.get(&token) else {
            return;
        };
        if let Some(waiting) = self.waiting.get_mut(id) {
            waiting.link = Some(link);
        }
        self.queued.entry(link).or_default().insert(*id);
    }
}
