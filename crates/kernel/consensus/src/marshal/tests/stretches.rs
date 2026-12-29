use std::num::NonZeroU64;
use std::time::Duration;

use commonware_consensus::marshal::store::Blocks;
use commonware_cryptography::Digestible as _;
use commonware_runtime::{Clock as _, Runner as _, Storage as _, Supervisor as _, deterministic};
use commonware_storage::archive::{Archive, Identifier, immutable};

use super::super::stores::archive_config;
use super::super::stretches::{Begun, Kept, Stretches};
use super::*;

const PREFIX: &str = "pond-blocks-z";
const STRETCH: NonZeroU64 = NonZeroU64::new(4).unwrap();

type Context = deterministic::Context;
type Kin = Stretches<Context, Arc<Block>>;

fn run(test: impl AsyncFnOnce(Context)) {
    deterministic::Runner::default().start(|context| async move { test(context).await });
}

fn block(height: u64) -> Arc<Block> {
    let before = abi::chain::Tip {
        height: height - 1,
        id: [height as u8; 32],
    };
    Arc::new(Block::next(before, height, Vec::new()))
}

async fn open(context: &Context, label: &'static str, begun: &Begun) -> Kin {
    let kept = Kept {
        prefix: PREFIX.to_owned(),
        pages: page_cache(),
        codec_config: (),
        compression: Some(3),
        stretch: STRETCH,
        begun: begun.clone(),
    };
    Stretches::open(context.child(label), kept).await.unwrap()
}

fn not_begun() -> Begun {
    Begun::default()
}

fn begun() -> Begun {
    let begun = Begun::default();
    begun.begin();
    begun
}

/// The one archive a core from before stretches keeps its blocks in.
async fn before(
    context: &Context,
    label: &'static str,
) -> immutable::Archive<Context, Digest, Arc<Block>> {
    let config = archive_config(PREFIX, page_cache(), (), Some(3));
    let archive = immutable::Archive::init(context.child(label), config).await;
    archive.unwrap()
}

async fn put(mut kept: Kin, heights: impl IntoIterator<Item = u64>) -> Kin {
    for height in heights {
        let block = block(height);
        kept = Blocks::put(kept, block.digest(), &block).await.unwrap();
    }
    Blocks::sync(kept).await.unwrap()
}

async fn prune(kept: Kin, min: u64) -> Kin {
    Blocks::prune(kept, Height::new(min)).await.unwrap()
}

/// Prunes, and has the marshal go on once the files are gone: in a second of the runtime's own clock
/// every task has a thousand turns.
async fn let_go(context: &Context, kept: Kin, min: u64) -> Kin {
    let kept = prune(kept, min).await;
    context.sleep(Duration::from_secs(1)).await;
    Blocks::sync(kept).await.unwrap()
}

/// A store whose blocks all lie in stretches, the archive from before them gone.
async fn in_stretches(context: &Context, heights: impl IntoIterator<Item = u64>) -> Kin {
    let kept = put(open(context, "begun", &begun()).await, heights).await;
    let kept = let_go(context, kept, 0).await;
    assert!(!is_on_disk(context, "").await);
    kept
}

async fn read(kept: &Kin, heights: impl IntoIterator<Item = u64>) -> Vec<u64> {
    let mut read = Vec::new();
    for height in heights {
        let by_height = Blocks::get(kept, Identifier::Index(height)).await.unwrap();
        let digest = block(height).digest();
        let by_digest = Blocks::get(kept, Identifier::Key(&digest)).await.unwrap();
        assert_eq!(by_height, by_digest);
        let (within, _) = Blocks::next_gap(kept, Height::new(height));
        assert_eq!(within.is_some(), by_height.is_some());
        read.extend(by_height.map(|block| block.height));
    }
    read
}

async fn is_on_disk(context: &Context, stretch: &str) -> bool {
    let config = archive_config(&format!("{PREFIX}{stretch}"), page_cache(), (), Some(3));
    let folders = [
        config.metadata_partition,
        config.ordinal_partition,
        config.freezer_key_partition,
        config.freezer_value_partition,
        config.freezer_table_partition,
    ];
    for folder in folders {
        if context.scan(&folder).await.is_ok() {
            return true;
        }
    }
    false
}

#[test]
fn the_archive_from_before_stretches_goes_on_in_place_and_the_core_before_still_reads_it() {
    run(async |context| {
        let mut archive = before(&context, "before").await;
        for height in 1..=6 {
            let block = block(height);
            let put = Archive::put_sync(archive, height, block.digest(), &block);
            archive = put.await.unwrap();
        }
        drop(archive);

        let kept = put(open(&context, "opened", &not_begun()).await, 7..=9).await;
        assert_eq!(read(&kept, 1..=10).await, Vec::from_iter(1..=9));
        kept.close().await.unwrap();

        let archive = before(&context, "gone_back").await;
        assert_eq!(Archive::next_gap(&archive, 1), (Some(9), None));
        drop(archive);
        assert!(!is_on_disk(&context, "-2").await);
    });
}

#[test]
fn a_height_goes_to_its_stretch_once_they_begin_and_one_from_before_stays_where_it_was() {
    run(async |context| {
        let kept = put(open(&context, "before", &not_begun()).await, [1, 2, 4, 5]).await;
        kept.close().await.unwrap();
        let kept = put(open(&context, "begun", &begun()).await, [5, 6, 9, 3, 8]).await;
        for stretch in ["", "-1", "-2"] {
            assert!(is_on_disk(&context, stretch).await, "{stretch}");
        }
        assert!(!is_on_disk(&context, "-0").await);
        assert_eq!(read(&kept, 1..=9).await, [1, 2, 3, 4, 5, 6, 8, 9]);
        let missing = kept.missing_items(Height::new(1), 8);
        assert_eq!(missing, [Height::new(7)]);
        kept.close().await.unwrap();

        let kept = put(open(&context, "again", &not_begun()).await, [7, 12]).await;
        assert!(is_on_disk(&context, "-3").await, "what has begun goes on");
        assert_eq!(read(&kept, 1..=12).await, [1, 2, 3, 4, 5, 6, 7, 8, 9, 12]);
    });
}

#[test]
fn whole_stretches_below_a_height_go_the_oldest_first_and_one_a_call() {
    run(async |context| {
        let kept = put(open(&context, "before", &not_begun()).await, 1..=5).await;
        kept.close().await.unwrap();
        let kept = put(open(&context, "begun", &begun()).await, 6..=13).await;
        let held = kept.held().clone();

        let kept = let_go(&context, kept, 5).await;
        assert_eq!(held.whole_from(13), 1, "the oldest holds 5 itself");
        let kept = let_go(&context, kept, 11).await;
        assert_eq!((held.whole_from(13), held.whole_from(5)), (6, 6));
        assert!(!is_on_disk(&context, "").await);
        let kept = let_go(&context, kept, 11).await;
        assert_eq!(held.whole_from(13), 8);
        let kept = let_go(&context, kept, 11).await;
        assert_eq!(held.whole_from(13), 8, "a stretch that holds 11 stays");
        assert_eq!(read(&kept, 1..=13).await, Vec::from_iter(8..=13));
        kept.close().await.unwrap();

        let kept = open(&context, "again", &begun()).await;
        assert_eq!(read(&kept, 1..=13).await, Vec::from_iter(8..=13));
        assert!(!is_on_disk(&context, "").await);
        assert!(!is_on_disk(&context, "-1").await);
    });
}

#[test]
fn a_store_that_never_began_a_stretch_lets_go_of_nothing() {
    run(async |context| {
        let kept = put(open(&context, "before", &not_begun()).await, 1..=9).await;
        let kept = let_go(&context, kept, 9).await;
        assert_eq!(read(&kept, 1..=9).await, Vec::from_iter(1..=9));
    });
}

#[test]
fn nobody_waits_for_the_files_of_a_stretch_and_the_next_goes_only_once_they_are_gone() {
    run(async |context| {
        let twice = async |kept| prune(prune(kept, 13).await, 13).await;
        let kept = twice(in_stretches(&context, 1..=13).await).await;
        assert_eq!(read(&kept, 1..=13).await, Vec::from_iter(4..=13));
        assert!(is_on_disk(&context, "-0").await);
        kept.close().await.unwrap();

        let kept = open(&context, "stopped_first", &begun()).await;
        assert_eq!(read(&kept, 1..=13).await, Vec::from_iter(1..=13));
        let kept = twice(kept).await;
        assert_eq!(read(&kept, 1..=13).await, Vec::from_iter(4..=13));
        let kept = let_go(&context, kept, 13).await;
        assert!(!is_on_disk(&context, "-0").await);
        assert_eq!(read(&kept, 1..=13).await, Vec::from_iter(4..=13));
        let kept = let_go(&context, kept, 13).await;
        assert_eq!(read(&kept, 1..=13).await, Vec::from_iter(8..=13));
        kept.close().await.unwrap();

        open(&context, "again", &begun()).await;
        for gone in ["-0", "-1"] {
            assert!(!is_on_disk(&context, gone).await, "{gone} is not listed");
        }
    });
}

#[test]
fn a_height_that_comes_back_to_a_stretch_on_its_way_out_waits_until_that_is_gone() {
    run(async |context| {
        let kept = in_stretches(&context, 4..=9).await;
        let kept = put(prune(kept, 8).await, [5]).await;
        assert_eq!(read(&kept, 1..=9).await, [5, 8, 9]);
        let kept = let_go(&context, kept, 0).await;
        assert_eq!(read(&kept, 1..=9).await, [5, 8, 9]);
        kept.close().await.unwrap();
        let kept = open(&context, "again", &begun()).await;
        assert_eq!(read(&kept, 1..=9).await, [5, 8, 9]);
    });
}

#[test]
fn a_stretch_whose_removal_was_cut_off_holds_nothing_and_goes_at_the_next() {
    run(async |context| {
        let kept = in_stretches(&context, 4..=9).await;
        kept.close().await.unwrap();
        let first_to_go = format!("{PREFIX}-1-metadata");
        context.remove(&first_to_go, None).await.unwrap();

        let kept = open(&context, "again", &begun()).await;
        assert_eq!(kept.held().whole_from(9), 8);
        assert_eq!(read(&kept, 1..=9).await, [8, 9]);
        assert!(is_on_disk(&context, "-1").await);
        let kept = let_go(&context, kept, 8).await;
        assert!(!is_on_disk(&context, "-1").await);
        assert_eq!(read(&kept, 1..=9).await, [8, 9]);
    });
}

#[test]
fn a_node_that_skipped_blocks_holds_every_one_only_from_after_the_skip() {
    run(async |context| {
        let kept = put(open(&context, "begun", &begun()).await, [1, 2, 3, 8, 9]).await;
        let held = kept.held();
        assert_eq!(held.whole_from(9), 8);
        assert_eq!(held.whole_from(3), 1);
        assert_eq!(held.whole_from(5), 6, "the tip itself is not held");
    });
}

#[test]
fn stretches_begin_while_the_archives_are_open_and_have_begun_as_they_open_again() {
    run(async |context| {
        let told = not_begun();
        let kept = put(open(&context, "founded", &told).await, 1..=5).await;
        assert!(!is_on_disk(&context, "-1").await, "nobody said so yet");
        told.begin();
        let kept = put(kept, 6..=8).await;
        assert!(is_on_disk(&context, "-1").await);
        let kept = prune(kept, 7).await;
        assert_eq!(read(&kept, 1..=8).await, [6, 7, 8]);
        kept.close().await.unwrap();

        let untold = not_begun();
        open(&context, "again", &untold).await;
        assert!(untold.has());
    });
}
