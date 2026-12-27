// The room several parties share. Whoever comes takes of what is free, and once it is full only a
// party that stays within its even share of it takes more, or one that holds nothing yet, so a crowd
// from one party is where that party's own next piece waits.

use std::collections::BTreeMap;

#[derive(Debug)]
pub struct Room<P> {
    size: usize,
    held: usize,
    of: BTreeMap<P, Part>,
}

#[derive(Debug, Default)]
struct Part {
    pieces: usize,
    weight: usize,
}

impl<P: Ord> Room<P> {
    pub fn new(size: usize) -> Room<P> {
        Room {
            size,
            held: 0,
            of: BTreeMap::new(),
        }
    }

    pub fn held(&self) -> usize {
        self.held
    }

    pub fn has_place(&self, party: &P, weight: usize) -> bool {
        let is_free = self.held.saturating_add(weight) <= self.size;
        let holds_nothing = !self.of.contains_key(party);
        is_free || holds_nothing || self.keeps_to_its_share(party, weight)
    }

    /// Whether `party` holds no more than its even share, with `weight` more.
    pub fn keeps_to_its_share(&self, party: &P, weight: usize) -> bool {
        let even_share = self.size / self.of.len().max(1);
        let held = self.of.get(party).map_or(0, |part| part.weight);
        held.saturating_add(weight) <= even_share
    }

    pub fn enter(&mut self, party: P, weight: usize) {
        let part = self.of.entry(party).or_default();
        part.pieces += 1;
        part.weight += weight;
        self.held += weight;
    }

    pub fn leave(&mut self, party: &P, weight: usize) {
        let Some(part) = self.of.get_mut(party) else {
            return;
        };
        part.pieces -= 1;
        part.weight -= weight;
        self.held -= weight;
        if part.pieces == 0 {
            self.of.remove(party);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Room;

    #[test]
    fn a_party_alone_fills_the_room_and_beside_others_keeps_to_its_even_share() {
        let mut room = Room::new(4);
        for _ in 0..4 {
            assert!(room.has_place(&"crowd", 1));
            room.enter("crowd", 1);
        }
        assert!(!room.has_place(&"crowd", 1), "nothing is free");

        assert!(
            room.has_place(&"newcomer", 3),
            "its first piece, whatever its size"
        );
        room.enter("newcomer", 1);
        assert!(room.has_place(&"newcomer", 1), "up to half of it");
        room.enter("newcomer", 1);
        assert!(!room.has_place(&"newcomer", 1));
        assert!(!room.has_place(&"crowd", 1));

        for _ in 0..3 {
            room.leave(&"crowd", 1);
        }
        assert_eq!(room.held(), 3);
        assert!(room.has_place(&"newcomer", 1), "what came free is anyone's");
        room.leave(&"crowd", 1);
        room.leave(&"newcomer", 1);
        room.leave(&"newcomer", 1);
        assert_eq!(room.held(), 0);
        assert!(room.of.is_empty(), "nobody who left is remembered");
    }
}
