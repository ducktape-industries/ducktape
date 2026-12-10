//! The persisted snapshot index at its boundary: what a take hands its owner reads back through a
//! new index over the same store, and a take names the locations its chains let go.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use commonware_storage::index::persisted::{Backing, Detached, Index, Taken};
use commonware_storage::index::{Cursor as _, Unordered as _};
use commonware_storage::merkle::{Location, mmr};
use commonware_storage::translator::EightCap;

type Loc = Location<mmr::Family>;
type Persisted = Index<mmr::Family, EightCap>;

#[derive(Clone, Default)]
struct Store(Arc<Mutex<HashMap<u64, Vec<u64>>>>);

impl Backing for Store {
    fn chain(&self, key: u64) -> Vec<u64> {
        self.0
            .lock()
            .unwrap()
            .get(&key)
            .cloned()
            .unwrap_or_default()
    }
}

impl Store {
    fn write(&self, taken: &Taken) {
        let mut chains = self.0.lock().unwrap();
        for (key, chain) in &taken.chains {
            match chain.is_empty() {
                true => chains.remove(key),
                false => chains.insert(*key, chain.clone()),
            };
        }
    }
}

fn over(store: &Store) -> Persisted {
    Index::new(EightCap, Box::new(store.clone()))
}

fn values(index: &Persisted, key: &[u8]) -> Vec<u64> {
    let mut values: Vec<u64> = index.get(key).map(|location| *location).collect();
    values.sort_unstable();
    values
}

#[test]
fn a_taken_chain_reads_back_through_a_new_index_over_the_same_store() {
    let store = Store::default();
    let mut first = over(&store);
    first.insert(b"alpha", Loc::new(3));
    first.insert(b"beta", Loc::new(5));
    store.write(&first.take());

    let reopened = over(&store);
    assert_eq!(values(&reopened, b"alpha"), vec![3]);
    assert_eq!(values(&reopened, b"beta"), vec![5]);
    assert_eq!(values(&reopened, b"gamma"), Vec::<u64>::new());
}

#[test]
fn a_take_names_the_locations_its_chains_let_go_and_skips_chains_read_unchanged() {
    let store = Store::default();
    let mut first = over(&store);
    first.insert(b"alpha", Loc::new(3));
    first.insert(b"beta", Loc::new(5));
    store.write(&first.take());

    let mut second = over(&store);
    {
        let mut cursor = second.get_mut(b"alpha").unwrap();
        assert_eq!(cursor.next().copied(), Some(Loc::new(3)));
        cursor.update(Loc::new(9));
    }
    assert!(second.get_mut(b"beta").is_some());
    second.remove(b"beta");
    let mut taken = second.take();
    taken.chains.sort_unstable();
    taken.removed.sort_unstable();
    assert_eq!(taken.removed, vec![3, 5]);
    assert_eq!(taken.chains.len(), 2);
    store.write(&taken);

    let third = over(&store);
    assert_eq!(values(&third, b"alpha"), vec![9]);
    assert_eq!(values(&third, b"beta"), Vec::<u64>::new());
    let mut unchanged = over(&store);
    assert!(unchanged.get_mut(b"alpha").is_some());
    assert!(unchanged.take().chains.is_empty());
}

#[test]
fn a_detached_index_holds_every_chain_until_attached_and_taken() {
    let mut detached: Persisted = Index::new(EightCap, Box::new(Detached));
    detached.insert(b"alpha", Loc::new(1));
    detached.insert_and_retain(b"alpha", Loc::new(2), |location| **location != 1);
    assert_eq!(values(&detached, b"alpha"), vec![2]);

    let store = Store::default();
    detached.attach(Box::new(store.clone()));
    store.write(&detached.take());
    assert_eq!(values(&over(&store), b"alpha"), vec![2]);
}

#[test]
fn a_cursor_walks_inserts_and_deletes_in_place() {
    let store = Store::default();
    let mut index = over(&store);
    index.insert(b"alpha", Loc::new(1));
    index.insert(b"alpha", Loc::new(2));
    {
        let mut cursor = index.get_mut(b"alpha").unwrap();
        assert!(cursor.next().is_some());
        cursor.delete();
        assert!(cursor.next().is_some());
        cursor.insert(Loc::new(7));
        assert!(cursor.next().is_none());
        cursor.insert(Loc::new(8));
    }
    assert_eq!(values(&index, b"alpha"), vec![2, 7, 8]);
}
