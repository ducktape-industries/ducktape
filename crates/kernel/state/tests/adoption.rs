//! A store takes in a synced commitment a step at a time: a cut leaves a part of it that is begun
//! again and never read, and a store that adopts again takes in only what its source wrote since.
//! The totals of a program's rows are right after each.
use std::collections::BTreeMap;
use std::path::Path;

use abi::Scan;
use commonware_runtime::deterministic::{self, FaultConfig};
use commonware_runtime::{Runner as _, Supervisor as _};
use commonware_utils::probability;
use state::{Adoption, Commitment, Error, Storage, Store, Totals, Writes, commitment_name};

const APP: &str = "app";
const SOURCE: &str = "source";
const JOINED: &str = "joined";
const SEEDS: u64 = 16;
const STEPPED: u64 = 64;

type Ctx = deterministic::Context;
type Slots = Vec<(Vec<u8>, Option<Vec<u8>>)>;

fn writes(program: &str, slots: Slots) -> Writes {
    Writes {
        programs: BTreeMap::from([(program.to_owned(), slots.into_iter().collect())]),
        local: Default::default(),
    }
}

fn numbered(keys: std::ops::Range<u64>, value: Option<&[u8]>) -> Slots {
    keys.map(|key| {
        let name = format!("key/{key:06}").into_bytes();
        (name, value.map(<[u8]>::to_vec))
    })
    .collect()
}

fn stepped(height: u64) -> Slots {
    let large = vec![height as u8; 4096];
    let mut slots = numbered(height * 16..(height + 1) * 16, Some(&large));
    if height > 0 {
        slots.extend(numbered(height * 16 - 2..height * 16 - 1, None));
        slots.extend(numbered(height * 16 - 1..height * 16, Some(b"small")));
    }
    slots
}

async fn opened(context: Ctx, storage: Storage, programs: &[&str]) -> Store<Ctx> {
    let programs = programs.iter().map(|program| (*program).to_owned());
    Store::open(context, SOURCE, storage, programs)
        .await
        .unwrap()
}

fn rows(storage: &Storage, program: &str) -> Vec<(Vec<u8>, Vec<u8>)> {
    let rows = storage.iter(program, b"", None, false).unwrap();
    rows.map(Result::unwrap).collect()
}

fn counted(storage: &Storage, program: &str) -> Totals {
    let rows = rows(storage, program);
    Totals {
        keys: rows.len() as u64,
        key_bytes: rows.iter().map(|(key, _)| key.len() as u64).sum(),
        value_bytes: rows.iter().map(|(_, value)| value.len() as u64).sum(),
    }
}

fn agrees(joined: &Store<Ctx>, source: &Store<Ctx>) {
    assert_eq!(joined.roots().unwrap(), source.roots().unwrap());
    for program in source.programs() {
        let (joined, source) = (joined.storage(), source.storage());
        assert_eq!(rows(joined, program), rows(source, program), "{program}");
        assert_eq!(joined.totals(program).unwrap(), counted(joined, program));
    }
}

async fn adopted(
    context: &Ctx,
    source: &Store<Ctx>,
    storage: Storage,
    height: u64,
    adoption: &mut Adoption<Ctx>,
) -> Store<Ctx> {
    let mut commitments = BTreeMap::new();
    for (program, commitment) in source.commitments() {
        let mut files = adoption.files.remove(program);
        let name = commitment_name(JOINED, program);
        let synced = Commitment::sync_over(
            context
                .child("sync")
                .with_attribute("program", program)
                .with_attribute("height", height),
            &name,
            &mut files,
            commitment.target().unwrap(),
            commitment.serving(),
        );
        commitments.insert(program.clone(), synced.await.unwrap());
    }
    let context = context.child("joined").with_attribute("height", height);
    Store::adopt_from(context, JOINED, storage, height, commitments, adoption)
        .await
        .unwrap()
}

fn stepped_source(seed: u64, dir: &Path) -> (deterministic::Checkpoint, usize) {
    let runner = deterministic::Runner::seeded(seed);
    let (rows, checkpoint) = runner.start_and_recover(|context| async move {
        let storage = Storage::open(dir).unwrap();
        let mut store = opened(context.child("source"), storage, &[APP]).await;
        for height in 0..STEPPED {
            let block = writes(APP, stepped(height));
            store.commit(height, block).await.unwrap();
        }
        store.close(&[]).await.unwrap();
        rows(store.storage(), APP).len()
    });
    (checkpoint, rows)
}

#[test]
fn an_adoption_cut_between_two_steps_leaves_no_height_and_the_next_takes_in_all_of_it() {
    let mut between_steps = 0;
    for seed in 0..SEEDS {
        let (source, joined) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (source, joined) = (source.path(), joined.path());
        let (checkpoint, held) = stepped_source(seed, source);
        let left = deterministic::Runner::from(checkpoint).start(|context| async move {
            let name = commitment_name(SOURCE, APP);
            let storage = Storage::open(joined).unwrap();
            let commitment = Commitment::open(context.child("first"), &name).await;
            let commitments = BTreeMap::from([(APP.to_owned(), commitment.unwrap())]);
            let height = STEPPED - 1;
            let faults = context.storage_fault_config();
            *faults.write() = FaultConfig::default().read(probability!(0.2));
            let adopting = context.child("cut");
            let kept = storage.clone();
            let mut adoption = Adoption::default();
            let cut = Store::adopt_from(adopting, SOURCE, kept, height, commitments, &mut adoption);
            let cut = cut.await.is_err();
            *faults.write() = FaultConfig::default();
            let left = rows(&storage, APP).len();
            if cut {
                assert_eq!(storage.height().unwrap(), None);
            }

            let commitment = Commitment::open(context.child("second"), &name).await;
            let commitments = BTreeMap::from([(APP.to_owned(), commitment.unwrap())]);
            let adopting = context.child("whole");
            let mut adoption = Adoption::default();
            let whole = Store::adopt_from(
                adopting,
                SOURCE,
                storage,
                height,
                commitments,
                &mut adoption,
            );
            let whole = whole.await.unwrap();
            assert_eq!(whole.height().unwrap(), Some(height));
            let totals = whole.storage().totals(APP).unwrap();
            assert_eq!(totals, counted(whole.storage(), APP));
            let commitment = whole.commitment(APP).unwrap();
            let entries = commitment.entries().await.unwrap();
            assert_eq!(Vec::from_iter(entries), rows(whole.storage(), APP));
            left
        });
        between_steps += usize::from(0 < left && left < held);
    }
    assert!(between_steps > 0);
}

#[test]
fn a_commitment_no_store_took_in_takes_no_block() {
    deterministic::Runner::default().start(|context| async move {
        let mut commitment = Commitment::open(context.child("open"), "c").await.unwrap();
        let block = stepped(0).into_iter().collect();
        let refused = commitment.apply(0, &block).await;
        assert!(matches!(refused, Err(Error::Unindexed)), "{refused:?}");
    });
}

#[test]
fn a_removal_of_more_than_a_step_leaves_nothing_of_the_program() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    let long = |key: u64| {
        let mut key = key.to_be_bytes().to_vec();
        key.resize(1 << 10, b'k');
        (key, Some(Vec::new()))
    };
    let mut block = writes("big", (0..3 << 10).map(long).collect());
    let kept = writes("kept", numbered(0..1, Some(b"kept")));
    block.programs.extend(kept.programs);
    storage.commit(9, block).unwrap();
    storage.clear("big").unwrap();
    assert!(rows(&storage, "big").is_empty());
    assert_eq!(storage.totals("big").unwrap(), Totals::default());
    assert_eq!(rows(&storage, "kept").len(), 1);
}

#[test]
fn a_second_adoption_takes_in_only_what_changed_and_drops_a_program_that_is_gone() {
    deterministic::Runner::default().start(|context| async move {
        let (upstream, joined) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let upstream = Storage::open(upstream.path()).unwrap();
        let mut source = opened(context.child("source"), upstream, &[APP, "other"]).await;
        let mut first = writes(APP, numbered(0..64, Some(b"first")));
        first
            .programs
            .extend(writes("other", numbered(0..1, Some(b"9"))).programs);
        source.commit(0, first).await.unwrap();

        let storage = Storage::open(joined.path()).unwrap();
        let mut adoption = Adoption::default();
        let mut joined = adopted(&context, &source, storage, 0, &mut adoption).await;
        assert_eq!(adoption.replaced().len(), 2);
        agrees(&joined, &source);

        let mut next = numbered(0..1, None);
        next.extend(numbered(1..2, Some(b"second")));
        next.extend(numbered(64..65, Some(b"new")));
        source.commit(1, writes(APP, next)).await.unwrap();
        let again = numbered(0..1, Some(b"put again"));
        source.commit(2, writes(APP, again)).await.unwrap();
        source.remove_program("other").await.unwrap();

        let mut adoption = joined.release().await.unwrap();
        let storage = joined.storage().clone();
        let joined = adopted(&context, &source, storage, 2, &mut adoption).await;
        let replaced: Vec<_> = adoption.replaced().iter().collect();
        assert_eq!(replaced, ["other"]);
        assert_eq!(joined.height().unwrap(), Some(2));
        agrees(&joined, &source);
        assert!(rows(joined.storage(), "other").is_empty());
        let changed = Scan::prefix(b"key/00000");
        let changed = joined.view(vec![]).scan(APP, &changed).unwrap();
        assert_eq!(changed[0].value, b"put again");
        assert_eq!(changed[1].value, b"second");
    });
}

#[test]
fn a_store_that_adopts_again_takes_in_deletes_of_keys_written_where_its_source_has_pruned() {
    deterministic::Runner::default().start(|context| async move {
        let (upstream, joined) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let upstream = Storage::open(upstream.path()).unwrap();
        let mut source = opened(context.child("source"), upstream, &[APP]).await;
        for height in 0..3 {
            let keys = numbered(height * 2000..(height + 1) * 2000, Some(b"value"));
            source.commit(height, writes(APP, keys)).await.unwrap();
        }
        let storage = Storage::open(joined.path()).unwrap();
        let mut joined = adopted(&context, &source, storage, 2, &mut Adoption::default()).await;
        let end = joined.commitment(APP).unwrap().size().unwrap();

        let deleted = writes(APP, numbered(0..2500, None));
        source.commit(3, deleted).await.unwrap();
        let (start, floor) = {
            let commitment = source.commitment(APP).unwrap();
            let start = commitment.bounds().unwrap().start;
            (start, commitment.floor().unwrap())
        };
        assert!(2500 < start && floor < end);

        let mut adoption = joined.release().await.unwrap();
        let storage = joined.storage().clone();
        let mut joined = adopted(&context, &source, storage, 3, &mut adoption).await;
        assert!(adoption.replaced().is_empty());
        agrees(&joined, &source);

        let next = writes(APP, numbered(2400..2600, Some(b"next")));
        source.commit(4, next.clone()).await.unwrap();
        joined.commit(4, next).await.unwrap();
        agrees(&joined, &source);
        let bounds = |store: &Store<Ctx>| store.commitment(APP).unwrap().bounds().unwrap();
        assert_eq!(bounds(&joined), bounds(&source));
    });
}
