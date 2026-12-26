// What a question about a history reads: a store that keeps links apart from its objects and hands
// out no object answers each of them as the whole store does.

#[path = "common/mod.rs"]
mod common;

use common::{commit, file_tree, signature};
use gitcore::server::{Policy, apply_commands};
use gitcore::walk::{
    Deep, Walk, apart, commits, history, is_ancestor, merge_base, newest, shallow_history,
    squash_bases,
};
use gitcore::wire::receive::RefCommand;
use gitcore::wire::upload::{LsRefs, ls_refs_response};
use gitcore::{Error, Hash, Kind, Link, MemoryObjects, Object, Objects, Oid, Tag};
use std::collections::BTreeMap;

struct LinksAlone<'a>(&'a MemoryObjects);

impl Objects for LinksAlone<'_> {
    fn get(&self, _: &Oid) -> gitcore::Result<Option<Object>> {
        Err(Error::Storage)
    }

    fn has(&self, id: &Oid) -> gitcore::Result<bool> {
        self.0.has(id)
    }

    fn link(&self, id: &Oid) -> gitcore::Result<Option<Link>> {
        self.0.link(id)
    }
}

struct Forked {
    store: MemoryObjects,
    main: Oid,
    topic: Oid,
    tag: Oid,
}

fn forked() -> Forked {
    let mut store = MemoryObjects::new(Hash::Sha1);
    let tree = file_tree(&mut store, &[("f", "x\n")]);
    let edited = file_tree(&mut store, &[("f", "y\n")]);
    let root = commit(&mut store, tree, &[], 100, "root");
    let left = commit(&mut store, tree, &[root], 200, "left");
    let main = commit(&mut store, tree, &[left], 300, "main");
    let side = commit(&mut store, edited, &[root], 250, "side");
    let topic = commit(&mut store, edited, &[side, left], 400, "topic");
    let inner = tagged(&mut store, main, Kind::Commit);
    let tag = tagged(&mut store, inner, Kind::Tag);
    Forked {
        store,
        main,
        topic,
        tag,
    }
}

fn tagged(store: &mut MemoryObjects, object: Oid, kind: Kind) -> Oid {
    let tag = Tag {
        object,
        kind,
        name: b"v1".to_vec(),
        tagger: Some(signature(500)),
        message: b"v1\n".to_vec(),
    };
    store.put(Kind::Tag, &tag.serialize()).unwrap()
}

#[test]
fn a_history_is_walked_from_links_alone() {
    let Forked {
        store,
        main,
        topic,
        tag,
    } = forked();
    let links = LinksAlone(&store);
    let whole = Walk::of(&[tag, topic], &[]);
    assert_eq!(
        history(&links, whole.clone(), usize::MAX),
        history(&store, whole, usize::MAX)
    );
    let deep = Deep::of(&[tag, topic], &[], Some(2), &[]);
    assert_eq!(
        shallow_history(&links, deep.clone(), usize::MAX),
        shallow_history(&store, deep, usize::MAX)
    );
    assert_eq!(
        newest(&links, &[main, topic], 9, 9),
        newest(&store, &[main, topic], 9, 9)
    );
    assert_eq!(
        commits(&links, &[topic], &[main], 9),
        commits(&store, &[topic], &[main], 9)
    );
}

#[test]
fn two_commits_are_compared_from_links_alone() {
    let Forked {
        store, main, topic, ..
    } = forked();
    let links = LinksAlone(&store);
    assert_eq!(
        is_ancestor(&links, &main, &topic, 9),
        is_ancestor(&store, &main, &topic, 9)
    );
    assert_eq!(
        merge_base(&links, &main, &topic, 9),
        merge_base(&store, &main, &topic, 9)
    );
    assert_eq!(
        apart(&links, &main, &topic, 9),
        apart(&store, &main, &topic, 9)
    );
    assert_eq!(
        squash_bases(&links, &topic, &main, 9),
        squash_bases(&store, &topic, &main, 9)
    );
}

#[test]
fn a_ref_is_moved_and_a_tag_peeled_from_links_alone() {
    let Forked {
        store,
        main,
        topic,
        tag,
    } = forked();
    let links = LinksAlone(&store);
    let refs = BTreeMap::from([
        (b"refs/heads/main".to_vec(), main),
        (b"refs/tags/v1".to_vec(), tag),
    ]);
    let command = LsRefs {
        peel: true,
        ..LsRefs::default()
    };
    let listed = ls_refs_response(&links, &refs, None, &command, 9).unwrap();
    assert_eq!(
        listed,
        ls_refs_response(&store, &refs, None, &command, 9).unwrap()
    );
    let peeled = format!("{tag} refs/tags/v1 peeled:{main}");
    assert!(String::from_utf8_lossy(&listed).contains(&peeled));
    let forward = RefCommand {
        old: main,
        new: topic,
        name: b"refs/heads/main".to_vec(),
    };
    let decided = |store: &dyn Objects| {
        apply_commands(
            store,
            &refs,
            std::slice::from_ref(&forward),
            &Policy::default(),
            9,
        )
    };
    assert_eq!(decided(&links), decided(&store));
}
