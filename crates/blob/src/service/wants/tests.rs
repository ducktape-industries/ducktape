use std::collections::{BTreeMap, BTreeSet};

use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};

use super::super::Wanting;
use super::{Missed, Wake, Wants};
use crate::contract::Entry;
use crate::frame;

fn entry(byte: u8) -> Entry {
    Entry::of(&frame("chunk", &[byte]).unwrap()).unwrap()
}

fn member(seed: u64) -> PublicKey {
    PrivateKey::from_seed(seed).public_key()
}

fn pulled(wants: &mut Wants, blob: &Entry) {
    assert_eq!(wants.next().map(|(id, _)| id), Some(blob.id));
}

#[test]
fn a_want_every_member_lacks_rests_until_a_bundle_or_a_relayed_put_names_it_again() {
    let blob = entry(1);
    let mut wants = Wants::default();
    assert!(wants.want(blob.id, blob.clone()));
    pulled(&mut wants, &blob);
    assert_eq!(wants.missed(&blob.id, Missed::Unheld), Some(Missed::Unheld));
    assert!(wants.next().is_none(), "a resting want is asked of no one");
    assert!(!wants.wake(&Wake::Served));
    assert!(!wants.wake(&Wake::Member(&member(1))));
    assert!(wants.next().is_none());
    assert!(wants.named([&blob.id]));
    pulled(&mut wants, &blob);
    assert_eq!(wants.missed(&blob.id, Missed::Unheld), Some(Missed::Unheld));
    assert!(
        wants.want(blob.id, blob.clone()),
        "a bundle recorded again names it"
    );
    pulled(&mut wants, &blob);
}

#[test]
fn a_want_the_members_changed_under_is_asked_again_whatever_it_rested_on() {
    let (unheld, unreached) = (entry(1), entry(2));
    let mut wants = Wants::default();
    wants.want(unheld.id, unheld.clone());
    wants.want(unreached.id, unreached.clone());
    let both = BTreeSet::from([unheld.id, unreached.id]);
    assert_eq!(due_ids(&mut wants), both);
    wants.missed(&unheld.id, Missed::Unheld);
    let seen = BTreeMap::from([(member(1), wants.offer_seen(&member(1)))]);
    wants.missed(&unreached.id, Missed::Unreached(seen));
    assert!(wants.next().is_none());
    assert!(wants.wake(&Wake::Members));
    assert_eq!(due_ids(&mut wants), both);
}

fn due_ids(wants: &mut Wants) -> BTreeSet<abi::BlobId> {
    std::iter::from_fn(|| wants.next().map(|(id, _)| id)).collect()
}

#[test]
fn an_unreached_want_rests_until_a_member_it_could_not_ask_changes_what_it_offers() {
    let blob = entry(1);
    let (asked, other) = (member(1), member(2));
    let mut wants = Wants::default();
    wants.want(blob.id, blob.clone());
    pulled(&mut wants, &blob);
    let seen = BTreeMap::from([(asked.clone(), wants.offer_seen(&asked))]);
    let missed = Missed::Unreached(seen);
    assert_eq!(wants.missed(&blob.id, missed.clone()), Some(missed));
    assert!(!wants.wake(&Wake::Member(&other)));
    assert!(!wants.wake(&Wake::Served));
    assert!(wants.next().is_none());
    assert!(wants.wake(&Wake::Member(&asked)));
    pulled(&mut wants, &blob);
}

#[test]
fn a_member_whose_offer_changed_while_the_round_asked_makes_the_want_due_at_once() {
    let blob = entry(1);
    let asked = member(1);
    let mut wants = Wants::default();
    wants.want(blob.id, blob.clone());
    pulled(&mut wants, &blob);
    let seen = BTreeMap::from([(asked.clone(), wants.offer_seen(&asked))]);
    assert!(
        !wants.wake(&Wake::Member(&asked)),
        "the want is still pulled"
    );
    assert_eq!(wants.missed(&blob.id, Missed::Unreached(seen)), None);
    pulled(&mut wants, &blob);
}

#[test]
fn a_want_named_while_its_round_asks_is_due_again_once_the_round_misses() {
    let blob = entry(1);
    let mut wants = Wants::default();
    wants.want(blob.id, blob.clone());
    pulled(&mut wants, &blob);
    assert!(!wants.named([&blob.id]), "a pulled want is not due twice");
    assert_eq!(wants.missed(&blob.id, Missed::Unheld), None);
    pulled(&mut wants, &blob);
    assert_eq!(wants.missed(&blob.id, Missed::Unheld), Some(Missed::Unheld));
}

#[test]
fn an_unlaned_want_rests_until_this_nodes_lane_table_changes() {
    let blob = entry(1);
    let mut wants = Wants::default();
    wants.want(blob.id, blob.clone());
    pulled(&mut wants, &blob);
    assert_eq!(
        wants.missed(&blob.id, Missed::Unlaned),
        Some(Missed::Unlaned)
    );
    assert!(!wants.wake(&Wake::Member(&member(1))));
    assert!(wants.wake(&Wake::Served));
    pulled(&mut wants, &blob);
}

#[test]
fn a_sought_blob_is_pulled_by_its_asker_and_rests_once_its_round_misses() {
    let blob = entry(1);
    let mut wants = Wants::default();
    assert!(wants.sought(blob.id, None));
    assert!(!wants.sought(blob.id, None), "a blob wanted already");
    assert!(wants.next().is_none(), "the asker holds its round");
    assert_eq!(wants.missed(&blob.id, Missed::Unheld), Some(Missed::Unheld));
    assert!(wants.want(blob.id, blob.clone()), "its bundle is recorded");
    assert_eq!(wants.next(), Some((blob.id, Some(blob.clone()))));
}

#[test]
fn an_adopt_that_cannot_land_hands_the_want_to_the_members() {
    let blob = entry(1);
    let mut wants = Wants::default();
    assert_eq!(wants.adopt(&blob.id), Wanting::Unwanted);
    wants.want(blob.id, blob.clone());
    pulled(&mut wants, &blob);
    assert_eq!(wants.adopt(&blob.id), Wanting::Pulling);
    wants.missed(&blob.id, Missed::Unheld);
    assert_eq!(wants.adopt(&blob.id), Wanting::Adopting);
    assert!(wants.next().is_none());
    assert!(wants.unadopted(&blob.id));
    pulled(&mut wants, &blob);
}

#[test]
fn a_landed_or_unnamed_blob_is_wanted_no_more() {
    let blob = entry(1);
    let mut wants = Wants::default();
    wants.want(blob.id, blob.clone());
    pulled(&mut wants, &blob);
    wants.remove(&blob.id);
    assert!(!wants.contains(&blob.id));
    assert_eq!(wants.missed(&blob.id, Missed::Unheld), None);
    assert!(!wants.unadopted(&blob.id));
    assert!(wants.next().is_none());
}

#[test]
fn a_want_this_node_could_not_store_rests_until_its_store_takes_a_write() {
    let blob = entry(1);
    let mut wants = Wants::default();
    wants.want(blob.id, blob.clone());
    pulled(&mut wants, &blob);
    assert_eq!(
        wants.missed(&blob.id, Missed::Unstored),
        Some(Missed::Unstored)
    );
    assert!(!wants.wake(&Wake::Member(&member(1))));
    assert!(!wants.wake(&Wake::Served));
    assert!(wants.next().is_none());
    assert!(wants.stored());
    pulled(&mut wants, &blob);
    assert!(!wants.stored(), "a want under way is not due twice");
}

#[test]
fn a_blob_the_store_lost_is_wanted_again() {
    let blob = entry(1);
    let mut wants = Wants::default();
    wants.lost(blob.id, None);
    pulled(&mut wants, &blob);
}

#[test]
fn a_fetch_rests_on_why_its_round_missed_as_a_want_does() {
    let blob = entry(1);
    let asked = member(1);
    let mut wants = Wants::default();
    let unreached = wants.fetching(blob.id);
    let unstored = wants.fetching(blob.id);
    assert!(!wants.fetch_rests(unreached), "a fetch begins due");
    wants.fetch_pulled(unreached);
    wants.fetch_pulled(unstored);
    let seen = BTreeMap::from([(asked.clone(), wants.offer_seen(&asked))]);
    wants.fetch_missed(unreached, Missed::Unreached(seen), false);
    wants.fetch_missed(unstored, Missed::Unstored, false);
    assert!(wants.next().is_none(), "no gatherer takes a caller's fetch");
    assert!(!wants.wake(&Wake::Member(&member(2))));
    assert!(wants.wake(&Wake::Member(&asked)));
    assert!(!wants.fetch_rests(unreached));
    assert!(wants.fetch_rests(unstored));
    assert!(wants.stored());
    assert!(!wants.fetch_rests(unstored));
}

#[test]
fn an_upload_of_a_blob_makes_its_fetch_due_and_leaves_its_want_resting() {
    let blob = entry(1);
    let mut wants = Wants::default();
    wants.want(blob.id, blob.clone());
    pulled(&mut wants, &blob);
    wants.missed(&blob.id, Missed::Unheld);
    let fetch = wants.fetching(blob.id);
    wants.fetch_pulled(fetch);
    wants.fetch_missed(fetch, Missed::Unheld, false);
    assert!(wants.fetch_rests(fetch));
    assert!(wants.staged(&blob.id));
    assert!(!wants.fetch_rests(fetch));
    assert!(wants.next().is_none());
}

#[test]
fn what_a_linked_member_or_the_source_did_not_answer_is_due_once_the_network_goes_on() {
    let blob = entry(1);
    let asked = member(1);
    let mut wants = Wants::default();
    assert!(!wants.went_on());
    wants.want(blob.id, blob.clone());
    pulled(&mut wants, &blob);
    let seen = BTreeMap::from([(asked.clone(), wants.offer_seen(&asked))]);
    let unlinked = Missed::Unreached(seen.clone());
    wants.missed(&blob.id, unlinked);
    assert!(
        !wants.went_on(),
        "a member without a link is asked once one opens"
    );
    assert!(wants.wake(&Wake::Member(&asked)));
    pulled(&mut wants, &blob);
    let seen = BTreeMap::from([(asked.clone(), wants.offer_seen(&asked))]);
    wants.missed(&blob.id, Missed::Unanswered(seen));
    let unsourced = wants.fetching(blob.id);
    wants.fetch_pulled(unsourced);
    wants.fetch_missed(unsourced, Missed::Unheld, true);
    assert!(wants.went_on());
    assert!(!wants.fetch_rests(unsourced));
    pulled(&mut wants, &blob);
    assert!(!wants.went_on(), "a round that asks is not asked for twice");
}
