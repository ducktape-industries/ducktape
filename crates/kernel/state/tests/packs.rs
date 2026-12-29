//! A log whose closed stretches lie in packs answers, proves and goes on as the log it was: through
//! blocks that prune it, a reopen, a crash, a cut back to its database's block and a join. A pack
//! the disk changed is damage.
use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::ops::Range;
use std::path::Path;

use abi::Root;
use commonware_codec::Encode as _;
use commonware_runtime::deterministic::{self, FaultConfig, PartialWriteMode, WriteConfig};
use commonware_runtime::{
    Blob as _, Runner as _, Spawner, Storage as _, Supervisor as _, WriteOptions, reschedule, tokio,
};
use commonware_storage::Context;
use commonware_utils::probability;
use disk::Damage;
use futures::future::join_all;
use state::{
    Adoption, Commitment, Error, Location, OpenTo, Serving, Slot, Source as _, Storage, Store,
    SyncRequest, Touched, Writes, commitment_name, partition_prefix,
};

const APP: &str = "app";
const STRETCH: u64 = 16_384;
const NEW_ROWS: u64 = 12_000;
const GROWS: u64 = 5;
const CHURNS: u64 = 4;

type Ctx = deterministic::Context;
type Rows = BTreeMap<Vec<u8>, Slot>;

trait Runtime: Context + Spawner {}

impl<E: Context + Spawner> Runtime for E {}

fn key(row: u64) -> Vec<u8> {
    format!("key/{row}").into_bytes()
}

fn value(row: u64, height: u64) -> Vec<u8> {
    format!("{height}/{row}/{}", "x".repeat((row % 90) as usize)).into_bytes()
}

fn rows(height: u64) -> Rows {
    let new = height * NEW_ROWS..(height + 1) * NEW_ROWS;
    let grows = height < GROWS;
    if !grows {
        let old = (0..GROWS * NEW_ROWS).filter(|row| row % 4 == height % 4);
        let slot = |row| (row % 8 < 4).then(|| value(row, height));
        return old.map(|row| (key(row), slot(row))).collect();
    }
    let before = (new.start.saturating_sub(NEW_ROWS)..new.start).step_by(9);
    let changed = before.map(|row| (key(row), (row % 2 == 0).then(|| value(row, height))));
    new.map(|row| (key(row), Some(value(row, height))))
        .chain(changed)
        .collect()
}

fn block(height: u64) -> Writes {
    Writes {
        programs: BTreeMap::from([(APP.to_owned(), rows(height))]),
        local: Default::default(),
    }
}

async fn open<E: Runtime>(context: E, name: &str, dir: &Path) -> Result<Store<E>, Error> {
    Store::open(context, name, Storage::open(dir).unwrap(), [APP.to_owned()]).await
}

async fn grown<E: Runtime>(context: E, name: &str, dir: &Path, blocks: u64) -> Store<E> {
    let mut store = open(context, name, dir).await.unwrap();
    for height in 0..blocks {
        store.commit(height, block(height)).await.unwrap();
    }
    runs_after_a_reader(&store);
    store
}

fn runs_after_a_reader(store: &Store<impl Runtime>) {
    for core in ["the core before", "this core"] {
        store.runs_as(core).unwrap();
    }
}

fn partition(name: &str) -> String {
    let prefix = partition_prefix(&commitment_name(name, APP));
    format!("{prefix}packs")
}

async fn packs(context: &impl Runtime, name: &str) -> Vec<Vec<u8>> {
    let mut names = context.scan(&partition(name)).await.unwrap_or_default();
    names.sort();
    names
}

async fn packed(store: &mut Store<impl Runtime>) {
    runs_after_a_reader(store);
    while store.pack().await.unwrap() {
        reschedule().await;
    }
}

fn root(store: &Store<impl Runtime>) -> Root {
    store.root(APP).unwrap().unwrap()
}

fn start(store: &Store<impl Runtime>) -> u64 {
    store.commitment(APP).unwrap().bounds().unwrap().start
}

fn end(store: &Store<impl Runtime>) -> u64 {
    store.commitment(APP).unwrap().bounds().unwrap().end
}

async fn served(serving: &Serving<impl Runtime>) -> Vec<Vec<u8>> {
    let (from, end) = (*serving.target.range.start(), *serving.target.range.end());
    let mut answers = vec![serving.pinned().await.unwrap().encode().to_vec()];
    let mut at = from;
    while at < end {
        let most = NonZeroU64::new(5000).unwrap();
        let ops = serving.ops(at, most).await.unwrap();
        at += ops.len() as u64;
        answers.push(ops.encode().to_vec());
    }
    for start in (from..end).step_by(1499).chain([end - 1]) {
        let request = SyncRequest::Operations {
            size: Location::new(end),
            start: Location::new(start),
            max_ops: NonZeroU64::new(3).unwrap(),
        };
        let response = serving.serve(request).await.unwrap();
        answers.push(response.encode().to_vec());
    }
    answers
}

async fn alike(store: &Store<Ctx>, plain: &Store<Ctx>) {
    assert_eq!(root(store), root(plain));
    let [here, there] = [store, plain].map(|store| store.commitment(APP).unwrap());
    let (packed, whole) = (here.serving(), there.serving());
    assert_eq!(packed.target, whole.target);
    let answers_alike = served(&packed).await == served(&whole).await;
    assert!(answers_alike, "the answers differ");
    let live = here.entries().await.unwrap();
    let rows_alike = live == there.entries().await.unwrap();
    assert!(rows_alike, "the rows differ");
    let size = packed.target.range.end();
    for (key, value) in live.iter().step_by(701) {
        let [here, there] = [here.log(), there.log()];
        let from_packs = here.op_proof(*size, key, value).await.unwrap();
        let from_journal = there.op_proof(*size, key, value).await.unwrap();
        assert_eq!(from_packs, from_journal);
    }
}

#[test]
fn a_log_in_packs_answers_and_goes_on_as_the_log_it_was() {
    deterministic::Runner::default().start(|context| async move {
        let [dir, beside] = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let mut store = grown(context.child("store"), "s", dir.path(), GROWS).await;
        let mut plain = grown(context.child("plain"), "plain", beside.path(), GROWS).await;
        packed(&mut store).await;
        let first = packs(&context, "s").await;
        assert!(first.len() >= 3, "{} packs", first.len());
        assert_eq!(packs(&context, "plain").await, Vec::<Vec<u8>>::new());
        alike(&store, &plain).await;

        let reader = store.commitment(APP).unwrap().serving();
        let before = served(&reader).await;
        for height in GROWS..GROWS + CHURNS {
            store.commit(height, block(height)).await.unwrap();
            packed(&mut store).await;
            plain.commit(height, block(height)).await.unwrap();
            assert_eq!(root(&store), root(&plain));
        }
        assert!(start(&store) >= 2 * STRETCH, "from {}", start(&store));
        alike(&store, &plain).await;
        assert!(
            served(&reader).await == before,
            "a reader lost what it held"
        );

        let names = packs(&context, "s").await;
        assert!(names.contains(&first[0]));
        drop(reader);
        for height in GROWS + CHURNS..GROWS + 2 * CHURNS {
            store.commit(height, block(height)).await.unwrap();
        }
        let names = packs(&context, "s").await;
        assert!(!names.contains(&first[0]), "a dropped pack's file stays");
    });
}

fn on_disk(dir: &Path) -> tokio::Runner {
    tokio::Runner::new(tokio::Config::new().with_storage_directory(dir.join("runtime")))
}

#[test]
fn readers_of_one_pack_on_disk_are_answered_at_once() {
    let dir = tempfile::tempdir().unwrap();
    on_disk(dir.path()).start(|context| async move {
        let mut store = grown(context.child("store"), "s", dir.path(), GROWS + CHURNS).await;
        packed(&mut store).await;
        drop(store);
        let store = open(context.child("again"), "s", dir.path()).await.unwrap();
        let serving = store.commitment(APP).unwrap().serving();
        let at_once = join_all((0..8).map(|_| served(&serving))).await;
        let alone = served(&serving).await;
        assert!(at_once.iter().all(|answers| *answers == alone));
    });
}

async fn written(store: &mut Store<impl Runtime>, height: u64, keys: Range<u64>) {
    let rows = keys.map(|row| (key(row), Some(value(row, height))));
    let writes = Writes {
        programs: BTreeMap::from([(APP.to_owned(), rows.collect())]),
        local: Default::default(),
    };
    store.commit(height, writes).await.unwrap();
}

#[test]
fn a_log_on_disk_is_packed_on_from_peaks_that_its_first_pack_alone_holds() {
    const TWO_PEAKS: u64 = 6 * STRETCH;
    let new_rows = |n| (n + 1) * NEW_ROWS..(n + 2) * NEW_ROWS;
    let dir = tempfile::tempdir().unwrap();
    on_disk(dir.path()).start(|context| async move {
        let mut store = open(context.child("store"), "s", dir.path()).await.unwrap();
        let mut height = 0;
        while end(&store) < TWO_PEAKS + STRETCH * 3 / 4 {
            written(&mut store, height, 0..2_000).await;
            height += 1;
        }
        for new in 0..2 {
            written(&mut store, height + new, new_rows(new)).await;
        }
        packed(&mut store).await;
        assert!((TWO_PEAKS..TWO_PEAKS + STRETCH).contains(&start(&store)));
        assert_eq!(packs(&context, "s").await.len(), 1);
        for new in 2..4 {
            written(&mut store, height + new, new_rows(new)).await;
        }
        drop(store);

        let mut store = open(context.child("again"), "s", dir.path()).await.unwrap();
        packed(&mut store).await;
        assert_eq!(packs(&context, "s").await.len(), 2);
    });
}

#[test]
fn a_reopened_log_keeps_its_packs_and_drops_a_file_its_journal_does_not_go_on_from() {
    deterministic::Runner::default().start(|context| async move {
        let [dir, beside] = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let mut store = grown(context.child("store"), "s", dir.path(), GROWS).await;
        let mut plain = grown(context.child("plain"), "plain", beside.path(), GROWS).await;
        packed(&mut store).await;
        let names = packs(&context, "s").await;
        drop(store);

        let next = u64::from_be_bytes(names.last().unwrap()[8..].try_into().unwrap());
        let torn = [next, next + STRETCH].map(u64::to_be_bytes).concat();
        let (blob, _) = context.open(&partition("s"), &torn).await.unwrap();
        blob.write_at(0, b"torn".to_vec(), WriteOptions::default())
            .await
            .unwrap();
        blob.sync().await.unwrap();
        drop(blob);

        let mut store = open(context.child("again"), "s", dir.path()).await.unwrap();
        assert_eq!(packs(&context, "s").await, names);
        alike(&store, &plain).await;
        for height in GROWS..GROWS + 2 {
            store.commit(height, block(height)).await.unwrap();
            plain.commit(height, block(height)).await.unwrap();
        }
        packed(&mut store).await;
        alike(&store, &plain).await;
    });
}

#[test]
fn a_crash_while_packing_loses_nothing_and_the_packing_goes_on() {
    let torn = (0..12).filter(|seed| crash_while_packing(*seed)).count();
    assert!(torn >= 4, "{torn} of the crashes came with packs on disk");
}

fn crash_while_packing(seed: u64) -> bool {
    const BLOCKS: u64 = 4;
    let dir = tempfile::tempdir().unwrap();
    let runner = deterministic::Runner::seeded(seed);
    let (left, checkpoint) = runner.start_and_recover(|context| {
        let dir = &dir;
        async move {
            let mut store = grown(context.child("store"), "s", dir.path(), BLOCKS).await;
            let live = store.commitment(APP).unwrap().entries().await.unwrap();
            let root = root(&store);
            let writes = WriteConfig {
                failure_rate: probability!(0.02),
                retention_rate: probability!(0.5),
                mode: PartialWriteMode::Subset,
            };
            *context.storage_fault_config().write() = FaultConfig::default()
                .write(writes)
                .sync(probability!(0.1))
                .remove(probability!(0.3));
            while let Ok(true) = store.pack().await {
                reschedule().await;
            }
            let packs = packs(&context, "s").await.len();
            (root, live, packs)
        }
    });
    let (held, live, on_disk) = left;
    deterministic::Runner::from(checkpoint).start(|context| async move {
        *context.storage_fault_config().write() = FaultConfig::default();
        let mut store = open(context.child("healed"), "s", dir.path())
            .await
            .unwrap();
        assert_eq!(root(&store), held);
        let commitment = store.commitment(APP).unwrap();
        assert!(
            commitment.entries().await.unwrap() == live,
            "rows were lost"
        );
        packed(&mut store).await;
        let commitment = store.commitment(APP).unwrap();
        assert!(
            commitment.entries().await.unwrap() == live,
            "rows were lost"
        );
        assert!(!packs(&context, "s").await.is_empty());
        store.commit(BLOCKS, block(BLOCKS)).await.unwrap();
    });
    on_disk > 0
}

#[test]
fn a_joiner_goes_on_in_packs_of_its_own_and_joins_again_over_them() {
    deterministic::Runner::default().start(|context| async move {
        let [upstream, dir] = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let mut source = grown(context.child("source"), "s", upstream.path(), GROWS).await;
        packed(&mut source).await;
        let name = commitment_name("joined", APP);
        let serving = source.commitment(APP).unwrap().serving();
        let target = serving.target.clone();
        assert!(!target.range.start().is_multiple_of(STRETCH));
        let synced = Commitment::sync_from(context.child("sync"), &name, target, serving);
        let mut joined = Store::adopt_from(
            context.child("joined"),
            "joined",
            Storage::open(dir.path()).unwrap(),
            GROWS - 1,
            BTreeMap::from([(APP.to_owned(), synced.await.unwrap())]),
            &mut Adoption::default(),
        )
        .await
        .unwrap();
        packed(&mut joined).await;
        assert!(packs(&context, "joined").await.len() >= 2);
        alike(&joined, &source).await;
        joined.commit(GROWS, block(GROWS)).await.unwrap();
        source.commit(GROWS, block(GROWS)).await.unwrap();
        alike(&joined, &source).await;

        let storage = joined.storage().clone();
        let mut adoption = joined.release().await.unwrap();
        for height in GROWS + 1..GROWS + CHURNS {
            source.commit(height, block(height)).await.unwrap();
        }
        let serving = source.commitment(APP).unwrap().serving();
        let target = serving.target.clone();
        let mut files = adoption.files.remove(APP);
        let context_again = context.child("sync_again");
        let synced = Commitment::sync_over(context_again, &name, &mut files, target, serving).await;
        let mut joined = Store::adopt_from(
            context.child("joined_again"),
            "joined",
            storage,
            GROWS + CHURNS - 1,
            BTreeMap::from([(APP.to_owned(), synced.unwrap())]),
            &mut adoption,
        )
        .await
        .unwrap();
        alike(&joined, &source).await;
        packed(&mut joined).await;
        alike(&joined, &source).await;
    });
}

#[test]
fn a_store_packs_once_the_core_before_reads_packs_too_and_is_closed_to_the_others_first() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(context.child("store"), "s", dir.path()).await.unwrap();
        for height in 0..GROWS {
            store.commit(height, block(height)).await.unwrap();
        }
        assert!(!store.pack().await.unwrap());
        for start in ["its first start", "its second start"] {
            store.runs_as("the first core that reads packs").unwrap();
            assert!(!store.pack().await.unwrap(), "it packs at {start}");
        }
        store.commit(GROWS, block(GROWS)).await.unwrap();
        assert_eq!(store.storage().open_to().unwrap(), OpenTo::Every);

        store.runs_as("the core after it").unwrap();
        assert!(store.pack().await.unwrap());
        assert_eq!(store.storage().open_to().unwrap(), OpenTo::ReadersOfPacks);
        while store.pack().await.unwrap() {
            reschedule().await;
        }
        assert!(!packs(&context, "s").await.is_empty());
        store.commit(GROWS + 1, block(GROWS + 1)).await.unwrap();
        assert_eq!(store.storage().open_to().unwrap(), OpenTo::ReadersOfPacks);
        assert_eq!(store.storage().height().unwrap(), Some(GROWS + 1));
    });
}

#[test]
fn a_store_that_is_let_go_has_no_further_pack_written_and_packs_once_it_opens_again() {
    deterministic::Runner::default().start(|context| async move {
        let [dir, beside] = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let mut store = grown(context.child("store"), "s", dir.path(), GROWS).await;
        let plain = grown(context.child("plain"), "plain", beside.path(), GROWS).await;
        assert!(store.pack().await.unwrap());
        drop(store.release().await.unwrap());
        drop(store);
        assert_eq!(packs(&context, "s").await, Vec::<Vec<u8>>::new());

        let mut store = open(context.child("again"), "s", dir.path()).await.unwrap();
        alike(&store, &plain).await;
        packed(&mut store).await;
        assert!(packs(&context, "s").await.len() >= 3);
        alike(&store, &plain).await;
    });
}

#[test]
fn a_log_in_packs_is_cut_back_to_its_databases_block() {
    let [stored, logged] = [(); 2].map(|()| tempfile::tempdir().unwrap());
    let (stored, logged) = (stored.path(), logged.path());
    let left = deterministic::Runner::default()
        .start(|context| async move { root(&grown(context, "s", stored, GROWS).await) });
    let few = |height| {
        let rows = (0..100).map(|row| (key(row), Some(value(row, height))));
        Writes {
            programs: BTreeMap::from([(APP.to_owned(), rows.collect())]),
            local: Default::default(),
        }
    };
    deterministic::Runner::default().start(|context| async move {
        let mut store = grown(context.child("reached"), "s", logged, GROWS).await;
        for height in GROWS..GROWS + 3 {
            store.commit(height, few(height)).await.unwrap();
        }
        let whole = root(&store);
        packed(&mut store).await;
        assert!(!packs(&context, "s").await.is_empty());
        drop(store);
        let Err(Error::Behind(behind)) = open(context.child("refused"), "s", stored).await else {
            panic!("the store opened behind its op log");
        };
        let database = Storage::open(stored).unwrap();
        let cut = state::cut_back(&context, "s", &database, &behind).await;
        drop(database);
        cut.unwrap();
        let mut store = open(context.child("cut"), "s", stored).await.unwrap();
        assert_eq!(root(&store), left);
        assert_eq!(store.storage().open_to().unwrap(), OpenTo::ReadersOfPacks);
        for height in GROWS..GROWS + 3 {
            store.commit(height, few(height)).await.unwrap();
        }
        assert_eq!(root(&store), whole);
    });
}

async fn spoiled(context: &Ctx, partition: &str, name: &[u8]) {
    let (blob, size) = context.open(partition, name).await.unwrap();
    blob.write_at(size / 2, vec![0xFF; 64], WriteOptions::default())
        .await
        .unwrap();
    blob.sync().await.unwrap();
}

#[test]
fn a_log_that_does_not_read_whole_stays_as_it_is_and_stops_no_block() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        drop(grown(context.child("store"), "s", dir.path(), GROWS).await);
        let prefix = partition_prefix(&commitment_name("s", APP));
        let journal = format!("{prefix}log_data");
        let mut sections = context.scan(&journal).await.unwrap();
        sections.sort();
        spoiled(&context, &journal, &sections[5]).await;

        let mut store = open(context.child("again"), "s", dir.path()).await.unwrap();
        assert!(store.pack().await.unwrap());
        packed(&mut store).await;
        assert_eq!(packs(&context, "s").await, Vec::<Vec<u8>>::new());
        let new_row = |height| Writes {
            programs: BTreeMap::from([(APP.to_owned(), {
                Rows::from([(key(GROWS * NEW_ROWS + height), Some(value(1, height)))])
            })]),
            local: Default::default(),
        };
        for height in GROWS..GROWS + 3 {
            store.commit(height, new_row(height)).await.unwrap();
            assert!(!store.pack().await.unwrap(), "it was packed again");
        }
        let held = root(&store);
        drop(store);
        let store = open(context.child("last"), "s", dir.path()).await.unwrap();
        assert_eq!(root(&store), held);
    });
}

#[test]
fn a_pack_the_disk_changed_is_damage() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut store = grown(context.child("store"), "s", dir.path(), 4).await;
        packed(&mut store).await;
        drop(store);
        let names = packs(&context, "s").await;
        spoiled(&context, &partition("s"), &names[0]).await;
        let store = open(context.child("again"), "s", dir.path()).await.unwrap();
        let read = store.commitment(APP).unwrap().entries().await;
        assert_eq!(state::damage(&read.unwrap_err()), Damage::Found);
    });
}

#[test]
fn a_copy_of_the_files_cut_while_a_pack_was_written_takes_it_whole_at_the_next_cut() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let mut store = grown(context.child("store"), "s", dir.path(), 4).await;
        assert!(store.pack().await.unwrap());
        while packs(&context, "s").await.is_empty() {
            reschedule().await;
        }
        let written = packs(&context, "s").await;
        store.touched();
        packed(&mut store).await;
        let files: Vec<_> = store
            .touched()
            .into_values()
            .flat_map(|touched| match touched {
                Touched::Only(files) => files,
                Touched::Any => panic!("the store was asked before"),
            })
            .collect();
        for name in written {
            let file = Path::new(&partition("s")).join(abi::hex(&name));
            assert!(files.contains(&file), "{file:?} is not among {files:?}");
        }
    });
}
