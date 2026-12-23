//! A store whose database and op logs a disk left at different blocks. The last block is written into
//! the logs again from the store's pending row; anything more is damage at every open until the logs
//! are cut back to the database's block, and never a store that opens at a root of its own.
mod common;

use std::path::Path;

use abi::ProgramRoot;
use common::{BLOCKS, block, programs, storage};
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use disk::Damage;
use state::{Error, Store, Writes};

type Ctx = deterministic::Context;

async fn opened(context: &Ctx, label: &'static str, dir: &Path) -> Result<Store<Ctx>, Error> {
    Store::open(context.child(label), "s", storage(dir), programs()).await
}

async fn built(
    context: &Ctx,
    dir: &Path,
    blocks: std::ops::Range<u64>,
    block: fn(u64) -> Writes,
) -> Vec<ProgramRoot> {
    let mut store = opened(context, "reached", dir).await.unwrap();
    for (_, commitment) in store.commitments() {
        commitment.keep_until_held();
    }
    for height in blocks {
        store.commit(height, block(height)).await.unwrap();
    }
    store.roots().unwrap()
}

async fn reached(context: &Ctx, dir: &Path, blocks: u64) -> Vec<ProgramRoot> {
    built(context, dir, 0..blocks, block).await
}

fn apart(stored: u64, logged: u64) -> (Vec<ProgramRoot>, [Result<Vec<ProgramRoot>, Damage>; 2]) {
    let database = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let (database, elsewhere) = (database.path(), elsewhere.path());
    let roots = deterministic::Runner::default()
        .start(|context| async move { reached(&context, database, stored).await });
    let opens = deterministic::Runner::default().start(|context| async move {
        reached(&context, elsewhere, logged).await;
        let mut opens = [Ok(Vec::new()), Ok(Vec::new())];
        for (open, label) in opens.iter_mut().zip(["first", "second"]) {
            let store = opened(&context, label, database).await;
            *open = store
                .map(|store| store.roots().unwrap())
                .map_err(|error| state::damage(&error));
        }
        opens
    });
    (roots, opens)
}

#[test]
fn op_logs_that_lost_the_last_block_take_it_again_from_the_pending_row() {
    let (roots, opens) = apart(BLOCKS, BLOCKS - 1);
    assert_eq!(opens, [Ok(roots.clone()), Ok(roots)]);
}

#[test]
fn op_logs_that_lost_more_than_the_last_block_are_damaged_at_every_open() {
    let (_, opens) = apart(BLOCKS, BLOCKS - 4);
    assert_eq!(opens, [Err(Damage::Found), Err(Damage::Found)]);
}

#[test]
fn a_database_that_lost_blocks_its_op_logs_hold_is_damaged_at_every_open() {
    let (_, opens) = apart(BLOCKS - 4, BLOCKS);
    assert_eq!(opens, [Err(Damage::Found), Err(Damage::Found)]);
}

struct Cut {
    behind: state::Behind,
    left: Vec<ProgramRoot>,
    opened: Vec<ProgramRoot>,
    redone: Vec<ProgramRoot>,
    whole: Vec<ProgramRoot>,
}

fn cut_back(stored: u64, block: fn(u64) -> Writes) -> Cut {
    let database = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let (database, elsewhere) = (database.path(), elsewhere.path());
    let left = deterministic::Runner::default()
        .start(|context| async move { built(&context, database, 0..stored, block).await });
    deterministic::Runner::default().start(|context| async move {
        let whole = built(&context, elsewhere, 0..BLOCKS, block).await;
        let refused = opened(&context, "refused", database).await;
        let Err(Error::Behind(behind)) = refused else {
            panic!("the store opened behind its op logs");
        };
        let kept = storage(database);
        state::cut_back(&context, "s", &kept, &behind)
            .await
            .unwrap();
        drop(kept);
        let reopened = opened(&context, "reopened", database).await;
        let opened = reopened.unwrap().roots().unwrap();
        let redone = built(&context, database, stored..BLOCKS, block).await;
        Cut {
            behind,
            left,
            opened,
            redone,
            whole,
        }
    })
}

fn sparse(height: u64) -> Writes {
    let mut writes = block(height);
    writes
        .programs
        .retain(|program, _| height.is_multiple_of(3) || program == "program0");
    writes
}

#[test]
fn op_logs_cut_back_open_at_the_databases_root_and_take_the_lost_blocks_again() {
    for block in [block, sparse] {
        let cut = cut_back(BLOCKS - 4, block);
        assert_eq!(
            (cut.behind.at, cut.behind.reached),
            (BLOCKS - 5, BLOCKS - 1)
        );
        assert_eq!(cut.opened, cut.left);
        assert_eq!(cut.redone, cut.whole);
    }
}

const STORED: u64 = BLOCKS - 4;

fn once_apart(height: u64) -> Writes {
    let mut writes = block(height);
    if height == STORED {
        let keys = writes.programs.get_mut("program0").unwrap();
        keys.insert(b"another".to_vec(), Some(vec![7]));
    }
    writes
}

#[test]
fn blocks_that_end_at_another_root_than_the_logs_had_before_the_cut_are_damage_from_there_on() {
    let database = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let (database, elsewhere) = (database.path(), elsewhere.path());
    deterministic::Runner::default()
        .start(|context| async move { reached(&context, database, STORED).await });
    deterministic::Runner::default().start(|context| async move {
        reached(&context, elsewhere, BLOCKS).await;
        let Err(Error::Behind(behind)) = opened(&context, "refused", database).await else {
            panic!("the store opened behind its op logs");
        };
        let kept = storage(database);
        state::cut_back(&context, "s", &kept, &behind)
            .await
            .unwrap();
        drop(kept);
        let last = BLOCKS - 1;
        built(&context, database, STORED..last, once_apart).await;
        let mut store = opened(&context, "again", database).await.unwrap();
        let apart = store.commit(last, once_apart(last)).await.err();
        drop(store);
        let reopened = opened(&context, "after", database).await.err();
        for refused in [apart, reopened] {
            assert!(matches!(refused, Some(Error::Cut(_))), "{refused:?}");
        }
    });
}

async fn pruned_past_the_second_block(context: &Ctx, dir: &Path) {
    let mut store = opened(context, "reached", dir).await.unwrap();
    let mut second = u64::MAX;
    for height in 0.. {
        store.commit(height, block(height)).await.unwrap();
        let bounds = store.commitment("program11").unwrap().bounds().unwrap();
        if height == 1 {
            second = bounds.end;
        }
        if bounds.start >= second {
            return;
        }
    }
}

#[test]
fn a_log_pruned_past_the_databases_block_is_cut_nowhere() {
    let database = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let (database, elsewhere) = (database.path(), elsewhere.path());
    deterministic::Runner::default()
        .start(|context| async move { built(&context, database, 0..2, block).await });
    deterministic::Runner::default().start(|context| async move {
        pruned_past_the_second_block(&context, elsewhere).await;
        let Err(Error::Behind(behind)) = opened(&context, "refused", database).await else {
            panic!("the store opened behind its op logs");
        };
        let cut = state::cut_back(&context, "s", &storage(database), &behind).await;
        assert!(matches!(cut, Err(Error::Cut(_))));
    });
}
