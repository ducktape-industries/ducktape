use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, mpsc};

use abi::{BlobId, HashKind};

use super::retention::Names;
use super::rows::Writer;
use super::{
    Blobs, Named, SEGMENTS, SWEEP_PAGE, Sizes, Stage, Told, on_disk, on_landing, segments,
};
use crate::{frame, id_of};

pub(super) fn names(ids: &[BlobId]) -> Names {
    let named: BTreeSet<BlobId> = ids.iter().copied().collect();
    Arc::new(move |asked: &[BlobId]| {
        Ok(asked
            .iter()
            .copied()
            .filter(|id| named.contains(id))
            .collect())
    })
}

pub(super) fn put(blobs: &Blobs, body: &[u8]) -> BlobId {
    let framed = frame("part", body).unwrap();
    let id = id_of(HashKind::Sha256, &framed).unwrap();
    blobs.write(&id, &framed).unwrap();
    id
}

fn framed_of(body: &[u8]) -> (BlobId, Vec<u8>) {
    let framed = frame("part", body).unwrap();
    (id_of(HashKind::Sha256, &framed).unwrap(), framed)
}

fn opened() -> (tempfile::TempDir, Blobs) {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::open(dir.path()).unwrap();
    (dir, blobs)
}

#[test]
fn a_sweep_takes_a_page_at_a_time_until_no_mark_is_left() {
    let (_dir, blobs) = opened();
    let ids: Vec<BlobId> = (0..=SWEEP_PAGE)
        .map(|n| put(&blobs, &n.to_be_bytes()))
        .collect();
    let (last, first) = ids.split_last().unwrap();
    let kept = |ids: &[BlobId]| ids.iter().filter(|id| blobs.has(id).unwrap()).count();
    blobs.retention().keep(first, 1).unwrap();
    blobs.retention().keep(&[*last], 2).unwrap();
    assert!(!blobs.sweep().unwrap(), "no state was committed to read");
    assert_eq!(kept(&ids), ids.len());
    blobs.retention().committed(2, names(&[]));
    assert!(blobs.sweep().unwrap(), "a full page may leave more");
    assert_eq!((kept(first), kept(&[*last])), (0, 1));
    assert!(!blobs.sweep().unwrap());
    assert_eq!(kept(&ids), 0);
}

#[test]
fn a_blob_the_committed_state_names_loses_its_mark_and_keeps_its_bytes() {
    let (_dir, blobs) = opened();
    let id = put(&blobs, b"named again");
    blobs.retention().keep(&[id], 1).unwrap();
    blobs.retention().committed(4, names(&[id]));
    blobs.sweep().unwrap();
    assert!(blobs.has(&id).unwrap());
    assert!(!blobs.retention().kept(&id).unwrap());
}

#[test]
fn a_block_takes_back_a_blob_the_sweep_claimed_and_goes_on_before_the_page_does() {
    let (_dir, blobs) = opened();
    let id = put(&blobs, b"named as it leaves");
    let other = put(&blobs, b"in the same page");
    blobs.retention().keep(&[id, other], 1).unwrap();
    blobs.retention().committed(1, names(&[]));
    let gate = blobs.gate_sweeps();
    let sweeping = std::thread::spawn({
        let blobs = blobs.clone();
        move || blobs.sweep().unwrap()
    });
    gate.reached();
    blobs.retention().naming(BTreeSet::from([id]));
    drop(gate);
    sweeping.join().unwrap();
    assert!(blobs.has(&id).unwrap(), "the block took it back");
    assert!(!blobs.has(&other).unwrap(), "the page went on without it");
    blobs.retention().committed(2, names(&[id]));
    blobs.sweep().unwrap();
    assert!(blobs.has(&id).unwrap());
    assert!(!blobs.retention().kept(&id).unwrap());
}

#[test]
fn a_state_about_to_be_replaced_takes_back_a_whole_page_the_sweep_claimed() {
    let (_dir, blobs) = opened();
    let ids: Vec<BlobId> = (0..SWEEP_PAGE)
        .map(|n| put(&blobs, &n.to_be_bytes()))
        .collect();
    blobs.retention().keep(&ids, 1).unwrap();
    blobs.retention().committed(1, names(&[]));
    let gate = blobs.gate_sweeps();
    let sweeping = std::thread::spawn({
        let blobs = blobs.clone();
        move || blobs.sweep().unwrap()
    });
    gate.reached();
    blobs.retention().uncommitted();
    drop(gate);
    sweeping.join().unwrap();
    assert!(ids.iter().all(|id| blobs.has(id).unwrap()));
    blobs.retention().committed(2, names(&[]));
    blobs.sweep().unwrap();
    assert!(!ids.iter().any(|id| blobs.has(id).unwrap()));
}

#[test]
fn a_blob_that_comes_after_the_block_that_released_it_goes_with_the_next_sweep() {
    let (_dir, blobs) = opened();
    blobs.retention().committed(4, names(&[]));
    let late = framed_of(b"released before it came");
    assert_eq!(
        blobs
            .land(vec![late.clone()], Named::Before, || {})
            .unwrap(),
        [late.0]
    );
    assert!(blobs.has(&late.0).unwrap());
    blobs.sweep().unwrap();
    assert!(!blobs.has(&late.0).unwrap());
}

#[test]
fn a_blob_that_comes_while_no_state_is_committed_stays_where_the_next_one_names_it() {
    let (_dir, blobs) = opened();
    let (named, unnamed) = (framed_of(b"named"), framed_of(b"unnamed"));
    let ids = [named.0, unnamed.0];
    let landed = blobs
        .land(vec![named, unnamed], Named::Before, || {})
        .unwrap();
    assert_eq!(landed, ids);
    blobs.retention().committed(9, names(&ids[..1]));
    blobs.sweep().unwrap();
    assert!(blobs.has(&ids[0]).unwrap());
    assert!(!blobs.has(&ids[1]).unwrap());
}

#[test]
fn blobs_landed_for_a_block_to_come_are_left_to_it() {
    let (_dir, blobs) = opened();
    blobs.retention().committed(4, names(&[]));
    let early = framed_of(b"the next block puts it");
    let id = early.0;
    blobs.land(vec![early], Named::Next, || {}).unwrap();
    blobs.sweep().unwrap();
    assert!(blobs.has(&id).unwrap());
}

#[test]
fn a_page_lands_with_one_sync_of_its_segment_and_one_write_of_the_index() {
    let (dir, blobs) = opened();
    put(&blobs, b"the first blob makes the segment");
    let page: Vec<(BlobId, Vec<u8>)> = (0..100u32).map(|n| framed_of(&n.to_be_bytes())).collect();
    let disk = Rc::new(RefCell::new(Vec::new()));
    on_disk({
        let disk = disk.clone();
        move |file| disk.borrow_mut().push(file.is_some())
    });
    let landed = blobs.land(page.clone(), Named::Next, || {}).unwrap();
    assert_eq!(landed.len(), page.len());
    assert_eq!(*disk.borrow(), [true, false]);
    assert!(
        blobs
            .land(page.clone(), Named::Next, || {})
            .unwrap()
            .is_empty()
    );
    drop(blobs);
    let blobs = Blobs::open(dir.path()).unwrap();
    for (id, framed) in page {
        assert_eq!(blobs.framed(&id).unwrap(), Some(framed));
    }
}

#[test]
fn every_blob_of_a_page_is_read_before_the_disk_is_asked_to_keep_one() {
    let (_dir, blobs) = opened();
    put(&blobs, b"the first blob makes the segment");
    let page: Vec<(BlobId, Vec<u8>)> = (0..3u32).map(|n| framed_of(&n.to_be_bytes())).collect();
    let steps = Rc::new(RefCell::new(Vec::new()));
    on_disk({
        let steps = steps.clone();
        move |file| {
            let step = file.map_or("indexed", |_| "synced");
            steps.borrow_mut().push(step);
        }
    });
    let readable = || {
        for (id, framed) in &page {
            assert_eq!(blobs.framed(id).unwrap().as_ref(), Some(framed));
        }
        steps.borrow_mut().push("readable");
    };
    blobs.land(page.clone(), Named::Next, readable).unwrap();
    assert_eq!(*steps.borrow(), ["readable", "synced", "indexed"]);
}

#[test]
fn a_page_with_a_blob_whose_bytes_are_not_its_own_keeps_nothing() {
    let (_dir, blobs) = opened();
    let (sound, (id, _)) = (framed_of(b"sound"), framed_of(b"asked for"));
    let page = vec![sound.clone(), (id, sound.1.clone())];
    assert!(blobs.land(page, Named::Next, || {}).is_err());
    assert!(!blobs.has(&sound.0).unwrap());
    assert!(!blobs.has(&id).unwrap());
}

#[test]
fn a_blob_a_block_is_naming_is_not_claimed_until_the_sweep_reads_that_blocks_state() {
    let (_dir, blobs) = opened();
    let id = put(&blobs, b"named between two states");
    blobs.retention().keep(&[id], 1).unwrap();
    blobs.retention().committed(1, names(&[]));
    blobs.retention().naming(BTreeSet::from([id]));
    blobs.sweep().unwrap();
    assert!(
        blobs.has(&id).unwrap(),
        "the state at 1 does not name it, and the block at 2 does"
    );
    blobs.retention().committed(2, names(&[id]));
    blobs.sweep().unwrap();
    assert!(blobs.has(&id).unwrap());
    assert!(!blobs.retention().kept(&id).unwrap());
}

#[test]
fn a_mark_left_while_the_sweep_has_an_older_one_outlives_it() {
    let (_dir, blobs) = opened();
    let id = put(&blobs, b"released twice");
    blobs.retention().keep(&[id], 1).unwrap();
    blobs.retention().committed(5, names(&[id]));
    let gate = blobs.gate_sweeps();
    let sweeping = std::thread::spawn({
        let blobs = blobs.clone();
        move || blobs.sweep().unwrap()
    });
    gate.reached();
    blobs.retention().keep(&[id], 6).unwrap();
    drop(gate);
    sweeping.join().unwrap();
    assert!(blobs.has(&id).unwrap(), "the state at 5 names it");
    assert!(blobs.retention().kept(&id).unwrap());
    blobs.retention().committed(6, names(&[]));
    blobs.sweep().unwrap();
    assert!(!blobs.has(&id).unwrap());
}

#[test]
fn a_mark_past_the_state_the_sweep_reads_waits_for_the_state_that_left_it() {
    let (_dir, blobs) = opened();
    let id = put(&blobs, b"released at 7");
    blobs.retention().keep(&[id], 7).unwrap();
    blobs.retention().committed(6, names(&[id]));
    blobs.sweep().unwrap();
    assert!(blobs.retention().kept(&id).unwrap());
    blobs.retention().committed(7, names(&[]));
    blobs.sweep().unwrap();
    assert!(!blobs.has(&id).unwrap());
}

#[test]
fn a_hold_keeps_what_the_sweep_claimed_and_has_not_come_to() {
    let (_dir, blobs) = opened();
    let leaving = put(&blobs, b"leaving");
    let later = put(&blobs, b"later");
    blobs.retention().keep(&[leaving], 3).unwrap();
    blobs.retention().committed(3, names(&[]));
    let gate = blobs.gate_sweeps();
    let sweeping = std::thread::spawn({
        let blobs = blobs.clone();
        move || blobs.sweep().unwrap()
    });
    gate.reached();
    blobs.retention().hold_until(1, 100).unwrap();
    drop(gate);
    sweeping.join().unwrap();
    assert!(blobs.has(&leaving).unwrap());
    blobs.retention().keep(&[later], 4).unwrap();
    blobs.retention().committed(4, names(&[]));
    blobs.sweep().unwrap();
    assert!(blobs.has(&leaving).unwrap() && blobs.has(&later).unwrap());
}

#[test]
fn a_large_blobs_folder_is_synced_before_its_mark_goes() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
    let id = put(&blobs, &[7; 9000]);
    blobs.retention().keep(&[id], 1).unwrap();
    blobs.retention().committed(1, names(&[]));
    let synced = Rc::new(Cell::new(0));
    on_disk({
        let (blobs, synced) = (blobs.clone(), synced.clone());
        move |file| {
            let folder = file.is_some_and(|file| file.metadata().unwrap().is_dir());
            if folder {
                assert!(blobs.retention().kept(&id).unwrap());
                assert!(!blobs.has(&id).unwrap());
                synced.set(synced.get() + 1);
            }
        }
    });
    blobs.sweep().unwrap();
    assert_eq!(synced.get(), 1);
    assert!(!blobs.retention().kept(&id).unwrap());
}

#[test]
fn no_sweep_reads_a_state_that_is_about_to_be_replaced() {
    let (_dir, blobs) = opened();
    let id = put(&blobs, b"named by the state that replaces this one");
    blobs.retention().keep(&[id], 1).unwrap();
    blobs.retention().committed(1, names(&[]));
    blobs.retention().uncommitted();
    blobs.sweep().unwrap();
    assert!(blobs.has(&id).unwrap());
}

/// Blocks that each release one blob while `held` says who holds what before each, and the sweep after
/// it. The released blobs, by the block that released them.
fn blocks(blobs: &Blobs, count: u64, held: impl Fn(u64)) -> Vec<BlobId> {
    let released = (1..=count).map(|height| {
        held(height);
        let id = put(blobs, &bytes(height));
        blobs.retention().keep(&[id], height).unwrap();
        blobs.retention().committed(height, names(&[]));
        while blobs.sweep().unwrap() {}
        id
    });
    released.collect()
}

fn still(blobs: &Blobs, released: &[BlobId]) -> Vec<usize> {
    let kept = |id: &BlobId| blobs.has(id).unwrap();
    (0..released.len())
        .filter(|at| kept(&released[*at]))
        .collect()
}

/// The room `count` of the blobs that `blocks` releases take.
fn room_of(count: u64) -> u64 {
    let (_dir, blobs) = opened();
    let ids: Vec<BlobId> = (1..=count).map(|n| put(&blobs, &bytes(n))).collect();
    ids.iter().map(|id| blobs.weighs(id).unwrap()).sum()
}

#[test]
fn a_hold_from_the_first_block_renewed_for_ever_keeps_no_more_than_the_disk_has_room_for() {
    let (_dir, blobs) = opened();
    let retention = blobs.retention();
    blobs.give_room(room_of(10));
    let released = blocks(&blobs, 60, |height| {
        retention.hold_until(0, height + 256).unwrap();
    });
    let newest: Vec<usize> = (49..60).collect();
    assert_eq!(
        still(&blobs, &released),
        newest,
        "ten that fit, and what the newest block released"
    );
    assert_eq!(retention.hold_until(0, 400).unwrap(), 49);
}

#[test]
fn any_number_of_holds_keeps_no_more_than_one_does() {
    let (_dir, blobs) = opened();
    let retention = blobs.retention();
    blobs.give_room(room_of(10));
    let _of_this_process: Vec<_> = (0..20).map(|from| blobs.hold(from, u64::MAX)).collect();
    let released = blocks(&blobs, 60, |height| {
        for from in 0..height {
            retention.hold_until(from, height + 256).unwrap();
        }
    });
    assert_eq!(still(&blobs, &released).len(), 11);
}

#[test]
fn a_hold_near_the_newest_block_keeps_its_own_beside_one_that_stands_at_the_first() {
    let (_dir, blobs) = opened();
    let retention = blobs.retention();
    blobs.give_room(room_of(10));
    let released = blocks(&blobs, 60, |height| {
        retention.hold_until(0, height + 256).unwrap();
        let near = height.saturating_sub(5);
        assert_eq!(retention.hold_until(near, height + 256).unwrap(), near);
    });
    assert!(still(&blobs, &released[55..]).len() == 5);
}

#[test]
fn a_hold_the_disk_has_room_for_keeps_everything_released_past_it() {
    let (_dir, blobs) = opened();
    let retention = blobs.retention();
    blobs.give_room(room_of(60));
    let released = blocks(&blobs, 60, |height| {
        assert_eq!(retention.hold_until(20, height + 256).unwrap(), 20);
    });
    assert_eq!(still(&blobs, &released), (20..60).collect::<Vec<_>>());
}

#[test]
fn no_room_at_all_takes_nothing_the_state_names() {
    let (_dir, blobs) = opened();
    let id = put(&blobs, b"named again");
    let _held = blobs.hold(0, u64::MAX);
    blobs.give_room(0);
    blobs.retention().keep(&[id], 1).unwrap();
    blobs.retention().committed(4, names(&[id]));
    while blobs.sweep().unwrap() {}
    assert!(blobs.has(&id).unwrap());
    assert!(!blobs.retention().kept(&id).unwrap());
}

const SMALL: Sizes = Sizes {
    segment: 4096,
    frame: 512,
};

pub(super) fn bytes(seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut bytes = Vec::new();
    while bytes.len() < 300 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        bytes.extend(state.to_le_bytes());
    }
    bytes
}

/// Many segments, four of every five blobs in them released; the kept ones by their seed.
fn released(dir: &Path, sizes: Sizes, count: u64) -> (Blobs, Vec<(BlobId, u64)>) {
    let blobs = Blobs::sized(dir, sizes).unwrap();
    let mut stage = Stage::default();
    let ids: Vec<(BlobId, u64)> = (0..count)
        .map(|seed| {
            let id = stage.put(HashKind::Sha256, "part", &bytes(seed));
            (id.unwrap(), seed)
        })
        .collect();
    blobs.promote(stage).unwrap();
    let (kept, released): (Vec<_>, Vec<_>) = ids
        .into_iter()
        .partition(|(_, seed)| seed.is_multiple_of(5));
    let released: Vec<BlobId> = released.into_iter().map(|(id, _)| id).collect();
    let named: Vec<BlobId> = kept.iter().map(|(id, _)| *id).collect();
    blobs.retention().keep(&released, 1).unwrap();
    blobs.retention().committed(1, names(&named));
    (blobs, kept)
}

/// Rounds as the store's thread runs them, until one retires nothing; how many segments went.
fn rounds(blobs: &Blobs) -> u64 {
    let mut retired = 0;
    loop {
        let more = blobs.sweep().unwrap();
        let round = blobs.tidy().unwrap().retired;
        retired += round;
        if !more && round == 0 {
            return retired;
        }
    }
}

fn all_read(blobs: &Blobs, kept: &[(BlobId, u64)]) {
    for (id, seed) in kept {
        let read = blobs.get(id).unwrap().map(|blob| blob.body);
        assert_eq!(read, Some(bytes(*seed)), "blob {seed}");
    }
    let indexed = blobs.log().indexed();
    assert!(
        indexed.disagreements.is_empty(),
        "{:?}",
        indexed.disagreements
    );
}

#[test]
fn the_sweep_holds_no_lock_a_block_takes_while_it_writes_to_the_disk() {
    let dir = tempfile::tempdir().unwrap();
    let (blobs, kept) = released(dir.path(), SMALL, 120);
    let (synced, written) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
    on_disk({
        let (blobs, synced, written) = (blobs.clone(), synced.clone(), written.clone());
        move |file| {
            let count = match file {
                Some(_) => &synced,
                None => &written,
            };
            count.set(count.get() + 1);
            assert!(blobs.shared.log.try_write().is_ok(), "the log is held");
            assert!(blobs.shared.turn.try_lock().is_ok(), "its turn is held");
            assert!(blobs.retention().unlocked(), "the marks are held");
        }
    });
    assert!(rounds(&blobs) > 1, "the rounds drain segments");
    assert!(synced.get() > 0, "the rounds sync segments");
    assert!(written.get() > 0, "the rounds write the index");
    all_read(&blobs, &kept);
}

#[test]
fn a_lookup_goes_on_beside_another_and_a_block_goes_before_the_next_one() {
    let (_dir, blobs) = opened();
    let id = put(&blobs, b"looked up by many");
    let other = blobs.reading();
    assert!(blobs.get(&id).unwrap().is_some());
    let (done, order) = mpsc::channel();
    std::thread::scope(|scope| {
        let (block, blobs) = (done.clone(), &blobs);
        scope.spawn(move || {
            let log = blobs.log();
            block.send("block").unwrap();
            drop(log);
        });
        while blobs.shared.turn.try_lock().is_ok() {
            std::thread::yield_now();
        }
        scope.spawn(move || {
            let log = blobs.reading();
            done.send("lookup").unwrap();
            drop(log);
        });
        drop(other);
    });
    assert_eq!(order.iter().collect::<Vec<_>>(), ["block", "lookup"]);
}

#[test]
fn a_lookup_beside_the_sweep_finds_a_blob_whole_or_gone() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
    let bodies: Vec<Vec<u8>> = (0..3 * SWEEP_PAGE as u64)
        .map(|seed| match seed % 50 {
            0 => bytes(seed).repeat(40),
            _ => bytes(seed),
        })
        .collect();
    let mut stage = Stage::default();
    let ids: Vec<BlobId> = bodies
        .iter()
        .map(|body| stage.put(HashKind::Sha256, "part", body).unwrap())
        .collect();
    blobs.promote(stage).unwrap();
    blobs.retention().keep(&ids, 1).unwrap();
    blobs.retention().committed(1, names(&[]));
    let sweeping = std::thread::spawn({
        let blobs = blobs.clone();
        move || {
            while blobs.sweep().unwrap() {
                blobs.tidy().unwrap();
            }
        }
    });
    loop {
        let swept = sweeping.is_finished();
        let mut held = 0;
        for (id, body) in ids.iter().zip(&bodies) {
            if let Some(blob) = blobs.get(id).unwrap() {
                assert_eq!(&blob.body, body);
                held += 1;
            }
        }
        if swept {
            assert_eq!(held, 0);
            break;
        }
    }
    sweeping.join().unwrap();
}

#[test]
fn a_block_lands_while_the_sweep_writes_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let roomy = Sizes {
        segment: 64 << 10,
        frame: 512,
    };
    let (blobs, kept) = released(dir.path(), roomy, 800);
    let (reached, at_the_write) = mpsc::sync_channel(0);
    let (go, going) = mpsc::sync_channel::<()>(0);
    let sweeping = std::thread::spawn({
        let blobs = blobs.clone();
        move || {
            let mut once = Some(());
            on_disk(move |file| {
                let first = file.is_none() && once.take().is_some();
                if first {
                    reached.send(()).unwrap();
                    going.recv().unwrap();
                }
            });
            rounds(&blobs)
        }
    });
    at_the_write.recv().unwrap();
    let mut stage = Stage::default();
    let fresh = stage.put(HashKind::Sha256, "part", &bytes(1000)).unwrap();
    blobs.promote(stage).unwrap();
    blobs.retention().keep(&[fresh], 9).unwrap();
    assert!(blobs.has(&fresh).unwrap());
    go.send(()).unwrap();
    assert!(sweeping.join().unwrap() > 1);
    drop(blobs);
    let blobs = Blobs::sized(dir.path(), roomy).unwrap();
    let read = blobs.get(&fresh).unwrap().map(|blob| blob.body);
    assert_eq!(read, Some(bytes(1000)), "the sweep wrote the block's rows");
    assert!(blobs.retention().kept(&fresh).unwrap());
    all_read(&blobs, &kept);
}

#[cfg(unix)]
#[test]
fn a_blob_a_block_names_and_the_store_lacks_stays_listed_after_a_stop_in_the_sweeps_write() {
    use std::os::unix::fs::MetadataExt as _;

    let dir = tempfile::tempdir().unwrap();
    let roomy = Sizes {
        segment: 64 << 10,
        frame: 512,
    };
    let (blobs, _) = released(dir.path(), roomy, 800);
    blobs.list_lacked(blobs.listing(), &[]).unwrap();
    let (reached, at_the_write) = mpsc::sync_channel(0);
    let (go, going) = mpsc::sync_channel::<()>(0);
    let sweeping = std::thread::spawn({
        let blobs = blobs.clone();
        move || {
            let mut once = Some(());
            on_disk(move |file| {
                let first = file.is_none() && once.take().is_some();
                if first {
                    reached.send(()).unwrap();
                    going.recv().unwrap();
                }
            });
            rounds(&blobs)
        }
    });
    at_the_write.recv().unwrap();
    let framed = frame("part", &bytes(1000)).unwrap();
    let lacked = id_of(HashKind::Sha256, &framed).unwrap();
    blobs.renamed(&[lacked], &[], &Told::new()).unwrap();
    let mut synced = HashMap::new();
    for segment in fs::read_dir(dir.path().join(SEGMENTS)).unwrap() {
        let segment = segment.unwrap().metadata().unwrap();
        synced.insert(segment.ino(), segment.len());
    }
    let left = stopped(dir.path(), &synced);
    go.send(()).unwrap();
    sweeping.join().unwrap();
    let blobs = Blobs::sized(left.path(), roomy).unwrap();
    let listed = blobs.lacked_among(blobs.listing(), None, u64::MAX);
    assert_eq!(listed.unwrap().unwrap().ids, [lacked]);
}

#[cfg(unix)]
#[test]
fn a_blob_left_off_the_list_as_held_is_held_after_a_stop_whoever_was_still_to_sync_it() {
    use std::os::unix::fs::MetadataExt as _;

    type Step = fn(&Blobs, BlobId);
    let nothing: Step = |_, _| {};
    let listed_empty: Step = |blobs, _| blobs.list_lacked(blobs.listing(), &[]).unwrap();
    let listed_as_lacked: Step = |blobs, id| blobs.list_lacked(blobs.listing(), &[id]).unwrap();
    let a_block_names_it: Step = |blobs, id| blobs.renamed(&[id], &[], &Told::new()).unwrap();
    let a_page_takes_it_off: Step = |blobs, _| {
        let page = blobs.lacked_among(blobs.listing(), None, u64::MAX);
        assert!(page.unwrap().unwrap().ids.is_empty());
    };
    let cases = [
        ("a block names it", listed_empty, a_block_names_it),
        ("a page takes it off", listed_as_lacked, a_page_takes_it_off),
        ("the first listing passes it over", nothing, listed_empty),
    ];
    for (case, before, passes_it_over) in cases {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let framed = frame("part", &bytes(1)).unwrap();
        let id = id_of(HashKind::Sha256, &framed).unwrap();
        before(&blobs, id);
        let length = |metadata: fs::Metadata| (metadata.ino(), metadata.len());
        let segments = fs::read_dir(dir.path().join(SEGMENTS)).unwrap();
        let synced: HashMap<u64, u64> = segments
            .map(|entry| length(entry.unwrap().metadata().unwrap()))
            .collect();
        let synced = Rc::new(RefCell::new(synced));
        let record = segments::record(id, &framed, SMALL.frame).unwrap();
        blobs.log().log(&record).unwrap();
        on_disk({
            let synced = synced.clone();
            move |file| {
                let file = file.map(|file| length(file.metadata().unwrap()));
                synced.borrow_mut().extend(file);
            }
        });
        passes_it_over(&blobs, id);
        on_disk(|_| {});
        let left = stopped(dir.path(), &synced.borrow());
        let blobs = Blobs::sized(left.path(), SMALL).unwrap();
        let listed = blobs.lacked_among(blobs.listing(), None, u64::MAX);
        assert!(listed.unwrap().unwrap().ids.is_empty(), "{case}");
        assert!(blobs.has(&id).unwrap(), "{case}: it is lost and unlisted");
    }
}

#[test]
fn a_flush_syncs_what_another_thread_is_still_syncing() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
    let log = |seed: u64| {
        let framed = frame("part", &bytes(seed)).unwrap();
        let id = id_of(HashKind::Sha256, &framed).unwrap();
        let record = segments::record(id, &framed, SMALL.frame).unwrap();
        blobs.log().log(&record).unwrap();
    };
    log(1);
    let theirs = blobs.log().dirty(Writer::Store).unwrap();
    let ours = blobs.log().dirty(Writer::Block).unwrap();
    assert_eq!((theirs.files.len(), ours.files.len()), (1, 1));
    log(2);
    blobs.flush_dirty(theirs).unwrap();
    let after = blobs.log().dirty(Writer::Block).unwrap();
    assert_eq!(after.files.len(), 1, "the second record is not synced");
    blobs.flush_dirty(ours).unwrap();
    blobs.flush_dirty(after).unwrap();
    assert!(blobs.log().dirty(Writer::Block).unwrap().files.is_empty());
}

/// A stop as the disk would leave it: every segment cut back to what was synced of it.
#[cfg(unix)]
fn stopped(from: &Path, synced: &HashMap<u64, u64>) -> tempfile::TempDir {
    use std::os::unix::fs::MetadataExt as _;

    fn copied(from: &Path, to: &Path, synced: &HashMap<u64, u64>) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let (path, target) = (entry.path(), to.join(entry.file_name()));
            if path.is_dir() {
                copied(&path, &target, synced);
                continue;
            }
            fs::copy(&path, &target).unwrap();
            if from.ends_with(SEGMENTS) {
                let metadata = fs::metadata(&path).unwrap();
                let kept = synced.get(&metadata.ino()).copied().unwrap_or(0);
                let file = fs::OpenOptions::new().write(true).open(&target).unwrap();
                file.set_len(kept.min(metadata.len())).unwrap();
            }
        }
    }
    let to = tempfile::tempdir().unwrap();
    copied(from, to.path(), synced);
    to
}

#[cfg(unix)]
#[test]
fn a_stop_before_any_write_of_the_index_keeps_every_blob_the_state_names() {
    use std::os::unix::fs::MetadataExt as _;

    let dir = tempfile::tempdir().unwrap();
    let (blobs, kept) = released(dir.path(), SMALL, 120);
    let length = |metadata: fs::Metadata| (metadata.ino(), metadata.len());
    let mut synced: HashMap<u64, u64> = fs::read_dir(dir.path().join(SEGMENTS))
        .unwrap()
        .map(|entry| length(entry.unwrap().metadata().unwrap()))
        .collect();
    let stops = Rc::new(RefCell::new(Vec::new()));
    on_disk({
        let (at, stops) = (dir.path().to_path_buf(), stops.clone());
        move |file| match file {
            Some(file) => {
                let (file, len) = length(file.metadata().unwrap());
                synced.insert(file, len);
            }
            None => stops.borrow_mut().push(stopped(&at, &synced)),
        }
    });
    on_landing({
        let blobs = blobs.clone();
        move || {
            blobs.promote(Stage::default()).unwrap();
        }
    });
    let retired = rounds(&blobs);
    assert!(retired > 1);
    all_read(&blobs, &kept);
    on_disk(|_| {});
    on_landing(|| {});
    let stops = stops.take();
    assert!(
        stops.len() as u64 > retired,
        "a block's flush writes a round's rows one by one"
    );
    for stop in &stops {
        let blobs = Blobs::sized(stop.path(), SMALL).unwrap();
        all_read(&blobs, &kept);
        rounds(&blobs);
        all_read(&blobs, &kept);
    }
}
