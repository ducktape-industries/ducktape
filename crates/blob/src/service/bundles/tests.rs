use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Mutex;

use super::super::{
    Adopting, Ask, Due, Local, State, adopt_unlocked, held_here, staged_asked, unlandable,
};
use super::Tally;
use crate::contract::{Bundle, Custody, Entry};
use crate::{Blobs, frame};

const ME: &[u8] = b"me";

fn entries(count: u8) -> Vec<Entry> {
    (0..count)
        .map(|byte| Entry::of(&frame("chunk", &[byte]).unwrap()).unwrap())
        .collect()
}

fn bundle(blobs: &[Entry], custody: Custody) -> Bundle {
    Bundle {
        putter: 63,
        height: 1,
        blobs: blobs.to_vec(),
        custody,
    }
}

fn unheld() -> Custody {
    Custody::Receipted(Vec::new())
}

fn owed(state: &mut State) -> Vec<u64> {
    state
        .settle(ME, true)
        .into_iter()
        .map(|(due, _)| due.bundle)
        .collect()
}

#[test]
fn a_bundle_lacking_a_blob_is_looked_at_only_once_that_blob_lands() {
    let blobs = entries(2);
    let mut state = State::default();
    state.track(7, bundle(&blobs, unheld()), BTreeSet::from([blobs[1].id]));
    assert!(state.landed().is_empty());
    assert!(owed(&mut state).is_empty());
    state.arrived(entries(3)[2].id);
    assert!(state.landed().is_empty(), "a blob no open bundle lacks");
    state.arrived(blobs[1].id);
    assert_eq!(state.landed(), vec![(7, blobs[1].clone())]);
    assert!(state.landed().is_empty(), "a landing is looked at once");
    state.holds(7, &blobs[1].id);
    assert!(state.awaiting.is_empty());
    assert_eq!(owed(&mut state), vec![7]);
}

#[test]
fn a_bundle_recorded_again_keeps_what_it_lacks_and_its_posted_receipt() {
    let blobs = entries(2);
    let mut state = State::default();
    state.track(7, bundle(&blobs, unheld()), BTreeSet::from([blobs[0].id]));
    state.open.get_mut(&7).unwrap().posted = Some(b"receipt".to_vec());
    let again = bundle(&blobs, Custody::Receipted(vec![b"other".to_vec()]));
    let known = state.lacking(7, &again).unwrap();
    assert_eq!(known, BTreeSet::from([blobs[0].id]));
    state.track(7, again, known);
    assert_eq!(state.open[&7].posted.as_deref(), Some(&b"receipt"[..]));
    assert_eq!(state.awaiting[&blobs[0].id], BTreeSet::from([7]));
    assert!(state.lacking(7, &bundle(&entries(1), unheld())).is_none());
    assert!(state.lacking(8, &bundle(&blobs, unheld())).is_none());
}

#[test]
fn a_whole_bundle_closes_once_held_or_receipted_and_is_owed_until_then() {
    let blobs = entries(1);
    let held = || Custody::Held { since: 1 };
    let mut state = State::default();
    state.track(1, bundle(&blobs, unheld()), BTreeSet::new());
    let mine = Custody::Receipted(vec![ME.to_vec()]);
    state.track(2, bundle(&blobs, mine), BTreeSet::new());
    state.track(3, bundle(&blobs, held()), BTreeSet::new());
    state.track(4, bundle(&blobs, held()), BTreeSet::from([blobs[0].id]));
    let owed = state.settle(ME, true);
    let first = Due {
        bundle: 1,
        posted: None,
    };
    assert_eq!(
        owed,
        vec![(first, blobs.clone())],
        "an unposted receipt looks once more"
    );
    let open: Vec<u64> = state.open.keys().copied().collect();
    assert_eq!(open, vec![1, 4]);
    assert!(
        state.settle(ME, false).is_empty(),
        "a node that does not validate owes none"
    );
    state.open.get_mut(&1).unwrap().posted = Some(b"receipt".to_vec());
    let posted = Due {
        bundle: 1,
        posted: Some(b"receipt".to_vec()),
    };
    assert_eq!(state.settle(ME, true), vec![(posted, Vec::new())]);
}

#[test]
fn a_blob_gone_from_the_store_holds_its_bundle_open_again() {
    let blobs = entries(1);
    let mut state = State::default();
    state.track(1, bundle(&blobs, unheld()), BTreeSet::new());
    state.lacks(1, blobs[0].id);
    assert!(owed(&mut state).is_empty());
    assert_eq!(state.awaiting[&blobs[0].id], BTreeSet::from([1]));
}

fn ids(entries: &[Entry]) -> BTreeSet<abi::BlobId> {
    entries.iter().map(|entry| entry.id).collect()
}

fn wanted(state: &mut State, entries: &[Entry]) {
    for entry in entries {
        state.wanted.want(entry.id, entry.clone());
    }
}

fn wants(state: &State) -> BTreeSet<abi::BlobId> {
    state.wanted.ids().copied().collect()
}

#[test]
fn a_blob_no_open_bundle_names_any_more_is_wanted_no_more() {
    let blobs = entries(3);
    let mut state = State::default();
    wanted(&mut state, &blobs);
    state.track(1, bundle(&blobs, unheld()), ids(&blobs));
    state.track(2, bundle(&blobs[2..], unheld()), ids(&blobs[2..]));
    state.track(1, bundle(&blobs[1..], unheld()), ids(&blobs[1..]));
    assert_eq!(
        wants(&state),
        ids(&blobs[1..]),
        "bundle 1 names its first blob no more"
    );
    state.forget(1);
    assert_eq!(
        wants(&state),
        ids(&blobs[2..]),
        "bundle 2 still lacks its blob"
    );
    assert_eq!(state.awaiting[&blobs[2].id], BTreeSet::from([2]));
    state.forget(2);
    assert!(wants(&state).is_empty() && state.awaiting.is_empty() && state.open.is_empty());
}

#[test]
fn a_readopted_state_closes_the_open_bundles_its_records_lack() {
    let blobs = entries(2);
    let mut state = State::default();
    wanted(&mut state, &blobs);
    state.track(1, bundle(&blobs[..1], unheld()), ids(&blobs[..1]));
    state.track(2, bundle(&blobs[1..], unheld()), ids(&blobs[1..]));
    state.keep_only(&BTreeSet::from([2]));
    assert_eq!(state.open.keys().copied().collect::<Vec<_>>(), vec![2]);
    assert_eq!(wants(&state), ids(&blobs[1..]));
}

#[test]
fn the_tally_counts_bundles_lacking_blobs_and_those_the_network_does_not_hold() {
    let blobs = entries(2);
    let mut state = State::default();
    state.track(1, bundle(&blobs, unheld()), BTreeSet::from([blobs[0].id]));
    let both = BTreeSet::from([blobs[0].id, blobs[1].id]);
    state.track(2, bundle(&blobs, Custody::Held { since: 1 }), both);
    state.track(3, bundle(&blobs, unheld()), BTreeSet::new());
    let tally = Tally {
        open: 3,
        lacking: 2,
        unheld: 1,
        blobs: 2,
    };
    assert_eq!(state.tally(), tally);
}

#[test]
fn a_staged_upload_an_open_bundle_awaits_outlives_its_last_landing_until_none_awaits_it() {
    let ids: Vec<_> = entries(3).into_iter().map(|entry| entry.id).collect();
    let (awaited, spent, landable) = (ids[0], ids[1], ids[2]);
    let mut staged = HashMap::from([
        (awaited, BTreeMap::from([(0, 2)])),
        (spent, BTreeMap::from([(1, 2)])),
        (landable, BTreeMap::from([(2, 5)])),
    ]);
    assert_eq!(unlandable(&mut staged, 2, |id| *id == awaited), vec![spent]);
    assert!(
        staged[&awaited].is_empty(),
        "kept for the gatherer to adopt"
    );
    assert_eq!(staged[&landable], BTreeMap::from([(2, 5)]));
    assert_eq!(unlandable(&mut staged, 3, |_| false), vec![awaited]);
    assert_eq!(staged.keys().copied().collect::<Vec<_>>(), vec![landable]);
}

#[test]
fn the_block_thread_check_does_not_adopt_a_staged_upload() {
    let dir = tempfile::tempdir().unwrap();
    let store = Blobs::open(dir.path()).unwrap();
    let framed = frame("chunk", b"staged").unwrap();
    let entry = Entry::of(&framed).unwrap();
    let staged = store.staged(&entry.id);
    std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
    std::fs::write(&staged, &framed).unwrap();
    assert_eq!(held_here(&store, &entry), Local::Absent);
    assert!(!store.has(&entry.id).unwrap(), "the check adopted nothing");
    assert!(staged.is_file());
    store.adopt(&entry.id, &staged).unwrap();
    assert_eq!(held_here(&store, &entry), Local::Matches);
}

#[test]
fn a_staged_upload_is_copied_into_the_store_with_no_lock_held() {
    let dir = tempfile::tempdir().unwrap();
    let store = Blobs::open(dir.path()).unwrap();
    let framed = frame("chunk", b"staged").unwrap();
    let entry = Entry::of(&framed).unwrap();
    let own = store.staging(&entry.id, 7).unwrap();
    let staged = store.staged(&entry.id);
    std::fs::write(&staged, &framed).unwrap();
    let uploads = Mutex::new(HashMap::from([(entry.id, BTreeMap::from([(0, 2)]))]));
    let adopting = Adopting::default();
    let adopted = adopt_unlocked(&store, &uploads, &adopting, &entry.id, &own, |own| {
        let reaped = uploads
            .try_lock()
            .map(|mut uploads| unlandable(&mut uploads, 9, |_| true));
        assert!(
            reaped.is_ok(),
            "the block thread's reap does not wait on the copy"
        );
        store.adopt(&entry.id, own).is_ok()
    });
    assert!(adopted);
    assert_eq!(held_here(&store, &entry), Local::Matches);
    assert!(uploads.lock().unwrap().is_empty());
    assert!(!staged.exists() && !own.exists());
}

#[test]
fn an_upload_the_store_did_not_take_goes_back_only_while_a_put_still_stages_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = Blobs::open(dir.path()).unwrap();
    let framed = frame("chunk", b"staged").unwrap();
    let entry = Entry::of(&framed).unwrap();
    let own = store.staging(&entry.id, 7).unwrap();
    let staged = store.staged(&entry.id);
    std::fs::write(&staged, &framed).unwrap();
    let uploads = Mutex::new(HashMap::from([(entry.id, BTreeMap::from([(0, 2)]))]));
    let adopting = Adopting::default();
    assert!(!adopt_unlocked(
        &store,
        &uploads,
        &adopting,
        &entry.id,
        &own,
        |_| false
    ));
    assert_eq!(
        std::fs::read(&staged).unwrap(),
        framed,
        "back for the next round"
    );
    assert!(!own.exists());
    let reap = |_: &Path| {
        uploads.lock().unwrap().remove(&entry.id);
        false
    };
    assert!(!adopt_unlocked(
        &store, &uploads, &adopting, &entry.id, &own, reap
    ));
    assert!(
        !staged.exists() && !own.exists(),
        "reaped meanwhile: nothing is left"
    );
}

#[test]
fn a_second_adopt_waits_for_the_copy_in_flight_and_answers_its_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let store = Blobs::open(dir.path()).unwrap();
    let framed = frame("chunk", b"staged").unwrap();
    let entry = Entry::of(&framed).unwrap();
    let (first, second) = (
        store.staging(&entry.id, 7).unwrap(),
        store.staging(&entry.id, 8).unwrap(),
    );
    std::fs::write(store.staged(&entry.id), &framed).unwrap();
    let uploads = Mutex::new(HashMap::from([(entry.id, BTreeMap::from([(0, 2)]))]));
    let adopting = Adopting::default();
    let (copying, in_copy) = std::sync::mpsc::channel::<()>();
    let (end_copy, copy_ends) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let one = scope.spawn(|| {
            let (copying, copy_ends) = (copying, copy_ends);
            adopt_unlocked(&store, &uploads, &adopting, &entry.id, &first, |own| {
                copying.send(()).unwrap();
                copy_ends.recv().unwrap();
                store.adopt(&entry.id, own).is_ok()
            })
        });
        in_copy.recv().unwrap();
        let two = scope.spawn(|| {
            let adopted = adopt_unlocked(&store, &uploads, &adopting, &entry.id, &second, |_| {
                unreachable!("nothing is staged once the first adopted it")
            });
            (adopted, store.has(&entry.id).unwrap())
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(
            !two.is_finished(),
            "the second waits for the copy in flight"
        );
        end_copy.send(()).unwrap();
        assert!(one.join().unwrap());
        assert_eq!(
            two.join().unwrap(),
            (true, true),
            "true once the blob is held"
        );
    });
}

#[test]
fn a_member_asked_for_a_blob_it_has_staged_adopts_that_one_and_no_other() {
    let ids: Vec<_> = entries(2).into_iter().map(|entry| entry.id).collect();
    let staged = HashMap::from([(ids[0], BTreeMap::from([(0, 2)]))]);
    let ask = |id| abi::encode(&Ask { id, offset: 0 });
    assert_eq!(staged_asked(&ask(ids[0]), &staged), Some(ids[0]));
    assert_eq!(staged_asked(&ask(ids[1]), &staged), None, "not staged here");
    assert_eq!(staged_asked(&[0xff], &staged), None, "no ask");
}
