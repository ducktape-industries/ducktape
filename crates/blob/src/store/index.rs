// The blobs the log holds, each id kept once: a slab of entries that a table finds by id, and the
// slot that names an entry for as long as its id is held, which a segment keeps in place of the id.

use std::hash::{BuildHasher, RandomState};

use abi::BlobId;
use hashbrown::HashTable;

#[derive(Clone, Copy)]
pub(super) struct Slot(u32);

pub(super) struct Index<V> {
    entries: Vec<Option<(BlobId, V)>>,
    free: Vec<u32>,
    table: HashTable<u32>,
    state: RandomState,
}

impl<V> Default for Index<V> {
    fn default() -> Self {
        Index {
            entries: Vec::new(),
            free: Vec::new(),
            table: HashTable::new(),
            state: RandomState::new(),
        }
    }
}

fn named<V>(entries: &[Option<(BlobId, V)>], n: u32) -> &BlobId {
    match &entries[n as usize] {
        Some((id, _)) => id,
        None => unreachable!("the table names only filled slots"),
    }
}

impl<V> Index<V> {
    fn find(&self, id: &BlobId) -> Option<u32> {
        let hash = self.state.hash_one(id);
        self.table
            .find(hash, |&n| named(&self.entries, n) == id)
            .copied()
    }

    pub(super) fn contains_key(&self, id: &BlobId) -> bool {
        self.find(id).is_some()
    }

    pub(super) fn get(&self, id: &BlobId) -> Option<&V> {
        let n = self.find(id)?;
        self.entries[n as usize].as_ref().map(|(_, value)| value)
    }

    pub(super) fn entry(&self, slot: Slot) -> (&BlobId, &V) {
        match &self.entries[slot.0 as usize] {
            Some((id, value)) => (id, value),
            None => unreachable!("a slot is named only while its id is held"),
        }
    }

    pub(super) fn insert(&mut self, id: BlobId, value: V) -> (Slot, Option<V>) {
        if let Some(n) = self.find(&id) {
            let old = self.entries[n as usize].replace((id, value));
            return (Slot(n), old.map(|(_, old)| old));
        }
        let n = match self.free.pop() {
            Some(n) => {
                self.entries[n as usize] = Some((id, value));
                n
            }
            None => {
                let n = u32::try_from(self.entries.len()).expect("fewer than 2^32 blobs held");
                self.entries.push(Some((id, value)));
                n
            }
        };
        let hash = self.state.hash_one(id);
        let (entries, state) = (&self.entries, &self.state);
        self.table
            .insert_unique(hash, n, |&n| state.hash_one(named(entries, n)));
        (Slot(n), None)
    }

    pub(super) fn remove(&mut self, id: &BlobId) -> Option<V> {
        let hash = self.state.hash_one(id);
        let entries = &self.entries;
        let (n, _) = self
            .table
            .find_entry(hash, |&n| named(entries, n) == id)
            .ok()?
            .remove();
        self.free.push(n);
        self.entries[n as usize].take().map(|(_, value)| value)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&BlobId, &V)> {
        self.entries.iter().flatten().map(|(id, value)| (id, value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> BlobId {
        BlobId::Sha256([n; 32])
    }

    #[test]
    fn a_slot_names_its_id_while_held_and_a_removed_ids_slot_goes_to_the_next_id() {
        let mut index = Index::default();
        let (first, old) = index.insert(id(1), "one");
        assert!(old.is_none());
        let (second, _) = index.insert(id(2), "two");
        assert_eq!(index.entry(first), (&id(1), &"one"));
        assert_eq!(index.entry(second), (&id(2), &"two"));
        assert_eq!(index.remove(&id(1)), Some("one"));
        assert!(!index.contains_key(&id(1)));
        assert_eq!(index.remove(&id(1)), None);
        let (third, _) = index.insert(id(3), "three");
        assert_eq!(third.0, first.0);
        assert_eq!(index.entry(third), (&id(3), &"three"));
        assert_eq!(index.get(&id(2)), Some(&"two"));
        let mut held: Vec<BlobId> = index.iter().map(|(id, _)| *id).collect();
        held.sort();
        assert_eq!(held, vec![id(2), id(3)]);
    }

    #[test]
    fn inserting_a_held_id_replaces_its_value_in_the_slot_it_already_has() {
        let mut index = Index::default();
        let (slot, _) = index.insert(id(7), 1);
        let (again, old) = index.insert(id(7), 2);
        assert_eq!(again.0, slot.0);
        assert_eq!(old, Some(1));
        assert_eq!(index.get(&id(7)), Some(&2));
        assert_eq!(index.iter().count(), 1);
    }

    #[test]
    fn every_id_is_found_after_the_table_grows() {
        let mut index = Index::default();
        let ids: Vec<BlobId> = (0..=255u8).map(|n| BlobId::Sha1([n; 20])).collect();
        let slots: Vec<Slot> = ids.iter().map(|id| index.insert(*id, *id).0).collect();
        for (id, slot) in ids.iter().zip(slots) {
            assert_eq!(index.get(id), Some(id));
            assert_eq!(index.entry(slot), (id, id));
        }
    }
}
