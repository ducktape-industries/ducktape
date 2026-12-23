//! A commitment's roots, operation bytes, proofs and files are the network's contract, whatever
//! library stores them: a fixed run of writes reaches the values recorded in `golden/`.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use commonware_codec::Encode as _;
use commonware_runtime::{Runner as _, Supervisor as _, tokio};
use sha2::{Digest as _, Sha256};
use state::{Commitment, Location, Slot, Source as _, Storage, Store, SyncRequest, Writes};
use std::num::NonZeroU64;

const APP: &str = "app";
const NAME: &str = "golden";
const HEIGHTS: u64 = 400;
const LEFT: u64 = 180;

struct Dice(u64);

impl Dice {
    fn of(height: u64) -> Dice {
        Dice(height.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15))
    }

    fn below(&mut self, end: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) % end
    }
}

fn name(key: u64) -> Vec<u8> {
    format!("key/{key}").into_bytes()
}

fn writes(height: u64) -> BTreeMap<Vec<u8>, Slot> {
    let emptied = height == 120 || height == 260;
    if emptied {
        return (0..500).map(|key| (name(key), None)).collect();
    }
    let mut dice = Dice::of(height);
    let count = match height % 10 {
        0 => 0,
        8 => dice.below(200),
        9 => 1,
        _ => dice.below(40),
    };
    (0..count)
        .map(|_| {
            let key = name(dice.below(500));
            let deleted = dice.below(4) == 0;
            let len = match dice.below(50) {
                0 => 3000,
                _ => dice.below(64),
            };
            let value = (0..len).map(|_| dice.below(256) as u8).collect();
            (key, (!deleted).then_some(value))
        })
        .collect()
}

fn block(height: u64) -> Writes {
    Writes {
        programs: BTreeMap::from([(APP.to_owned(), writes(height))]),
        local: Default::default(),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn short(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes)[..8])
}

async fn line(
    commitment: &Commitment<tokio::Context>,
    height: u64,
    past: u64,
    writes: &BTreeMap<Vec<u8>, Slot>,
) -> String {
    let serving = commitment.serving();
    let target = serving.target.clone();
    let (floor, size) = (*target.range.start(), *target.range.end());
    let start = commitment.bounds().unwrap().start;
    let mut ops = Vec::new();
    let from = past.max(floor);
    for op in serving.ops(from, NonZeroU64::MAX).await.unwrap() {
        ops.extend_from_slice(&op.encode());
    }
    let mut pinned = Vec::new();
    for node in serving.pinned().await.unwrap() {
        pinned.extend_from_slice(&node);
    }
    let mut row = Vec::new();
    let written = writes
        .iter()
        .find_map(|(key, slot)| Some((key, slot.as_ref()?)));
    if let Some((key, value)) = written {
        let proof = commitment
            .log()
            .op_proof(size, key, value)
            .await
            .unwrap()
            .unwrap();
        row = proof.location.to_be_bytes().to_vec();
        row.extend_from_slice(&proof.proof);
    }
    let mut synced = target.encode().to_vec();
    for request in [
        SyncRequest::Operations {
            size: Location::new(size),
            start: Location::new(floor),
            max_ops: NonZeroU64::new(7).unwrap(),
        },
        SyncRequest::Boundary {
            size: Location::new(size),
            start: Location::new(floor),
        },
    ] {
        synced.extend_from_slice(&request.encode());
        let response = serving.serve(request).await.unwrap();
        synced.extend_from_slice(&response.encode());
    }
    format!(
        "{height} {size} {floor} {start} {} {} {} {} {}\n",
        hex(&commitment.root().unwrap().0),
        short(&ops),
        short(&pinned),
        short(&row),
        short(&synced),
    )
}

fn run(dir: &Path, heights: std::ops::Range<u64>) -> String {
    let runtime = tokio::Config::new().with_storage_directory(dir.join("runtime"));
    tokio::Runner::new(runtime).start(|context| async move {
        let storage = Storage::open(&dir.join("rows")).unwrap();
        let programs = [APP.to_owned()];
        let mut store = Store::open(context.child(NAME), NAME, storage, programs)
            .await
            .unwrap();
        let mut lines = String::new();
        for height in heights {
            let past = store.commitment(APP).unwrap().size().unwrap();
            store.commit(height, block(height)).await.unwrap();
            let commitment = store.commitment(APP).unwrap();
            lines.push_str(&line(commitment, height, past, &writes(height)).await);
        }
        store.close(&[]).await.unwrap();
        lines
    })
}

fn recorded(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name)
}

fn reaches(lines: &str, from: u64) {
    let golden = std::fs::read_to_string(recorded("run.txt")).unwrap();
    let mut golden = golden.lines().skip(from as usize);
    for reached in lines.lines() {
        assert_eq!(Some(reached), golden.next());
    }
    assert_eq!(golden.next(), None);
}

#[test]
fn a_fixed_run_reaches_the_recorded_roots_operations_and_proofs() {
    let dir = tempfile::tempdir().unwrap();
    let mut lines = run(dir.path(), 0..LEFT);
    lines.push_str(&run(dir.path(), LEFT..HEIGHTS));
    reaches(&lines, 0);
}

/// `left.bin` holds each file of the store the run stood at when `LEFT` heights were in, as core
/// wrote it on commonware 2026.9.0.
#[test]
fn a_store_left_by_an_earlier_core_goes_on_to_the_recorded_roots() {
    let dir = tempfile::tempdir().unwrap();
    let left = std::fs::read(recorded("left.bin")).unwrap();
    let left: Vec<(String, Vec<u8>)> = abi::decode(&left).unwrap();
    for (name, bytes) in left {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    reaches(&run(dir.path(), LEFT..HEIGHTS), LEFT);
}
