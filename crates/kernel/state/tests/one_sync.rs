//! A join asks the disk once for each file and each folder, and waits for all of a program's files
//! together. Cut at any step, by a power cut too, it leaves a program it finished whole and takes
//! nothing of one it did not.
use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::Arc;

use ::disk::Damage;
use commonware_cryptography::sha256::Digest;
use commonware_runtime::{Runner as _, Supervisor as _, deterministic, tokio};
use commonware_utils::range::NonEmptyRange;
use state::{
    Commitment, Error, Location, Op, Proof, Rows, Serving, Storage, SyncFailure, SyncTarget,
    commitment_name, copy_of, partition_prefix,
};

#[path = "common/disk.rs"]
mod disk;
#[path = "common/over.rs"]
mod over;

use self::disk::{CUTS, Disk};
use over::Over;

type Ctx = Over<deterministic::Context, Disk>;

const SOURCE: &str = "source";
const JOINED: &str = "joined";

struct Source {
    commitment: Commitment<Ctx>,
    disk: Disk,
    context: deterministic::Context,
    _rows: tempfile::TempDir,
}

fn on(context: &deterministic::Context, disk: &Disk) -> Ctx {
    Over {
        context: context.child("disk"),
        disk: disk.clone(),
    }
}

impl Source {
    async fn new(context: deterministic::Context) -> Source {
        let (disk, dir) = (Disk::default(), tempfile::tempdir().unwrap());
        let rows = Rows::of(&Storage::open(dir.path()).unwrap(), SOURCE);
        let opened = Commitment::reopen(on(&context, &disk), SOURCE, rows).await;
        Source {
            commitment: opened.unwrap().0,
            disk,
            context,
            _rows: dir,
        }
    }

    async fn writes(&mut self, height: u64, keys: std::ops::Range<u32>) {
        let writes = keys.map(|key| {
            let mut value = vec![height as u8; 8];
            value.extend(key.to_be_bytes());
            (key.to_be_bytes().to_vec(), Some(value))
        });
        let writes: BTreeMap<_, _> = writes.collect();
        self.commitment.apply(height, &writes).await.unwrap();
    }

    fn serving(&self) -> Arc<Serving<Ctx>> {
        self.commitment.serving()
    }

    async fn proven(&self, disk: &Disk) -> Result<Commitment<Ctx>, SyncFailure<Error>> {
        let (target, serving) = (self.serving().target.clone(), self.serving());
        Commitment::sync_from(on(&self.context, disk), JOINED, target, serving).await
    }
}

async fn operations_and_proofs_over_the_whole_tree(
    serving: &Serving<Ctx>,
    start: u64,
) -> (Vec<Op>, Vec<Proof>) {
    let end = *serving.target.range.end();
    let operations = serving.ops(start, NonZeroU64::MAX).await.unwrap();
    let mut proofs = Vec::new();
    for at in (start..end).step_by(16) {
        let one = Location::new(at)..Location::new(at + 1);
        proofs.push(serving.prove(Location::new(end), one).await.unwrap());
    }
    (operations, proofs)
}

fn assert_damaged(error: &Error) {
    assert_ne!(state::damage(error), Damage::None, "{error}");
}

#[test]
fn a_join_asks_the_disk_once_for_each_file_and_folder() {
    deterministic::Runner::default().start(|context| async move {
        let mut source = Source::new(context).await;
        source.writes(0, 0..80_000).await;
        let target = source.serving().target.clone();
        let (proven, copied) = (Disk::default(), Disk::default());
        source.disk.laid_onto(&copied, |partition| {
            let kind = partition.strip_prefix(&partition_prefix(SOURCE))?;
            copy_of(&format!("{}{kind}", partition_prefix(JOINED)))
        });

        let by_proof = source.proven(&proven).await.unwrap();
        let on_copied = on(&source.context, &copied);
        let by_copy = Commitment::take_in(on_copied, JOINED, target.clone()).await;
        for (joined, disk) in [(by_proof, proven), (by_copy.unwrap(), copied)] {
            assert_eq!(joined.target().unwrap(), target);
            let (files, syncs) = (disk.files(), disk.syncs());
            assert!(files >= 80, "{files} files");
            assert!(syncs <= files + 48, "{syncs} syncs for {files} files");
        }
    });
}

#[test]
fn a_join_waits_for_no_full_file_until_it_has_all_of_a_program_and_then_for_all_of_them() {
    deterministic::Runner::default().start(|context| async move {
        let mut source = Source::new(context).await;
        source.writes(0, 0..80_000).await;
        let serving = source.serving();
        let target = serving.target.clone();
        let operations = serving
            .ops(*target.range.start(), NonZeroU64::MAX)
            .await
            .unwrap();

        let disk = Disk::default();
        let context = on(&source.context, &disk);
        let receiving = Commitment::receive(context, JOINED, None, target).await;
        let receiving = receiving.unwrap();
        let (files, waits) = (disk.files(), disk.waits());
        let receiving = receiving.append(&operations).await.unwrap();
        let receiving = receiving.sync().await.unwrap();
        assert!(disk.files() >= files + 38, "{} files", disk.files());
        let waits = disk.waits() - waits;
        assert!(waits <= 4, "{waits} waits before all of it was there");
        let under_way = disk.syncs_under_way();
        assert!(under_way >= 32, "{under_way} syncs under way at once");

        let pinned = serving.pinned().await.unwrap();
        let joined = receiving.finish(pinned).await.unwrap();
        assert_eq!(joined.target().unwrap(), serving.target);
        assert_eq!(disk.syncs_under_way(), 0);
    });
}

#[test]
fn a_program_whose_join_was_cut_at_any_step_starts_over_and_a_finished_one_is_whole() {
    deterministic::Runner::default().start(|context| async move {
        let mut source = Source::new(context).await;
        for height in 0..3 {
            source.writes(height, 0..10_000).await;
        }
        let serving = source.serving();
        let (start, end) = (*serving.target.range.start(), *serving.target.range.end());
        assert!(start > 0);
        assert!(end - start > 10_000);
        let whole = operations_and_proofs_over_the_whole_tree(&serving, start).await;

        let uncut = Disk::default();
        drop(source.proven(&uncut).await.unwrap());
        let steps = uncut.steps();
        let spread = (0..48).map(|cut| steps * cut / 48);
        let ending = steps.saturating_sub(64)..steps;
        for (at, cut) in spread.chain(ending).zip(CUTS.into_iter().cycle()) {
            let disk = Disk::default();
            let context = || on(&source.context, &disk);
            disk.stop_at(at);
            let stopped = source.proven(&disk).await;
            assert!(stopped.is_err(), "it finished before step {at}");
            drop(stopped);
            disk.cut(cut);

            match Commitment::open(context(), JOINED).await {
                Ok(unsigned) => assert_eq!(unsigned.size().unwrap(), 1, "{cut:?} at step {at}"),
                Err(error) => assert_damaged(&error),
            }
            let target = serving.target.clone();
            match Commitment::receive(context(), JOINED, None, target).await {
                Ok(anew) => assert_eq!(anew.size(), start, "{cut:?} at step {at}"),
                Err(error) => assert_damaged(&error),
            }
            disk.cut(cut);

            let joined = source.proven(&disk).await.unwrap();
            assert_eq!(joined.target().unwrap(), serving.target);
            drop(joined);
            disk.cut(cut);
            let reopened = Commitment::open(context(), JOINED).await.unwrap();
            assert_eq!(reopened.target().unwrap(), serving.target);
            let is_whole = operations_and_proofs_over_the_whole_tree(&reopened.serving(), start)
                .await
                == whole;
            assert!(is_whole, "{cut:?} at step {at} left another commitment");
        }
    });
}

#[test]
fn a_store_thrown_away_in_part_still_shows_which_program_was_unfinished() {
    let runtime = tempfile::tempdir().unwrap();
    let config = tokio::Config::new().with_storage_directory(runtime.path());
    let name = commitment_name("s", "p");
    let cut_short = name.clone();
    tokio::Runner::new(config.clone()).start(|context| async move {
        let range = NonEmptyRange::new(Location::new(0)..Location::new(9)).unwrap();
        let target = SyncTarget {
            root: Digest([0; 32]),
            range,
        };
        let receiving = Commitment::receive(context, &cut_short, None, target).await;
        assert_eq!(receiving.unwrap().size(), 0);
    });
    let mut partitions = state::commitments(runtime.path(), "s").unwrap();
    assert!(partitions.len() > 2, "{partitions:?}");
    partitions.pop();
    for partition in partitions {
        std::fs::remove_dir_all(runtime.path().join(partition)).unwrap();
        let name = name.clone();
        tokio::Runner::new(config.clone()).start(|context| async move {
            let opened = Commitment::open(context, &name).await;
            assert!(matches!(opened.err(), Some(Error::Cut(_))));
        });
    }
}

#[test]
fn a_store_that_goes_on_in_its_own_files_makes_each_new_one_sure_at_once() {
    deterministic::Runner::default().start(|context| async move {
        let mut source = Source::new(context).await;
        source.writes(0, 0..12_000).await;
        let disk = Disk::default();
        let joined = source.proven(&disk).await.unwrap();
        let (files, unsure_names) = (disk.files(), disk.unsure_names());
        assert!(unsure_names > 0);

        source.writes(1, 12_000..36_000).await;
        let serving = source.serving();
        let mut held = Some(joined.into_files().await.unwrap());
        let context = on(&source.context, &disk);
        let target = serving.target.clone();
        let went = Commitment::sync_over(context, JOINED, &mut held, target, serving).await;
        assert_eq!(went.unwrap().target().unwrap(), source.serving().target);
        assert!(disk.files() > files);
        assert_eq!(disk.unsure_names(), unsure_names);
    });
}
