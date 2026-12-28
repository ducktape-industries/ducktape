//! Keys whose digests share their first eight bytes, which the index keeps in one chain, reach the
//! roots and operations recorded in `tests/golden`, however often the index is written or built.
use commonware_runtime::deterministic::{self, FaultConfig};
use commonware_runtime::{Runner as _, Supervisor as _};
use commonware_utils::probability;
use sha2::Digest as _;
use std::num::NonZeroU64;

use super::super::active::prefix;
use super::super::rows::{Chunk, Taken};
use super::super::{Reopened, config, served};
use super::*;
use crate::{Source as _, Storage, SyncRequest};

const HEIGHTS: u64 = 300;
const CUTS: u64 = 16;

struct Dice(u64);

impl Dice {
    fn below(&mut self, end: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) % end
    }
}

fn colliding(key: u64) -> Digest {
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&(key % 40).to_be_bytes());
    bytes[24..].copy_from_slice(&key.to_be_bytes());
    Digest(bytes)
}

fn writes(dice: &mut Dice) -> BTreeMap<Digest, Option<Vec<u8>>> {
    (0..dice.below(30))
        .map(|_| {
            let key = colliding(dice.below(300));
            let deleted = dice.below(3) == 0;
            let value = dice.below(1 << 30).to_be_bytes().to_vec();
            (key, (!deleted).then_some(value))
        })
        .collect()
}

fn chunks(rows: &Rows, header: Header) -> Vec<(u64, Chunk)> {
    let chunks = rows.chunks_from(header.pruned_chunks).unwrap();
    chunks.map(Result::unwrap).collect()
}

async fn line<E: Context>(engine: Engine<E>, height: u64, past: u64) -> (Engine<E>, String) {
    let (engine, serving) = served(engine).await.unwrap();
    let size = serving.size();
    let request = SyncRequest::Operations {
        size: Location::new(size),
        start: Location::new(past),
        max_ops: NonZeroU64::new(size - past).unwrap(),
    };
    let response = serving.serve(request).await.unwrap().encode();
    let root = abi::hex(&engine.root().0);
    let ops = abi::hex(&sha2::Sha256::digest(response)[..8]);
    let line = format!("{height} {size} {} {root} {ops}", *engine.floor());
    (engine, line)
}

fn reaches_the_recorded_run(reopened_every: u64, persists: impl Fn(u64) -> bool, built: bool) {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/colliding.txt");
    let golden = std::fs::read_to_string(path).unwrap();
    let mut golden = golden.lines();
    let dir = tempfile::tempdir().unwrap();
    let rows = Rows::of(&Storage::open(dir.path()).unwrap(), "colliding");
    deterministic::Runner::default().start(|context| async move {
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
        let open = async |context| {
            let mut engine = Engine::open(context, config("colliding")).await.unwrap();
            let header = rows.header().unwrap().filter(|_| !built);
            let reopened = engine.index(rows.clone(), header, None).await.unwrap();
            (engine, reopened)
        };
        let (mut engine, _) = open(context.child("first")).await;
        let mut live = BTreeSet::new();
        for height in 0..HEIGHTS {
            let past = engine.bounds().end;
            let metadata = height.to_be_bytes().to_vec();
            let writes = writes(&mut dice);
            let stood = writes.keys().copied().filter(|key| live.contains(key));
            let stood: Option<BTreeSet<Digest>> = (height % 3 > 0).then(|| stood.collect());
            for (key, value) in &writes {
                match value {
                    Some(_) => live.insert(*key),
                    None => live.remove(key),
                };
            }
            let planned = engine.plan(writes, stood.as_ref(), metadata).await.unwrap();
            engine = engine.land(planned).await.unwrap();
            engine = engine.settled().await.unwrap();
            let reached;
            (engine, reached) = line(engine, height, past).await;
            assert_eq!(Some(reached.as_str()), golden.next());
            if persists(height) {
                engine.persist().unwrap();
            }
            if height % reopened_every == reopened_every - 1 {
                drop(engine);
                let context = context.child("again").with_attribute("height", height);
                let reopened;
                (engine, reopened) = open(context).await;
                assert_eq!(reopened == Reopened::Built, built);
            }
        }
        assert_eq!(golden.next(), None);
    });
}

#[test]
fn an_index_written_at_every_block_reaches_the_recorded_run() {
    reaches_the_recorded_run(HEIGHTS + 1, |_| true, false);
}

#[test]
fn an_index_built_again_from_the_log_reaches_the_recorded_run() {
    reaches_the_recorded_run(11, |_| true, true);
}

#[test]
fn an_index_that_lags_the_log_reaches_the_recorded_run() {
    reaches_the_recorded_run(5, |height| height % 7 != 0, false);
}

async fn block<E: Context>(engine: Engine<E>, dice: &mut Dice, height: u64) -> Engine<E> {
    let metadata = height.to_be_bytes().to_vec();
    let planned = engine.plan(writes(dice), None, metadata).await.unwrap();
    let mut engine = engine.land(planned).await.unwrap().settled().await.unwrap();
    engine.persist().unwrap();
    engine
}

#[test]
fn an_index_opens_and_goes_on_without_the_chunks_no_block_needs() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    deterministic::Runner::default().start(|context| async move {
        let mut dice = [(); 2].map(|()| Dice(0x9E37_79B9_7F4A_7C15));
        let mut engines = Vec::new();
        for (name, dice) in ["never-closed", "opened-again"].into_iter().zip(&mut dice) {
            let context = context.child("first").with_attribute("name", name);
            let mut engine = Engine::open(context, config(name)).await.unwrap();
            let rows = Rows::of(&storage, name);
            engine.index(rows, None, None).await.unwrap();
            for height in 0..HEIGHTS {
                engine = block(engine, dice, height).await;
            }
            engines.push(engine);
        }
        let [mut dice, mut again] = dice;
        let floor = *engines.pop().unwrap().floor();
        let mut whole = engines.pop().unwrap();
        let below = floor / 512;
        assert!(below > 0);

        let rows = Rows::of(&storage, "opened-again");
        let mut change = Change::default();
        rows.stage(&mut change, Taken::default(), 0..below);
        rows.write(change).unwrap();
        let header = rows.header().unwrap();
        let context = context.child("again");
        let mut engine = Engine::open(context, config("opened-again")).await.unwrap();
        let reopened = engine.index(rows, header, None).await.unwrap();
        assert_eq!(reopened, Reopened::Persisted);
        for height in HEIGHTS..2 * HEIGHTS {
            whole = block(whole, &mut dice, height).await;
            engine = block(engine, &mut again, height).await;
            assert_eq!(engine.root(), whole.root());
        }
    });
}

#[test]
fn a_pruned_index_keeps_every_chunk_its_log_still_holds() {
    let dir = tempfile::tempdir().unwrap();
    let rows = Rows::of(&Storage::open(dir.path()).unwrap(), "pruned");
    deterministic::Runner::default().start(|context| async move {
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
        let open = |context| {
            let mut config = config("pruned");
            config.log.journal.items_per_section = NonZeroU64::new(700).unwrap();
            Engine::open(context, config)
        };
        let mut engine = open(context.child("first")).await.unwrap();
        engine.index(rows.clone(), None, None).await.unwrap();
        for height in 0..HEIGHTS {
            let metadata = height.to_be_bytes().to_vec();
            let planned = engine
                .plan(writes(&mut dice), None, metadata)
                .await
                .unwrap();
            engine = engine.land(planned).await.unwrap();
        }
        let floor = *engine.floor();
        engine = engine.prune(floor).await.unwrap();
        let start = engine.bounds().start;
        assert!(start > 0 && start / 512 < floor / 512);

        engine.persist().unwrap();
        let held = || {
            let header = rows.header().unwrap().unwrap();
            let held: Vec<u64> = chunks(&rows, header).iter().map(|(n, _)| *n).collect();
            (header, held)
        };
        let (header, chunks) = held();
        let whole: Vec<u64> = (start / 512..=(header.size - 1) / 512).collect();
        assert_eq!((header.pruned_chunks, chunks), (start / 512, whole.clone()));

        drop(engine);
        rows.forget().unwrap();
        let mut built = open(context.child("built")).await.unwrap();
        built.index(rows.clone(), None, None).await.unwrap();
        let (header, chunks) = held();
        assert_eq!((header.pruned_chunks, chunks), (start / 512, whole));
    });
}

fn apart(key: u64) -> Digest {
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&key.to_be_bytes());
    Digest(bytes)
}

#[test]
fn an_index_cut_between_two_steps_names_no_size_and_the_next_is_the_one_never_cut() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    deterministic::Runner::default().start(|context| async move {
        let open = |context| Engine::open(context, config("cut"));
        let held = |rows: &Rows| {
            let header = rows.header().unwrap().unwrap();
            let keys: Vec<u64> = (0..HEIGHTS * 4).map(|key| prefix(&apart(key))).collect();
            let chains = rows.chains(&keys).unwrap();
            (header, chunks(rows, header), chains)
        };
        let mut engine = open(context.child("source")).await.unwrap();
        let rows = Rows::of(&storage, "source");
        engine.index(rows, None, None).await.unwrap();
        for height in 0..HEIGHTS {
            let large = vec![height as u8; 4096];
            let keys = height * 4..(height + 1) * 4;
            let mut writes: BTreeMap<_, _> =
                keys.map(|key| (apart(key), Some(large.clone()))).collect();
            if height > 0 {
                writes.insert(apart(height * 4 - 1), None);
            }
            let metadata = height.to_be_bytes().to_vec();
            let planned = engine.plan(writes, None, metadata).await.unwrap();
            engine = engine.land(planned).await.unwrap();
            engine = engine.settled().await.unwrap();
        }
        drop(engine);
        let whole = Rows::of(&storage, "whole");
        let mut engine = open(context.child("whole")).await.unwrap();
        engine.index(whole.clone(), None, None).await.unwrap();
        drop(engine);
        let whole = held(&whole);

        let faults = context.storage_fault_config();
        let mut between_steps = 0;
        for cut in 0..CUTS {
            let rows = Rows::of(&storage, &format!("cut {cut}"));
            let cutting = context.child("cut").with_attribute("cut", cut);
            let mut engine = open(cutting).await.unwrap();
            *faults.write() = FaultConfig::default().read(probability!(0.2));
            let built = engine.index(rows.clone(), None, None).await.is_ok();
            *faults.write() = FaultConfig::default();
            drop(engine);
            let header = rows.header().unwrap();
            assert_eq!(header.is_some(), built);
            let begun = !chunks(&rows, whole.0).is_empty();
            between_steps += usize::from(begun && !built);

            let again = context.child("again").with_attribute("cut", cut);
            let mut engine = open(again).await.unwrap();
            let reopened = engine.index(rows.clone(), header, None).await.unwrap();
            assert_eq!(reopened == Reopened::Persisted, built);
            assert_eq!(held(&rows), whole);
        }
        assert!(between_steps > 0);
    });
}
