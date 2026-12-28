//! The requests a requester waits on, each by the link it went on, whose end loses it. A stated one has
//! no deadline and counts at its peer, where a requester leaves no more than there is room for
//! (`Way::Stated`). Of a plain one nothing but its link's end is told, so its requester keeps a deadline.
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

enum Waiting<P> {
    Stated {
        peer: P,
        token: Token,
        link: Option<Link>,
    },
    Plain {
        link: Link,
    },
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
        self.waiting
            .insert(id, Waiting::Stated { peer, token, link });
    }

    pub fn sent_plain(&mut self, id: Id, link: Link) {
        self.waiting.insert(id, Waiting::Plain { link });
        self.queued.entry(link).or_default().insert(id);
    }

    pub fn unanswered(&self, peer: &P) -> usize {
        self.unanswered.get(peer).copied().unwrap_or_default()
    }

    pub fn takes_room(&self, id: Id) -> bool {
        matches!(self.waiting.get(&id), Some(Waiting::Stated { .. }))
    }

    pub fn forget(&mut self, id: Id) {
        let link = match self.waiting.remove(&id) {
            Some(Waiting::Stated { peer, token, link }) => {
                self.ids.remove(&token);
                self.answered(peer);
                link
            }
            Some(Waiting::Plain { link }) => Some(link),
            None => None,
        };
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

    fn answered(&mut self, peer: P) {
        if let Entry::Occupied(mut unanswered) = self.unanswered.entry(peer) {
            *unanswered.get_mut() -= 1;
            if *unanswered.get() == 0 {
                unanswered.remove();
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
            Fate::Linked { .. } | Fate::Credited { .. } => Vec::new(),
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
        if let Some(Waiting::Stated { link: on, .. }) = self.waiting.get_mut(id) {
            *on = Some(link);
        }
        self.queued.entry(link).or_default().insert(*id);
    }
}
