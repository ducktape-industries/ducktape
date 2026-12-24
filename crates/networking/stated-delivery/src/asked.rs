//! The stated requests a requester waits on: each by its token until it is answered or lost, and by the
//! link it was queued on, whose end loses it. None has a deadline.
#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap};
use std::hash::Hash;

use crate::{Fate, Link, Refusal, Token};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
    Unsent,
    Unread,
    Cut,
}

pub struct Asked<Id> {
    ids: HashMap<Token, Id>,
    waiting: HashMap<Id, (Token, Option<Link>)>,
    queued: HashMap<Link, BTreeSet<Id>>,
}

impl<Id> Default for Asked<Id> {
    fn default() -> Self {
        Asked {
            ids: HashMap::new(),
            waiting: HashMap::new(),
            queued: HashMap::new(),
        }
    }
}

impl<Id: Copy + Hash + Ord> Asked<Id> {
    pub fn sent(&mut self, id: Id, token: Token) {
        self.ids.insert(token, id);
        self.waiting.insert(id, (token, None));
    }

    pub fn holds(&self, id: Id) -> bool {
        self.waiting.contains_key(&id)
    }

    pub fn forget(&mut self, id: Id) {
        let Some((token, link)) = self.waiting.remove(&id) else {
            return;
        };
        self.ids.remove(&token);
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

    pub fn told<P>(&mut self, fate: &Fate<P>) -> Vec<(Id, Lost)> {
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
        self.waiting.insert(*id, (token, Some(link)));
        self.queued.entry(link).or_default().insert(*id);
    }
}
