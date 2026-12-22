//! Keys whose digests share their first eight bytes, which the index in rows keeps in one chain,
//! reach the roots and operations recorded in `tests/golden`, wherever the index lives.
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use sha2::Digest as _;
use std::num::NonZeroU64;

use super::super::{config, served};
use super::*;
use crate::{Source as _, Storage, SyncRequest};

const HEIGHTS: u64 = 300;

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

fn reaches_the_recorded_run(rows: Option<Rows>, reopened_every: u64) {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/colliding.txt");
    let golden = std::fs::read_to_string(path).unwrap();
    let mut golden = golden.lines();
    deterministic::Runner::default().start(|context| async move {
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
        let open = |context, kept| Engine::open(context, config("colliding"), kept);
        let mut engine = open(context.child("first"), None).await.unwrap();
        let mut last = rows.as_ref().map(|rows| engine.keep(rows).unwrap());
        for height in 0..HEIGHTS {
            let past = engine.bounds().end;
            let metadata = height.to_be_bytes().to_vec();
            let planned = engine.plan(writes(&mut dice), metadata).await.unwrap();
            engine = engine.land(planned).await.unwrap();
            engine = engine.settled().await.unwrap();
            let reached;
            (engine, reached) = line(engine, height, past).await;
            assert_eq!(Some(reached.as_str()), golden.next());
            let ahead = height % 7 == 0;
            if let (Some(rows), Some(last), false) = (&rows, &mut last, ahead) {
                let header = engine.header();
                rows.write(engine.take(last.size), header, *last).unwrap();
                *last = header;
            }
            if height % reopened_every == reopened_every - 1 {
                drop(engine);
                let kept = rows.clone().zip(last);
                let context = context.child("again").with_attribute("height", height);
                engine = open(context, kept).await.unwrap();
                assert_eq!(engine.indexed(), rows.is_some());
            }
        }
        assert_eq!(golden.next(), None);
    });
}

#[test]
fn an_index_in_memory_reaches_the_recorded_run() {
    reaches_the_recorded_run(None, HEIGHTS + 1);
}

#[test]
fn an_index_built_again_from_the_log_reaches_the_recorded_run() {
    reaches_the_recorded_run(None, 11);
}

#[test]
fn an_index_in_rows_that_lag_the_log_reaches_the_recorded_run() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    reaches_the_recorded_run(Some(Rows::of(&storage, "colliding")), 5);
}

#[test]
fn a_pruned_index_keeps_every_chunk_its_log_still_holds() {
    let dir = tempfile::tempdir().unwrap();
    let rows = Rows::of(&Storage::open(dir.path()).unwrap(), "pruned");
    deterministic::Runner::default().start(|context| async move {
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
        let open = |context| {
            let mut config = config("pruned");
            config.log.items_per_section = NonZeroU64::new(700).unwrap();
            Engine::open(context, config, None)
        };
        let mut engine = open(context.child("first")).await.unwrap();
        for height in 0..HEIGHTS {
            let metadata = height.to_be_bytes().to_vec();
            let planned = engine.plan(writes(&mut dice), metadata).await.unwrap();
            engine = engine.land(planned).await.unwrap();
        }
        let floor = *engine.floor();
        engine = engine.prune(floor).await.unwrap();
        let start = engine.bounds().start;
        assert!(start > 0 && start / 512 < floor / 512);

        let header = engine.keep(&rows).unwrap();
        let held: Vec<u64> = rows
            .chunks(header)
            .unwrap()
            .iter()
            .map(|(n, _)| *n)
            .collect();
        let whole: Vec<u64> = (start / 512..=(header.size - 1) / 512).collect();
        assert_eq!((header.pruned_chunks, held), (start / 512, whole.clone()));

        drop(engine);
        rows.forget().unwrap();
        let mut built = open(context.child("built")).await.unwrap();
        let header = built.keep(&rows).unwrap();
        let held: Vec<u64> = rows
            .chunks(header)
            .unwrap()
            .iter()
            .map(|(n, _)| *n)
            .collect();
        assert_eq!((header.pruned_chunks, held), (start / 512, whole));
    });
}
