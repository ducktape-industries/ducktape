// Facts the log keeps once each: a slab of entries that a table finds by key, and the slot that
// names an entry for as long as it is kept, which a segment holds in place of the key.

use std::hash::{BuildHasher, Hash, RandomState};

use hashbrown::HashTable;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct Slot(u32);

pub(super) struct Index<K, V> {
    entries: Vec<Option<(K, V)>>,
    free: Vec<u32>,
    table: HashTable<u32>,
    state: RandomState,
}

impl<K, V> Default for Index<K, V> {
    fn default() -> Self {
        Index {
            entries: Vec::new(),
            free: Vec::new(),
            table: HashTable::new(),
            state: RandomState::new(),
        }
    }
}

fn keyed<K, V>(entries: &[Option<(K, V)>], n: u32) -> &K {
    match &entries[n as usize] {
        Some((key, _)) => key,
        None => unreachable!("the table names only filled slots"),
    }
}

impl<K: Hash + Eq, V> Index<K, V> {
    pub(super) fn slot(&self, key: &K) -> Option<Slot> {
        let hash = self.state.hash_one(key);
        self.table
            .find(hash, |&n| keyed(&self.entries, n) == key)
            .map(|&n| Slot(n))
    }

    pub(super) fn contains_key(&self, key: &K) -> bool {
        self.slot(key).is_some()
    }

    pub(super) fn get(&self, key: &K) -> Option<&V> {
        self.slot(key).map(|slot| self.entry(slot).1)
    }

    pub(super) fn entry(&self, slot: Slot) -> (&K, &V) {
        match &self.entries[slot.0 as usize] {
            Some((key, value)) => (key, value),
            None => unreachable!("a slot is named only while its entry is kept"),
        }
    }

    pub(super) fn entry_mut(&mut self, slot: Slot) -> (&K, &mut V) {
        match &mut self.entries[slot.0 as usize] {
            Some((key, value)) => (key, value),
            None => unreachable!("a slot is named only while its entry is kept"),
        }
    }

    pub(super) fn insert(&mut self, key: K, value: V) -> (Slot, Option<V>) {
        if let Some(slot) = self.slot(&key) {
            let old = std::mem::replace(self.entry_mut(slot).1, value);
            return (slot, Some(old));
        }
        let hash = self.state.hash_one(&key);
        let n = match self.free.pop() {
            Some(n) => {
                self.entries[n as usize] = Some((key, value));
                n
            }
            None => {
                let n = u32::try_from(self.entries.len()).expect("fewer than 2^32 entries kept");
                self.entries.push(Some((key, value)));
                n
            }
        };
        let (entries, state) = (&self.entries, &self.state);
        self.table
            .insert_unique(hash, n, |&n| state.hash_one(keyed(entries, n)));
        (Slot(n), None)
    }

    pub(super) fn remove(&mut self, key: &K) -> Option<V> {
        let slot = self.slot(key)?;
        Some(self.take(slot).1)
    }

    pub(super) fn take(&mut self, slot: Slot) -> (K, V) {
        let hash = self.state.hash_one(self.entry(slot).0);
        match self.table.find_entry(hash, |&n| n == slot.0) {
            Ok(found) => {
                found.remove();
            }
            Err(_) => unreachable!("the table names every kept slot"),
        }
        self.free.push(slot.0);
        match self.entries[slot.0 as usize].take() {
            Some(entry) => entry,
            None => unreachable!("a slot is named only while its entry is kept"),
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.entries
            .iter()
            .flatten()
            .map(|(key, value)| (key, value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use abi::BlobId;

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
        assert_eq!(third, first);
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
        assert_eq!(again, slot);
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

    #[test]
    fn taking_a_slot_frees_it_and_leaves_every_other_key_where_it_was() {
        let mut index = Index::default();
        let (tomb, _) = index.insert((id(4), 9u64), "tomb");
        let (other, _) = index.insert((id(4), 10u64), "other");
        *index.entry_mut(other).1 = "moved";
        assert_eq!(index.take(tomb), ((id(4), 9), "tomb"));
        assert!(!index.contains_key(&(id(4), 9)));
        assert_eq!(index.slot(&(id(4), 10)), Some(other));
        assert_eq!(index.entry(other), (&(id(4), 10), &"moved"));
        let (next, _) = index.insert((id(5), 1), "next");
        assert_eq!(next, tomb);
        assert_eq!(index.get(&(id(5), 1)), Some(&"next"));
    }
}
