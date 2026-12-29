use finding::testkit::{FIRST, computer, founded_by, signed};
use finding::{Answer, Founding, Named};

use super::*;

const CARRIES: Carries = Carries {
    at_once: 1,
    bytes_each: 1,
};

fn text(founding: &Founding) -> String {
    hex::encode(abi::encode(&signed(founding, 1, FIRST, 2)))
}

#[test]
fn a_network_registered_or_entered_is_known_after_a_restart_and_one_let_go_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let started = || introducer(&workspace, CARRIES, 1).unwrap();
    let mut first = started();
    let founding = founded_by(FIRST);
    let card = signed(&founding, 1, FIRST, 2);
    let (answer, taken) = first.registry.register(1, &computer(2), card, Vec::new());
    assert_eq!(answer, Answer::Registered);
    (first.keep)(&taken).unwrap();
    let older = Founding {
        beginning: None,
        ..founded_by(FIRST)
    };
    let entered = enter(&workspace, &text(&older)).unwrap();
    assert_eq!(entered.genesis(), &older.genesis());
    let known = |introducer: &Introducer| -> Vec<Genesis> {
        let networks = introducer.registry.networks();
        networks.map(|network| *network.genesis()).collect()
    };
    let mut both = vec![founding.genesis(), older.genesis()];
    both.sort_unstable();
    let second = started();
    assert_eq!(known(&second), both);
    let whole = Named::Whole(older.genesis());
    assert!(matches!(second.registry.find(&whole, None), Answer::Not(_)));
    let dropped = Taken {
        keep: None,
        drop: vec![founding.genesis()],
    };
    (second.keep)(&dropped).unwrap();
    assert_eq!(known(&started()), [older.genesis()]);
}

#[test]
fn text_no_node_gave_enters_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    assert!(enter(&workspace, "duck://tls-65e87242").is_err());
    assert!(enter(&workspace, "").is_err());
    assert!(workspace.introduced::<Entry>().unwrap().is_empty());
}

#[test]
fn the_key_that_last_went_an_older_builds_way_is_named_in_a_file_of_that_way() {
    let dir = tempfile::tempdir().unwrap();
    let introducer = introducer(&Workspace::at(dir.path()), CARRIES, 1).unwrap();
    let key = header_fixture::key(2);
    let key = commonware_cryptography::Signer::public_key(&key);
    (introducer.older)(Old::Proves, &key);
    let ways = dir.path().join("older-ways");
    let named = std::fs::read_to_string(ways.join("proves")).unwrap();
    assert_eq!(named.trim(), abi::hex(key.as_ref()));
    assert!(!ways.join("links").exists());
}
