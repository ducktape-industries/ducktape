//! The persisted snapshot index at its boundary: what a take or a whole write hands its owner reads
//! back through a new index over the same store, and a take names the locations its chains let go.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use commonware_storage::index::persisted::{Backing, Index, Taken};
use commonware_storage::index::{Cursor as _, Factory, Unordered as _};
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
fn an_index_built_in_memory_is_written_whole_once_and_then_reads_its_store() {
    deterministic::Runner::default().start(|context| async move {
        let mut built: Persisted = Factory::new(context.child("index"), EightCap);
        built.insert(b"alpha", Loc::new(1));
        built.insert_and_retain(b"alpha", Loc::new(2), |location| **location != 1);
        built.insert(b"beta", Loc::new(4));
        built.remove(b"beta");
        built.insert(b"gamma", Loc::new(6));
        assert_eq!(values(&built, b"alpha"), vec![2]);

        let store = Store::default();
        let mut written = Vec::new();
        built
            .persist(Box::new(store.clone()), |key, chain| {
                written.push((key, chain.to_vec()));
                Ok::<(), ()>(())
            })
            .unwrap();
        assert_eq!(written.len(), 2);
        store.write(&Taken {
            chains: written,
            removed: Vec::new(),
        });

        assert!(built.take().chains.is_empty());
        assert_eq!(values(&built, b"alpha"), vec![2]);
        assert_eq!(values(&built, b"beta"), Vec::<u64>::new());
        assert_eq!(values(&over(&store), b"gamma"), vec![6]);
    });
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
