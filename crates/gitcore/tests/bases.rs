//! What a merge starts from where two histories have more than one best common ancestor.
mod common;

use common::{commit, file_tree};
use gitcore::merge::{Base, Clash, Merge, Reach};
use gitcore::walk::{merge_base, merge_bases, squash_bases};
use gitcore::{Hash, MemoryObjects, Oid};

const REACH: Reach = Reach {
    walk: 100,
    lines: 100,
};

/// `main` landed `lower`, and `upper` was built on `lower` and took an older `main` in.
struct Stacked {
    store: MemoryObjects,
    lower: Oid,
    older_main: Oid,
    upper: Oid,
    main: Oid,
}

type Files<'a> = &'a [(&'a str, &'a str)];

fn stacked(root: Files, lower: Files, older_main: Files, upper: Files, main: Files) -> Stacked {
    let mut store = MemoryObjects::new(Hash::Sha1);
    let [root, lower, older_main, upper, main] =
        [root, lower, older_main, upper, main].map(|files| file_tree(&mut store, files));
    let root = commit(&mut store, root, &[], 100, "root");
    let lower = commit(&mut store, lower, &[root], 200, "lower");
    let older_main = commit(&mut store, older_main, &[root], 210, "main moves on");
    let upper = commit(&mut store, upper, &[lower, older_main], 300, "upper");
    let main = commit(&mut store, main, &[older_main, lower], 310, "lower lands");
    Stacked {
        store,
        lower,
        older_main,
        upper,
        main,
    }
}

fn tree_of(store: &MemoryObjects, id: &Oid) -> Oid {
    Base::of(store, &[*id], REACH).unwrap().unwrap().tree
}

fn merged(stacked: &Stacked) -> Merge {
    let store = &stacked.store;
    let bases = merge_bases(store, &[stacked.main], &stacked.upper, 100).unwrap();
    let mut both = [stacked.lower, stacked.older_main];
    both.sort();
    assert_eq!(bases, both);
    let base = Base::of(store, &bases, REACH).unwrap().unwrap();
    let (ours, theirs) = (
        tree_of(store, &stacked.main),
        tree_of(store, &stacked.upper),
    );
    base.merge(&ours, &theirs, REACH).unwrap()
}

#[test]
fn an_edit_of_what_either_ancestor_brought_is_no_conflict() {
    let mut stacked = stacked(
        &[("f", "1\n2\n3\n4\n5\n")],
        &[("f", "low\n2\n3\n4\n5\n")],
        &[("f", "1\n2\n3\n4\nmain\n")],
        &[("f", "low and up\n2\n3\n4\nmain and up\n")],
        &[("f", "low\n2\nthree\n4\nmain\n")],
    );
    let merge = merged(&stacked);
    assert!(merge.conflicts.is_empty());
    let both = file_tree(
        &mut stacked.store,
        &[("f", "low and up\n2\nthree\n4\nmain and up\n")],
    );
    assert_eq!(merge.tree, both);
    let one = merge_base(&stacked.store, &stacked.main, &stacked.upper, 100).unwrap();
    let from_one = Base::of(&stacked.store, &[one.unwrap()], REACH)
        .unwrap()
        .unwrap();
    let main = tree_of(&stacked.store, &stacked.main);
    let upper = tree_of(&stacked.store, &stacked.upper);
    let clashed = from_one.merge(&main, &upper, REACH).unwrap();
    assert_eq!(clashed.conflicts.len(), 1);
}

#[test]
fn a_file_the_sides_settled_differently_is_a_conflict() {
    let root = [("f", "1\n"), ("g", "g\n")];
    let without = [("f", "1\n")];
    let edited = [("f", "1\n"), ("g", "main\n")];
    for (upper, main) in [(&without[..], &edited[..]), (&edited[..], &without[..])] {
        let merge = merged(&stacked(&root, &without, &edited, upper, main));
        let clashes: Vec<Clash> = merge.conflicts.iter().map(|one| one.clash).collect();
        assert_eq!(clashes, [Clash::Deleted]);
    }
    let agreed = merged(&stacked(&root, &without, &edited, &edited, &edited));
    assert!(agreed.conflicts.is_empty());
}

#[test]
fn lines_the_sides_settled_differently_are_a_conflict() {
    let text = |line: &'static str| [("f", line)];
    let (low, main) = (text("low\n"), text("main\n"));
    let settled = merged(&stacked(&text("1\n"), &low, &main, &low, &text("both\n")));
    let clashes: Vec<Clash> = settled.conflicts.iter().map(|one| one.clash).collect();
    assert_eq!(clashes, [Clash::Lines]);
}

#[test]
fn two_histories_that_share_nothing_have_no_base() {
    let mut store = MemoryObjects::new(Hash::Sha1);
    let tree = file_tree(&mut store, &[("f", "1\n")]);
    let one = commit(&mut store, tree, &[], 100, "one");
    let other = commit(&mut store, tree, &[], 200, "other");
    let bases = squash_bases(&store, &one, &other, 100).unwrap();
    assert!(Base::of(&store, &bases, REACH).unwrap().is_none());
}
