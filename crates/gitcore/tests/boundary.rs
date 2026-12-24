// Shallow boundaries: a commit admitted without its parents is a boundary while they are not held,
// and every walk stops there; once its parents land, from any pack, the walks go on through it.

#[path = "common/mod.rs"]
mod common;

use common::{commit, file_tree};
use gitcore::server::{admit_pack, admit_pack_with_boundaries};
use gitcore::walk::{
    Deep, Verdict, Walk, closure, held_without_parents, is_ancestor, merge_base, shallow_history,
};
use gitcore::{Commit, Error, Hash, Limits, MemoryObjects, Objects, Oid, pack};
use std::collections::BTreeSet;

struct Line {
    source: MemoryObjects,
    root: Oid,
    middle: Oid,
    tip: Oid,
    side: Oid,
}

fn line() -> Line {
    let mut source = MemoryObjects::new(Hash::Sha1);
    let first = file_tree(&mut source, &[("a", "1")]);
    let root = commit(&mut source, first, &[], 1, "root");
    let second = file_tree(&mut source, &[("a", "2")]);
    let middle = commit(&mut source, second, &[root], 2, "middle");
    let third = file_tree(&mut source, &[("a", "3")]);
    let tip = commit(&mut source, third, &[middle], 3, "tip");
    let fourth = file_tree(&mut source, &[("a", "4")]);
    let side = commit(&mut source, fourth, &[middle], 4, "side");
    Line {
        source,
        root,
        middle,
        tip,
        side,
    }
}

fn pack_between(source: &MemoryObjects, wants: &[Oid], haves: &[Oid]) -> Vec<u8> {
    let closed = closure(source, Walk::of(wants, haves), 1024).unwrap();
    let objects: Vec<_> = closed
        .listed
        .iter()
        .map(|listed| source.get(&listed.id).unwrap().unwrap())
        .collect();
    pack::write(objects, Hash::Sha1).unwrap()
}

fn admit_into(
    store: &mut MemoryObjects,
    pack: &[u8],
    shallow: &[Oid],
) -> gitcore::Result<Vec<Oid>> {
    let shallow: BTreeSet<Oid> = shallow.iter().copied().collect();
    admit_pack_with_boundaries(store, pack, &shallow, Hash::Sha1, &Limits::generous())
}

fn seeded(line: &Line) -> MemoryObjects {
    let pack = pack_between(&line.source, &[line.tip, line.side], &[line.root]);
    let mut store = MemoryObjects::new(Hash::Sha1);
    admit_into(&mut store, &pack, &[line.middle]).unwrap();
    store
}

fn is_boundary(store: &MemoryObjects, id: &Oid) -> bool {
    let body = store.get(id).unwrap().unwrap().body;
    let commit = Commit::parse(&body, Hash::Sha1).unwrap();
    held_without_parents(store, &commit.parents).unwrap()
}

#[test]
fn a_pack_without_its_parents_is_refused_unless_it_names_the_commit_shallow() {
    let line = line();
    let pack = pack_between(&line.source, &[line.tip], &[line.root]);
    let mut store = MemoryObjects::new(Hash::Sha1);
    let refused = admit_pack(&mut store, &pack, Hash::Sha1, &Limits::generous());
    assert!(matches!(refused, Err(Error::MissingObject(id)) if id == line.root));
    assert_eq!(store.count(), 0);
    let refused = admit_into(&mut store, &pack, &[line.tip]);
    assert!(matches!(refused, Err(Error::MissingObject(id)) if id == line.root));
    assert_eq!(store.count(), 0);
}

#[test]
fn the_commit_named_shallow_is_held_without_its_parents() {
    let line = line();
    let store = seeded(&line);
    assert!(is_boundary(&store, &line.middle));
    assert!(!is_boundary(&store, &line.tip));
    assert!(!store.has(&line.root).unwrap());
}

#[test]
fn ancestry_and_merge_bases_stop_at_the_boundary() {
    let line = line();
    let store = seeded(&line);
    let reached = is_ancestor(&store, &line.middle, &line.tip, 16).unwrap();
    assert_eq!(reached, Verdict::Yes);
    let below = is_ancestor(&store, &line.root, &line.tip, 16).unwrap();
    assert_eq!(below, Verdict::No);
    let sibling = is_ancestor(&store, &line.side, &line.tip, 16).unwrap();
    assert_eq!(sibling, Verdict::No);
    let base = merge_base(&store, &line.tip, &line.side, 16).unwrap();
    assert_eq!(base, Some(line.middle));
}

#[test]
fn a_closure_lists_the_boundary_and_nothing_below_it() {
    let line = line();
    let store = seeded(&line);
    let closed = closure(&store, Walk::of(&[line.tip], &[]), 1024).unwrap();
    let listed: BTreeSet<Oid> = closed.listed.iter().map(|listed| listed.id).collect();
    assert!(listed.contains(&line.middle));
    assert!(!listed.contains(&line.root));
    assert!(closed.next.is_done());
}

#[test]
fn a_depth_walk_names_a_held_boundary_it_reaches_shallow() {
    let line = line();
    let store = seeded(&line);
    let deep = Deep::of(&[line.tip], &[], Some(5), &[]);
    let deepened = shallow_history(&store, deep, 1024).unwrap();
    assert_eq!(deepened.shallow, [line.middle]);
    assert!(deepened.next.is_done());
}

#[test]
fn the_boundary_lifts_once_its_parents_land_from_another_pack() {
    let line = line();
    let mut store = seeded(&line);
    let history = pack_between(&line.source, &[line.middle], &[]);
    admit_into(&mut store, &history, &[]).unwrap();
    assert!(!is_boundary(&store, &line.middle));
    let reached = is_ancestor(&store, &line.root, &line.tip, 16).unwrap();
    assert_eq!(reached, Verdict::Yes);
    let closed = closure(&store, Walk::of(&[line.tip], &[]), 1024).unwrap();
    let listed: BTreeSet<Oid> = closed.listed.iter().map(|listed| listed.id).collect();
    assert!(listed.contains(&line.root));
}

#[test]
fn a_shallow_line_over_held_parents_makes_no_boundary() {
    let line = line();
    let pack = pack_between(&line.source, &[line.tip], &[]);
    let mut store = MemoryObjects::new(Hash::Sha1);
    admit_into(&mut store, &pack, &[line.middle]).unwrap();
    assert!(!is_boundary(&store, &line.middle));
}
