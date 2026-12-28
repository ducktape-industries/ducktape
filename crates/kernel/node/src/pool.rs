// The frames a node has taken that no applied block has carried and whose anchor is still recent,
// each under the party it is from. They wait in one line, where the parties take turns by what their
// frames weigh and each party's frames keep the order they came in: it says what the next block
// carries and which frame is predicted next. What clients give is bounded by the room the parties
// share, and what a member hands over by a room of its own, twice as large.
// Each held frame is in the node's `Verified` for as long as it is held, and only a frame the pool
// adds goes in. `Mempool` holds it.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use abi::Receipt;
use abi::chain::Preconfirm;
use bytes::Bytes;
use commonware_cryptography::ed25519::PublicKey;
use host::{Submission, SubmissionId};

use crate::Source;
use crate::block::Filling;
use crate::frame::Checked;
use crate::room::Room;
use crate::verified::Verified;

/// How frames are weighed: each by its bytes and by what handling any frame costs, so neither many
/// small ones nor a few large ones take more than they weigh.
#[derive(Clone, Copy, Debug)]
pub struct Weights {
    /// What a frame weighs beside its bytes.
    pub each: usize,
    /// What the largest frame weighs, which is one block's worth.
    pub largest: usize,
}

impl Weights {
    pub fn of(&self, frame: usize) -> usize {
        self.each + frame
    }

    /// One block's worth runs while the next one's waits. Holding more would land nothing sooner.
    fn room(&self) -> usize {
        self.largest.saturating_mul(2)
    }

    /// The room a member has here for what it hands over: twice what its own pool has, since it takes
    /// new frames as soon as it has applied a block, and this node may still have to apply that one.
    fn room_of_a_member(&self) -> usize {
        self.room().saturating_mul(2)
    }
}

/// The order frames go in, into a block and through their predictions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// As they came: nobody waits for anybody, and a frame that needs another party's runs after it.
    Arrival,
    /// In turns: a party with little waiting goes before the rest of one with much.
    Turns,
}

/// Where a frame stands in the line. A party's next frame stands as far behind its last as that one
/// weighs, and one of a party that has nothing in the line stands beside the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    turn: u64,
    arrival: u64,
}

#[derive(Clone, Debug)]
pub struct Held<P> {
    pub id: SubmissionId,
    pub from: P,
    pub prediction: Option<Receipt>,
    arrival: u64,
    /// Nothing while this node has not applied the block the frame is anchored at.
    turn: Option<u64>,
    checked: Checked,
    source: Source,
    preconfirm: Preconfirm,
    given: Option<u64>,
}

impl<P> Held<P> {
    pub fn frame(&self) -> &[u8] {
        self.checked.frame()
    }

    pub fn shared(&self) -> Bytes {
        self.checked.shared()
    }

    pub fn submission(&self) -> &Submission {
        self.checked.submission()
    }

    /// Its number among the frames clients gave here, once the relay may hand it on. None for one a
    /// member relayed.
    pub fn given(&self) -> Option<u64> {
        self.given
    }

    /// The member that handed it over, and nobody for one a client gave here.
    fn giver(&self) -> Option<&PublicKey> {
        match &self.source {
            Source::Client | Source::Outside => None,
            Source::Peer(member) => Some(member),
        }
    }

    pub fn place(&self) -> Option<Place> {
        let turn = self.turn?;
        let arrival = self.arrival;
        Some(Place { turn, arrival })
    }

    pub(crate) fn checked(&self) -> &Checked {
        &self.checked
    }

    /// Whether it still waits for its prediction, which it goes into no block before.
    pub fn unpredicted(&self) -> bool {
        self.is_predicted() && self.prediction.is_none()
    }

    /// Whether whoever gave it asked for its prediction, or it is held by it.
    fn is_predicted(&self) -> bool {
        self.preconfirm == Preconfirm::On || self.source == Source::Outside
    }

    /// Whether it leaves if its prediction refuses it: one from outside that never applied.
    pub(crate) fn is_on_trial(&self) -> bool {
        self.source == Source::Outside && self.prediction.is_none()
    }
}

#[derive(Debug)]
pub struct Pool<P> {
    verified: Verified,
    weights: Weights,
    /// What all that is held weighs, by party. Where it is full a client's frame is refused.
    room: Room<P>,
    /// What each member handed over, by party as in that member's own pool. All it took from its
    /// clients has a place here then, and no validator chooses which of its frames it holds.
    handed: HashMap<PublicKey, Room<P>>,
    arrivals: u64,
    held: HashMap<SubmissionId, Held<P>>,
    line: BTreeMap<Place, SubmissionId>,
    /// Where each party's frames stand in the line.
    of: BTreeMap<P, BTreeSet<Place>>,
    /// The relayed frames whose anchor this node has not applied, by its height and as they came.
    unanchored: BTreeMap<(u64, u64), SubmissionId>,
    to_predict: BTreeSet<Place>,
    /// How many of each party's frames in it were predicted over the block before.
    again: BTreeMap<P, usize>,
    gifts: u64,
    given: BTreeMap<u64, SubmissionId>,
}

impl<P: Clone + Ord> Pool<P> {
    pub fn new(verified: Verified, weights: Weights) -> Pool<P> {
        Pool {
            verified,
            weights,
            room: Room::new(weights.room()),
            handed: HashMap::new(),
            arrivals: 0,
            held: HashMap::new(),
            line: BTreeMap::new(),
            of: BTreeMap::new(),
            unanchored: BTreeMap::new(),
            to_predict: BTreeSet::new(),
            again: BTreeMap::new(),
            gifts: 0,
            given: BTreeMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.held.len()
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    pub fn get(&self, id: &SubmissionId) -> Option<&Held<P>> {
        self.held.get(id)
    }

    /// Whether a frame of `from` has a place: a client's in the room all share, and one a member hands
    /// over in that member's.
    pub fn has_place(&self, from: &P, source: &Source, checked: &Checked) -> bool {
        let weight = self.weigh(checked.frame());
        let room = match source {
            Source::Client | Source::Outside => Some(&self.room),
            Source::Peer(member) => self.handed.get(member),
        };
        room.is_none_or(|room| room.has_place(from, weight))
    }

    /// Whether all that is held weighs one block's worth at most.
    pub fn is_a_blocks_worth(&self) -> bool {
        self.room.held() <= self.weights.largest
    }

    pub fn admit(&mut self, checked: Checked, from: P, source: Source, preconfirm: Preconfirm) {
        if let Some(held) = self.hold(checked, from, source, preconfirm) {
            let id = held.id;
            self.line_up(&id);
        }
    }

    /// Holds a relayed frame that joins the line once [`Pool::line_up`] says this node has applied the
    /// block it is anchored at.
    pub fn admit_unanchored(&mut self, checked: Checked, from: P, source: Source) {
        if let Some(held) = self.hold(checked, from, source, Preconfirm::Off) {
            let anchored = held.submission().anchor.height;
            let (arrival, id) = (held.arrival, held.id);
            self.unanchored.insert((anchored, arrival), id);
        }
    }

    /// The relayed frames whose anchor a node that applied the block at `height` has.
    pub(crate) fn anchored_by(&self, height: u64) -> impl Iterator<Item = &Held<P>> {
        self.unanchored
            .range(..=(height, u64::MAX))
            .map(|(_, id)| &self.held[id])
    }

    fn hold(
        &mut self,
        checked: Checked,
        from: P,
        source: Source,
        preconfirm: Preconfirm,
    ) -> Option<&Held<P>> {
        let id = checked.id();
        let Entry::Vacant(vacant) = self.held.entry(id) else {
            return None;
        };
        self.verified.insert(&checked);
        let weight = self.weights.of(checked.frame().len());
        self.room.enter(from.clone(), weight);
        if let Source::Peer(member) = &source {
            let size = self.weights.room_of_a_member();
            let room = self.handed.entry(member.clone());
            let room = room.or_insert_with(|| Room::new(size));
            room.enter(from.clone(), weight);
        }
        let arrival = self.arrivals;
        self.arrivals += 1;
        Some(vacant.insert(Held {
            id,
            from,
            prediction: None,
            arrival,
            turn: None,
            checked,
            source,
            preconfirm,
            given: None,
        }))
    }

    /// Gives a held frame its place among those that may land.
    pub fn line_up(&mut self, id: &SubmissionId) {
        let Some(held) = self.held.get(id) else {
            return;
        };
        let turn = self.next_turn(&held.from);
        let arrival = held.arrival;
        let place = Place { turn, arrival };
        self.unanchored
            .remove(&(held.submission().anchor.height, arrival));
        self.line.insert(place, *id);
        self.of.entry(held.from.clone()).or_default().insert(place);
        let is_predicted = held.is_predicted();
        if let Some(held) = self.held.get_mut(id) {
            held.turn = Some(turn);
        }
        match is_predicted {
            true => {
                self.to_predict.insert(place);
            }
            false => self.give(id),
        }
    }

    fn weigh(&self, frame: &[u8]) -> usize {
        self.weights.of(frame.len())
    }

    fn next_turn(&self, from: &P) -> u64 {
        let first = self
            .line
            .first_key_value()
            .map_or(0, |(place, _)| place.turn);
        let last = self.of.get(from).and_then(BTreeSet::last);
        let after_its_last = last.map_or(0, |place| {
            let weight = self.weigh(self.held[&self.line[place]].frame());
            place.turn.saturating_add(weight as u64)
        });
        after_its_last.max(first)
    }

    /// Lets the relay hand on a frame a client gave.
    fn give(&mut self, id: &SubmissionId) {
        let Some(held) = self.held.get_mut(id) else {
            return;
        };
        if held.giver().is_none() && held.given.is_none() {
            held.given = Some(self.gifts);
            self.given.insert(self.gifts, *id);
            self.gifts += 1;
        }
    }

    pub fn predict(&mut self, id: &SubmissionId, prediction: Receipt) {
        self.pass(id);
        if let Some(held) = self.held.get_mut(id) {
            held.prediction = Some(prediction);
        }
        self.give(id);
    }

    /// A prediction stands for one state: over another, every frame predicted is predicted again.
    pub fn predict_again(&mut self) {
        self.to_predict.clear();
        self.again.clear();
        for held in self.held.values() {
            let Some(place) = held.place() else {
                continue;
            };
            if !held.is_predicted() {
                continue;
            }
            self.to_predict.insert(place);
            if held.prediction.is_some() {
                *self.again.entry(held.from.clone()).or_default() += 1;
            }
        }
    }

    /// Whether what was predicted over the block before is predicted again: all of it, or while the
    /// parties take turns, all but that of a party past its even share, which waits for its turns.
    pub fn caught_up(&self, order: Order) -> bool {
        let is_waited_for = |party| match order {
            Order::Arrival => true,
            Order::Turns => self.room.keeps_to_its_share(party, 0),
        };
        !self.again.keys().any(is_waited_for)
    }

    pub fn predicting(&self) -> bool {
        !self.to_predict.is_empty()
    }

    pub fn next_to_predict(&self, order: Order) -> Option<&Held<P>> {
        let place = match order {
            Order::Turns => self.to_predict.first(),
            Order::Arrival => self.to_predict.iter().min_by_key(|place| place.arrival),
        };
        Some(&self.held[self.line.get(place?)?])
    }

    /// Has a frame wait for no prediction any more, as one that could not be predicted.
    pub fn pass(&mut self, id: &SubmissionId) {
        let Some(held) = self.held.get(id) else {
            return;
        };
        let waited = held
            .place()
            .is_some_and(|place| self.to_predict.remove(&place));
        if !waited || held.prediction.is_none() {
            return;
        }
        if let Some(left) = self.again.get_mut(&held.from) {
            *left -= 1;
            if *left == 0 {
                self.again.remove(&held.from);
            }
        }
    }

    /// The frames that may land, in turns.
    pub fn line(&self) -> impl Iterator<Item = &Held<P>> {
        self.line.values().map(|id| &self.held[id])
    }

    /// What the block at `height` carries of the frames held that `before`, the blocks not applied yet,
    /// do not: each party's in the order they came, as many as `filling` takes. One that cannot go
    /// holds back what its party gave after it at the same node, and nothing of what the party gave
    /// elsewhere, which came in no order with it. While blocks still wait to run, a party gets no more
    /// into the next than one block's worth has room for beside theirs. `others_hold` says which
    /// frames a quorum holds, for `filling` takes little of the rest.
    pub fn next_block(
        &self,
        height: u64,
        mut filling: Filling,
        before: &Before<'_>,
        order: Order,
        others_hold: impl Fn(&Held<P>) -> bool,
    ) -> Vec<&Held<P>> {
        let mut waiting: Room<Option<&P>> = Room::new(self.weights.largest);
        for (id, weight) in before.waiting() {
            waiting.enter(self.held.get(id).map(|held| &held.from), weight);
        }
        let some_wait = waiting.held() > 0;
        let mut carried = Vec::new();
        let mut held_back: BTreeSet<(&P, Option<&PublicKey>)> = BTreeSet::new();
        for held in self.line() {
            let recent = held.submission().anchor.anchors(height);
            let may_land = recent && !before.carries(&held.id);
            let given_with = (&held.from, held.giver());
            if !may_land || held_back.contains(&given_with) {
                continue;
            }
            let from = Some(&held.from);
            let weighs = self.weigh(held.frame());
            let may_wait = !some_wait || waiting.has_place(&from, weighs);
            let may_go = !held.unpredicted() && may_wait;
            if !may_go || !filling.takes(&held.shared(), others_hold(held)) {
                held_back.insert(given_with);
                continue;
            }
            waiting.enter(from, weighs);
            carried.push(held);
        }
        if order == Order::Arrival {
            carried.sort_by_key(|held| held.arrival);
        }
        carried
    }

    pub fn remove(&mut self, ids: &[SubmissionId]) {
        for id in ids {
            self.pass(id);
            let Some(held) = self.held.remove(id) else {
                continue;
            };
            self.leave_room(&held);
            match held.place() {
                Some(place) => self.leave_line(&held.from, place),
                None => {
                    let anchored = held.submission().anchor.height;
                    self.unanchored.remove(&(anchored, held.arrival));
                }
            }
            if let Some(given) = held.given {
                self.given.remove(&given);
            }
            self.verified.remove(held.frame());
        }
    }

    fn leave_room(&mut self, held: &Held<P>) {
        let weight = self.weigh(held.frame());
        self.room.leave(&held.from, weight);
        let Some(member) = held.giver() else {
            return;
        };
        let Some(room) = self.handed.get_mut(member) else {
            return;
        };
        room.leave(&held.from, weight);
        if room.held() == 0 {
            self.handed.remove(member);
        }
    }

    fn leave_line(&mut self, from: &P, place: Place) {
        self.line.remove(&place);
        let Some(places) = self.of.get_mut(from) else {
            return;
        };
        places.remove(&place);
        if places.is_empty() {
            self.of.remove(from);
        }
    }

    /// The frame clients gave under this number, for as long as it is held.
    pub fn given(&self, number: u64) -> Option<&Held<P>> {
        let id = self.given.get(&number)?;
        Some(&self.held[id])
    }

    /// The frames clients gave that the relay may hand on, each with a number one it is told of later
    /// has a higher one than.
    pub fn given_by_clients(&self, from: u64) -> impl Iterator<Item = (u64, &Held<P>)> {
        self.given
            .range(from..)
            .map(|(given, id)| (*given, &self.held[id]))
    }
}

impl<P> Drop for Pool<P> {
    fn drop(&mut self) {
        for held in self.held.values() {
            self.verified.remove(held.frame());
        }
    }
}

/// What the blocks a new one builds on carry that this node has not applied: each block's height and
/// the weight of each frame in it.
#[derive(Debug, Default)]
pub struct Before<'a> {
    pub blocks: Vec<(u64, &'a HashMap<SubmissionId, usize>)>,
    /// The height being run.
    pub running: u64,
}

impl Before<'_> {
    fn carries(&self, id: &SubmissionId) -> bool {
        self.blocks
            .iter()
            .any(|(_, frames)| frames.contains_key(id))
    }

    fn waiting(&self) -> impl Iterator<Item = (&SubmissionId, usize)> {
        self.blocks
            .iter()
            .filter(|(height, _)| *height > self.running)
            .flat_map(|(_, frames)| frames.iter().map(|(id, weight)| (id, *weight)))
    }
}
