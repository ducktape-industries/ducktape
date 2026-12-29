//! The blocks members sent as lists that this node has yet to put together, and what it asked for of
//! each. It does nothing itself: each thing that happens answers the steps to take. A block goes on
//! only once its own bytes hash to the id it was sent under.
use std::collections::{BTreeMap, HashMap, VecDeque};

use bytes::Bytes;
use chain_frame::block::{Block, Digest};
use commonware_consensus::types::Round;
use commonware_cryptography::ed25519::PublicKey;
use commonware_cryptography::{Digested, Digestible as _};
use commonware_p2p::{Fate, Token};
use commonware_utils::ordered::Set;
use stated_delivery::{Asked, Lost};

use super::message::{Ask, List, Part};
use crate::arrived::{Arrived, Name};

#[derive(Debug)]
pub(super) enum Step {
    /// Ask the member that sent the list for what it names that is not here.
    Ask { list: u64, of: PublicKey, ask: Ask },
    Built {
        from: PublicKey,
        round: Round,
        block: Digested<Block>,
    },
}

enum Slot {
    Here(Bytes),
    Lacking { name: Name, length: u32 },
}

struct Coming {
    from: PublicKey,
    round: Round,
    id: Digest,
    head: Block,
    slots: Vec<Slot>,
    lacking: usize,
    /// Whether what it lacks is still to be asked for, once its sender reads what it is asked.
    unasked: bool,
}

pub(super) struct Lists {
    arrived: Arrived,
    /// How many of each member's are put together beside each other.
    room: usize,
    numbered: u64,
    coming: BTreeMap<u64, Coming>,
    of: BTreeMap<PublicKey, VecDeque<u64>>,
    /// Where each frame that is not here goes: in which list, at which place.
    wanted: HashMap<Name, Vec<(u64, usize)>>,
    asked: Asked<PublicKey, u64>,
}

impl Lists {
    pub(super) fn new(arrived: Arrived, room: usize) -> Lists {
        Lists {
            arrived,
            room,
            numbered: 0,
            coming: BTreeMap::new(),
            of: BTreeMap::new(),
            wanted: HashMap::new(),
            asked: Asked::default(),
        }
    }

    pub(super) fn listed(&mut self, from: PublicKey, list: List) -> Vec<Step> {
        let Some(head) = list.head() else {
            tracing::debug!(
                target: "ducktape::consensus",
                event = "block_list_refused",
                %from,
                id = %list.id,
                reason = "no_block",
                "a member sent the list of a block no chain carries"
            );
            return Vec::new();
        };
        if self.numbered_as(&from, &list.id).is_some() {
            return Vec::new();
        }
        let (number, names) = self.expect(from, list, head);
        let mut steps = Vec::new();
        for name in names {
            let refused = !self.coming.contains_key(&number);
            if refused {
                break;
            }
            if let Some(frame) = self.arrived.want(name) {
                steps.extend(self.arrived(name, &frame));
            }
        }
        steps.extend(self.asks_or_builds(number));
        steps
    }

    /// Lines up `list`, the oldest of the same member's giving way, and answers its number and what it
    /// names.
    fn expect(&mut self, from: PublicKey, list: List, head: Block) -> (u64, Vec<Name>) {
        let number = self.numbered;
        self.numbered += 1;
        let mut names = Vec::new();
        let mut slots = Vec::with_capacity(list.parts.len());
        for (place, part) in list.parts.into_iter().enumerate() {
            slots.push(match part {
                Part::Whole(frame) => Slot::Here(frame),
                Part::Named { name, length } => {
                    let places = self.wanted.entry(name).or_default();
                    if places.is_empty() {
                        names.push(name);
                    }
                    places.push((number, place));
                    Slot::Lacking { name, length }
                }
            });
        }
        let lacking = (slots.iter())
            .filter(|slot| matches!(slot, Slot::Lacking { .. }))
            .count();
        let newest = self.of.entry(from.clone()).or_default();
        newest.push_back(number);
        let oldest = (newest.len() > self.room)
            .then(|| newest.front().copied())
            .flatten();
        self.coming.insert(
            number,
            Coming {
                from,
                round: list.round,
                id: list.id,
                head,
                slots,
                lacking,
                unasked: false,
            },
        );
        if let Some(oldest) = oldest {
            self.let_go(oldest);
        }
        (number, names)
    }

    fn asks_or_builds(&mut self, number: u64) -> Option<Step> {
        let coming = self.coming.get(&number)?;
        match coming.lacking {
            0 => self.built(number),
            _ => self.ask(number),
        }
    }

    /// Puts a frame in each list that waits for it.
    pub(super) fn arrived(&mut self, name: Name, frame: &Bytes) -> Vec<Step> {
        let mut steps = Vec::new();
        for (number, place) in self.wanted.remove(&name).unwrap_or_default() {
            let Some(coming) = self.coming.get_mut(&number) else {
                continue;
            };
            if !coming.takes(place, frame) {
                self.refuse(number, "wrong_length");
                continue;
            }
            if coming.lacking == 0 {
                steps.extend(self.built(number));
            }
        }
        steps
    }

    /// Its sender has said all it has of a list, so it is not asked again over another link.
    pub(super) fn answered(&mut self, from: &PublicKey, id: &Digest) {
        if let Some(number) = self.numbered_as(from, id) {
            self.asked.forget(number);
        }
    }

    pub(super) fn sent(&mut self, list: u64, token: Token) {
        if let Some(coming) = self.coming.get(&list) {
            self.asked.sent(list, coming.from.clone(), token);
        }
    }

    pub(super) fn unsent(&mut self, list: u64) {
        if let Some(coming) = self.coming.get_mut(&list) {
            coming.unasked = true;
        }
    }

    /// What was asked for over a link that ended is asked for again over the next. A member with nobody
    /// to read it has nothing to answer with, and is not asked again.
    pub(super) fn told(&mut self, fate: &Fate<PublicKey>) -> Vec<Step> {
        let lost = self.asked.told(fate).into_iter();
        let mut again: Vec<u64> = lost
            .filter(|(_, lost)| *lost != Lost::Unread)
            .map(|(number, _)| number)
            .collect();
        if let Fate::Credited { peer, .. } = fate {
            let theirs = self.of.get(peer).into_iter().flatten();
            again.extend(theirs.filter(|number| self.coming[number].unasked));
        }
        again
            .into_iter()
            .filter_map(|number| self.ask(number))
            .collect()
    }

    pub(super) fn track(&mut self, members: &Set<PublicKey>) {
        let gone = |member: &&PublicKey| members.position(member).is_none();
        let left: Vec<PublicKey> = self.of.keys().filter(gone).cloned().collect();
        let theirs = left.iter().flat_map(|member| self.of[member].clone());
        for number in theirs.collect::<Vec<_>>() {
            self.let_go(number);
        }
    }

    fn ask(&mut self, number: u64) -> Option<Step> {
        let coming = self.coming.get_mut(&number)?;
        coming.unasked = false;
        let slots = coming.slots.iter().zip(0u32..);
        let lacking = slots.filter(|(slot, _)| matches!(slot, Slot::Lacking { .. }));
        let ask = Ask {
            id: coming.id,
            places: lacking.map(|(_, place)| place).collect(),
        };
        tracing::debug!(
            target: "ducktape::consensus",
            event = "block_frames_asked",
            of = %coming.from,
            height = coming.head.height,
            carried = coming.slots.len(),
            lacking = coming.lacking,
            "the node lacks some of what a proposed block carries"
        );
        Some(Step::Ask {
            list: number,
            of: coming.from.clone(),
            ask,
        })
    }

    fn built(&mut self, number: u64) -> Option<Step> {
        let coming = self.let_go(number)?;
        let (from, round, id) = (coming.from.clone(), coming.round, coming.id);
        let Some(block) = coming.block() else {
            refused(&from, &id, "heading");
            return None;
        };
        let digest = block.digest();
        if digest != id {
            refused(&from, &id, "wrong_id");
            return None;
        }
        Some(Step::Built {
            from,
            round,
            block: Digested::precomputed(block, digest),
        })
    }

    fn refuse(&mut self, number: u64, reason: &'static str) {
        if let Some(coming) = self.let_go(number) {
            refused(&coming.from, &coming.id, reason);
        }
    }

    fn let_go(&mut self, number: u64) -> Option<Coming> {
        let coming = self.coming.remove(&number)?;
        self.asked.forget(number);
        if let Some(theirs) = self.of.get_mut(&coming.from) {
            theirs.retain(|held| *held != number);
            if theirs.is_empty() {
                self.of.remove(&coming.from);
            }
        }
        for slot in &coming.slots {
            if let Slot::Lacking { name, .. } = slot {
                self.wants_no_more(name, number);
            }
        }
        Some(coming)
    }

    fn wants_no_more(&mut self, name: &Name, number: u64) {
        let Some(places) = self.wanted.get_mut(name) else {
            return;
        };
        places.retain(|(list, _)| *list != number);
        if places.is_empty() {
            self.wanted.remove(name);
            self.arrived.want_no_more(name);
        }
    }

    fn numbered_as(&self, from: &PublicKey, id: &Digest) -> Option<u64> {
        let mut theirs = self.of.get(from)?.iter();
        theirs.find(|number| self.coming[number].id == *id).copied()
    }
}

impl Coming {
    /// Puts `frame` in its place, unless it is not as long as the list says.
    fn takes(&mut self, place: usize, frame: &Bytes) -> bool {
        let slot = &mut self.slots[place];
        let Slot::Lacking { length, .. } = slot else {
            return true;
        };
        if *length as usize != frame.len() {
            return false;
        }
        *slot = Slot::Here(frame.clone());
        self.lacking -= 1;
        true
    }

    fn block(self) -> Option<Block> {
        let frames = (self.slots.into_iter())
            .filter_map(|slot| match slot {
                Slot::Here(frame) => Some(frame),
                Slot::Lacking { .. } => None,
            })
            .collect();
        self.head.holding(frames)
    }
}

fn refused(from: &PublicKey, id: &Digest, reason: &'static str) {
    tracing::warn!(
        target: "ducktape::consensus",
        event = "block_list_refused",
        %from,
        %id,
        reason,
        "a member sent a list that is not of the block it names"
    );
}

#[cfg(test)]
mod tests;
