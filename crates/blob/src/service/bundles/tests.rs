use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};

use super::super::{
    Adopting, Ask, Due, Local, Says, State, Temp, Upload, Uploads, adopt_unlocked, held_here,
    staged_asked, unlandable,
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

fn four_validators() -> Vec<Vec<u8>> {
    [ME, b"b", b"c", b"d"].map(<[u8]>::to_vec).to_vec()
}

fn settled(state: &mut State, validators: &[Vec<u8>]) -> Vec<(u64, Due, Vec<Entry>)> {
    let open = state.open.keys().copied().collect();
    state.settle(open, ME, validators)
}

fn owed(state: &mut State) -> Vec<u64> {
    settled(state, &four_validators())
        .into_iter()
        .map(|(n, _, _)| n)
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
    assert!(state.arrived.is_empty(), "a blob no open bundle lacks");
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
fn a_whole_bundle_closes_once_held_and_is_owed_until_this_node_receipted_it() {
    let blobs = entries(1);
    let held = || Custody::Held { since: 1 };
    let mut state = State::default();
    state.track(1, bundle(&blobs, unheld()), BTreeSet::new());
    let mine = Custody::Receipted(vec![ME.to_vec()]);
    state.track(2, bundle(&blobs, mine), BTreeSet::new());
    state.track(3, bundle(&blobs, held()), BTreeSet::new());
    state.track(4, bundle(&blobs, held()), BTreeSet::from([blobs[0].id]));
    let owed = settled(&mut state, &four_validators());
    let first = Due {
        says: Says::Receipt(1),
        posted: None,
    };
    assert_eq!(
        owed,
        vec![(1, first, blobs.clone())],
        "an unposted receipt looks once more"
    );
    let open: Vec<u64> = state.open.keys().copied().collect();
    assert_eq!(open, vec![1, 2, 4]);
    assert!(
        settled(&mut state, &[b"b".to_vec()]).is_empty(),
        "a node that does not validate owes none"
    );
    state.open.get_mut(&1).unwrap().posted = Some(b"receipt".to_vec());
    let posted = Due {
        says: Says::Receipt(1),
        posted: Some(b"receipt".to_vec()),
    };
    let owed = settled(&mut state, &four_validators());
    assert_eq!(owed, vec![(1, posted, Vec::new())]);
}

#[test]
fn a_receipt_is_owed_again_once_validators_left_and_those_who_stay_sent_enough() {
    let blobs = entries(1);
    let receipted = Custody::Receipted(vec![ME.to_vec(), b"b".to_vec()]);
    let mut state = State::default();
    state.track(1, bundle(&blobs, receipted), BTreeSet::new());
    assert!(owed(&mut state).is_empty(), "two of four are not enough");
    let who_stay = [ME.to_vec(), b"b".to_vec()];
    let again = Due {
        says: Says::Receipt(1),
        posted: None,
    };
    assert_eq!(
        settled(&mut state, &who_stay),
        vec![(1, again, blobs.clone())]
    );
    let held = Custody::Held { since: 9 };
    state.track(1, bundle(&blobs, held), BTreeSet::new());
    assert!(settled(&mut state, &who_stay).is_empty());
    assert!(state.open.is_empty());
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

#[test]
fn a_blob_is_found_in_every_open_bundle_that_names_it_and_in_no_closed_one() {
    let blobs = entries(2);
    let named = |state: &State, blob: usize| -> usize { state.naming(&blobs[blob].id).count() };
    let mut state = State::default();
    state.track(1, bundle(&blobs, unheld()), BTreeSet::new());
    state.track(2, bundle(&blobs[1..], unheld()), BTreeSet::new());
    assert_eq!((named(&state, 0), named(&state, 1)), (1, 2));
    state.track(1, bundle(&blobs[1..], unheld()), BTreeSet::new());
    assert_eq!((named(&state, 0), named(&state, 1)), (0, 2));
    state.track(
        2,
        bundle(&blobs, Custody::Held { since: 1 }),
        BTreeSet::new(),
    );
    assert_eq!(owed(&mut state), vec![1]);
    assert_eq!((named(&state, 0), named(&state, 1)), (0, 1));
    state.keep_only(&BTreeSet::new());
    assert!(state.naming.is_empty());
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

/// The framed bytes as each of these uploads staged them, whose puts may land up to these heights.
fn uploaded(store: &Blobs, framed: &[u8], uploads: &[(u64, u64)]) -> BTreeMap<u64, Upload> {
    let id = Entry::of(framed).unwrap().id;
    let staged = uploads.iter().map(|(upload, last_landing)| {
        let path = store.staging(&id, *last_landing, *upload).unwrap();
        std::fs::write(&path, framed).unwrap();
        let staged = Upload {
            last_landing: *last_landing,
            file: Arc::new(Temp { path }),
        };
        (*upload, staged)
    });
    staged.collect()
}

fn staged_files(store: &Blobs) -> BTreeSet<String> {
    let folder = store.staging(&entries(1)[0].id, 0, 0).unwrap();
    std::fs::read_dir(folder.parent().unwrap())
        .unwrap()
        .map(|file| {
            let name = file.unwrap().file_name().into_string().unwrap();
            name.rsplit_once('.').unwrap().1.to_owned()
        })
        .collect()
}

fn numbered(uploads: &[u64]) -> BTreeSet<String> {
    uploads.iter().map(u64::to_string).collect()
}

#[test]
fn an_upload_goes_once_its_put_can_land_no_more_and_no_open_bundle_awaits_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = Blobs::open(dir.path()).unwrap();
    let framed: Vec<Vec<u8>> = (0..2u8).map(|n| frame("chunk", &[n]).unwrap()).collect();
    let ids: Vec<_> = framed.iter().map(|f| Entry::of(f).unwrap().id).collect();
    let mut staged: Uploads = HashMap::from([
        (ids[0], uploaded(&store, &framed[0], &[(1, 2)])),
        (ids[1], uploaded(&store, &framed[1], &[(2, 2), (3, 5)])),
    ]);
    drop(unlandable(&mut staged, 2, |id| *id == ids[0]));
    assert_eq!(
        staged_files(&store),
        numbered(&[1, 3]),
        "the awaited one and the one another put may still land stay"
    );
    drop(unlandable(&mut staged, 3, |_| false));
    assert_eq!(staged_files(&store), numbered(&[3]));
    drop(unlandable(&mut staged, 5, |_| false));
    assert!(staged.is_empty() && staged_files(&store).is_empty());
}

#[test]
fn the_block_thread_check_does_not_adopt_a_staged_upload() {
    let dir = tempfile::tempdir().unwrap();
    let store = Blobs::open(dir.path()).unwrap();
    let framed = frame("chunk", b"staged").unwrap();
    let entry = Entry::of(&framed).unwrap();
    let staged = store.staging(&entry.id, 0, 0).unwrap();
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
    let staged = uploaded(&store, &framed, &[(7, 2)]);
    let uploads = Mutex::new(HashMap::from([(entry.id, staged)]));
    let adopting = Adopting::default();
    let adopted = adopt_unlocked(&store, &uploads, &adopting, &entry.id, |staged| {
        assert!(
            uploads.try_lock().is_ok(),
            "a block that looks at the uploads does not wait on the copy"
        );
        store.copy_in(&entry.id, staged).is_ok()
    });
    assert!(adopted);
    assert_eq!(held_here(&store, &entry), Local::Matches);
    assert_eq!(
        staged_files(&store),
        numbered(&[7]),
        "its put may land after the store let go of the blob"
    );
}

#[test]
fn an_upload_spent_while_it_is_copied_is_read_to_its_end_and_then_goes() {
    let dir = tempfile::tempdir().unwrap();
    let store = Blobs::open(dir.path()).unwrap();
    let framed = frame("chunk", b"staged").unwrap();
    let entry = Entry::of(&framed).unwrap();
    let staged = uploaded(&store, &framed, &[(7, 2)]);
    let uploads = Mutex::new(HashMap::from([(entry.id, staged)]));
    let adopting = Adopting::default();
    let refused = |_: &Path| false;
    assert!(!adopt_unlocked(
        &store, &uploads, &adopting, &entry.id, refused
    ));
    assert_eq!(
        staged_files(&store),
        numbered(&[7]),
        "there for the next round"
    );
    let spent_meanwhile = |staged: &Path| {
        drop(unlandable(&mut uploads.lock().unwrap(), 2, |_| false));
        assert_eq!(std::fs::read(staged).unwrap(), framed);
        store.copy_in(&entry.id, staged).is_ok()
    };
    assert!(adopt_unlocked(
        &store,
        &uploads,
        &adopting,
        &entry.id,
        spent_meanwhile
    ));
    assert_eq!(held_here(&store, &entry), Local::Matches);
    assert!(staged_files(&store).is_empty());
}

#[test]
fn a_second_adopt_waits_for_the_copy_in_flight_and_answers_its_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let store = Blobs::open(dir.path()).unwrap();
    let framed = frame("chunk", b"staged").unwrap();
    let entry = Entry::of(&framed).unwrap();
    let staged = uploaded(&store, &framed, &[(7, 2)]);
    let uploads = Mutex::new(HashMap::from([(entry.id, staged)]));
    let adopting = Adopting::default();
    let (copying, in_copy) = std::sync::mpsc::channel::<()>();
    let (end_copy, copy_ends) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let one = scope.spawn(|| {
            let (copying, copy_ends) = (copying, copy_ends);
            adopt_unlocked(&store, &uploads, &adopting, &entry.id, |staged| {
                copying.send(()).unwrap();
                copy_ends.recv().unwrap();
                store.copy_in(&entry.id, staged).is_ok()
            })
        });
        in_copy.recv().unwrap();
        let two = scope.spawn(|| {
            let adopted = adopt_unlocked(&store, &uploads, &adopting, &entry.id, |_| {
                unreachable!("the store holds it once the first adopted it")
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
    let staged: Uploads = HashMap::from([(ids[0], BTreeMap::new())]);
    let ask = |id| abi::encode(&Ask { id, offset: 0 });
    assert_eq!(staged_asked(&ask(ids[0]), &staged), Some(ids[0]));
    assert_eq!(staged_asked(&ask(ids[1]), &staged), None, "not staged here");
    assert_eq!(staged_asked(&[0xff], &staged), None, "no ask");
}
