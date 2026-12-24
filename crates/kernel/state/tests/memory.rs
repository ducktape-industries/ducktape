//! What a store holds in memory while it takes in a synced commitment does not grow with the state:
//! its own binary, since it counts every byte the process allocates.
use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use commonware_runtime::{Runner as _, Supervisor as _, tokio};
use state::{Adoption, Commitment, Storage, Store, Writes, commitment_name};

const APP: &str = "app";
const BLOCKS: u64 = 64;
const KEYS: u64 = 256;
const VALUE: usize = 4096;
const STATE: usize = BLOCKS as usize * KEYS as usize * VALUE;

static HELD: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

struct Counted;

unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let held = HELD.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        MOST.fetch_max(held, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        HELD.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counted = Counted;

fn block(height: u64) -> Writes {
    let keys = (height * KEYS..(height + 1) * KEYS).map(|key| {
        let value = vec![key as u8; VALUE];
        (key.to_be_bytes().to_vec(), Some(value))
    });
    Writes {
        programs: BTreeMap::from([(APP.to_owned(), keys.collect())]),
        local: Default::default(),
    }
}

#[test]
fn an_adoption_holds_less_than_the_state_it_takes_in() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let config = tokio::Config::new().with_storage_directory(dir.join("runtime"));
    tokio::Runner::new(config).start(|context| async move {
        let storage = Storage::open(&dir.join("source")).unwrap();
        let mut store = Store::open(context.child("source"), "s", storage, [APP.to_owned()])
            .await
            .unwrap();
        for height in 0..BLOCKS {
            store.commit(height, block(height)).await.unwrap();
        }
        store.close(&[]).await.unwrap();
        drop(store);

        let storage = Storage::open(&dir.join("joined")).unwrap();
        let name = commitment_name("s", APP);
        let commitment = Commitment::open(context.child("synced"), &name);
        let commitments = BTreeMap::from([(APP.to_owned(), commitment.await.unwrap())]);
        let mut adoption = Adoption::default();
        let before = HELD.load(Ordering::Relaxed);
        MOST.store(before, Ordering::Relaxed);
        let joined = Store::adopt_from(
            context.child("joined"),
            "s",
            storage,
            BLOCKS - 1,
            commitments,
            &mut adoption,
        );
        let joined = joined.await.unwrap();
        let held = MOST.load(Ordering::Relaxed) - before;
        let totals = joined.storage().totals(APP).unwrap();
        assert_eq!(totals.value_bytes, STATE as u64);
        assert!(held < STATE, "{held} bytes held for a state of {STATE}");
    });
}
