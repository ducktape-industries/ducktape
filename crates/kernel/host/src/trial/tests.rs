//! Which names and renames of a roster the kernel can take up, and why it refuses the others.
use abi::HashKind;

use super::*;

fn code() -> BlobId {
    blob::id_of(HashKind::Sha256, &blob::frame("program", b"code").unwrap()).unwrap()
}

fn listed(names: &[&str]) -> Vec<programs::Entry> {
    let entry = |name: &&str| programs::Entry {
        program: (*name).to_owned(),
        code: code(),
        params: Vec::new(),
    };
    names.iter().map(entry).collect()
}

fn due(asked: &[(&str, &str)], running: &[&str], roster: &[&str]) -> (Vec<Rename>, Vec<Rename>) {
    due_among(asked, running, roster, &[])
}

fn due_among(
    asked: &[(&str, &str)],
    running: &[&str],
    roster: &[&str],
    places: &[(&str, &str)],
) -> (Vec<Rename>, Vec<Rename>) {
    let running = running.iter().map(|name| ((*name).to_owned(), code()));
    let (made, unmade) = renames_due(
        pairs(asked),
        &running.collect(),
        &listed(roster),
        &Places::new(pairs(places).into_iter().collect()),
    );
    let refused = unmade.into_iter().map(|(rename, _)| rename).collect();
    (made, refused)
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<Rename> {
    let own = |(from, to): &(&str, &str)| ((*from).to_owned(), (*to).to_owned());
    pairs.iter().map(own).collect()
}

#[test]
fn a_rename_is_due_while_its_old_id_runs_and_the_roster_names_the_new_one_alone() {
    let asked = [("a", "b")];
    assert_eq!(due(&asked, &["a"], &["b"]), (pairs(&asked), Vec::new()));
    let none = (Vec::new(), Vec::new());
    assert_eq!(due(&asked, &["b"], &["b"]), none, "it was made before");
    assert_eq!(due(&asked, &["a"], &["a", "b"]), none, "both are named");
    assert_eq!(due(&asked, &["a"], &[]), none, "neither is named");
}

#[test]
fn a_rename_that_is_due_and_cannot_be_made_is_refused() {
    let onto_one_that_runs = due(&[("a", "b")], &["a", "b"], &["b"]);
    assert_eq!(onto_one_that_runs, (Vec::new(), pairs(&[("a", "b")])));
    let to_no_id = due(&[("a", "b@c")], &["a"], &["b@c"]);
    assert_eq!(to_no_id, (Vec::new(), pairs(&[("a", "b@c")])));
    let two_to_one = [("a", "c"), ("b", "c"), ("d", "e")];
    let refused = pairs(&two_to_one[..2]);
    assert_eq!(
        due(&two_to_one, &["a", "b", "d"], &["c", "e"]),
        (pairs(&[("d", "e")]), refused)
    );
    let one_to_two = [("a", "b"), ("a", "c")];
    assert_eq!(
        due(&one_to_two, &["a"], &["b", "c"]),
        (Vec::new(), pairs(&one_to_two))
    );
}

#[test]
fn a_rename_made_before_is_not_due_again_when_whoever_took_the_old_id_leaves_it() {
    let none = (Vec::new(), Vec::new());
    let once = [("a", "b")];
    let moved = [("a", "a@9"), ("b", "a")];
    assert_eq!(due_among(&once, &["a", "b"], &["b"], &moved), none);
    let on_to_a_third = [("a", "b"), ("a", "d")];
    assert_eq!(
        due_among(&on_to_a_third, &["a", "b"], &["b", "d"], &moved),
        (pairs(&[("a", "d")]), Vec::new())
    );

    let twice = [("a", "c"), ("b", "c")];
    let moved = [("a", "a@9"), ("c", "a")];
    assert_eq!(due_among(&twice, &["b", "c"], &["c"], &moved), none);
    assert_eq!(due_among(&twice, &["a", "b", "c"], &["c"], &moved), none);
}

#[test]
fn a_rename_onto_a_program_that_landed_under_its_own_id_is_refused() {
    let onto = [("a", "b")];
    let landed_beside_a_place = [("b", "b@9"), ("c", "b")];
    assert_eq!(
        due_among(&onto, &["a", "b", "c"], &["b", "c"], &landed_beside_a_place),
        (Vec::new(), pairs(&onto))
    );
}

#[test]
fn a_roster_entry_under_no_id_or_a_name_listed_twice_is_unusable() {
    let names: Vec<String> = unusable(&listed(&["a", "b@c", "d", "a"]))
        .into_iter()
        .map(|(entry, _)| entry.program)
        .collect();
    assert_eq!(names, ["b@c", "a"]);
}
