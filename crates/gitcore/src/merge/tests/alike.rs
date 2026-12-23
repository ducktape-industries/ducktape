//! What both sides changed alike is merged once, wherever each side's diff places it.
use super::*;

fn both_ways(base: &str, one: &str, other: &str) -> Option<String> {
    let landed = merged(base, one, other);
    assert_eq!(merged(base, other, one), landed);
    landed
}

fn entries(names: &str) -> String {
    let entry = |name: char| format!("{{\n  \"{name}\"\n}},\n");
    names.chars().map(entry).collect()
}

fn sections(names: &str) -> String {
    let section = |name: char| format!("## {name}\n\nAbout {name}.\n\n");
    names.chars().map(section).collect()
}

fn functions(bodies: &[(&str, &str)]) -> String {
    let function = |(name, body): &(&str, &str)| format!("fn {name}() {{\n    {body}\n}}\n\n");
    bodies.iter().map(function).collect()
}

#[test]
fn an_addition_both_sides_made_lands_once() {
    let more = entries("0abd");
    let landed = both_ways(&entries("ad"), &entries("abd"), &more);
    assert_eq!(landed, Some(more));
    let titled = format!("# Title\n\n{}", sections("abc"));
    let landed = both_ways(&sections("ac"), &sections("abc"), &titled);
    assert_eq!(landed, Some(titled));
}

#[test]
fn a_deletion_both_sides_made_is_made_once() {
    let landed = both_ways("a\nx\nx\nx\nb\n", "a\nx\nx\nb\n", "0\na\nx\nx\nb\n");
    assert_eq!(landed.as_deref(), Some("0\na\nx\nx\nb\n"));
}

#[test]
fn an_addition_both_sides_made_conflicts_where_it_meets_an_edit_of_one() {
    let base = functions(&[("a", "one"), ("c", "three")]);
    let added = functions(&[("a", "one"), ("b", "two"), ("c", "three")]);
    let edited = functions(&[("a", "ONE"), ("b", "two"), ("c", "three")]);
    assert_eq!(both_ways(&base, &added, &edited), None);
}

#[test]
fn edits_apart_merge_though_the_sides_line_up_another_way() {
    let base = functions(&[("a", "one"), ("b", "one")]);
    let deleted = functions(&[("b", "one")]);
    let edited = functions(&[("a", "one"), ("b", "two")]);
    let landed = both_ways(&base, &deleted, &edited);
    assert_eq!(landed, Some(functions(&[("b", "two")])));
}

#[test]
fn sides_within_the_cost_of_the_base_are_compared_and_sides_past_twice_it_are_refused() {
    let base = b"a\nb\nc\n";
    let edited = b"A\nb\nc\n";
    let landed = diff3(base, b"a\nb\nc\n1\n2\n", edited, 2);
    assert_eq!(landed, Ok(Some(b"A\nb\nc\n1\n2\n".to_vec())));
    let refused = diff3(base, b"a\nb\nc\n1\n2\n3\n", edited, 2);
    assert_eq!(refused, Err(Error::CapReached));
}

#[test]
fn a_side_that_holds_the_others_change_and_adds_its_own_lines_lands_as_it_is() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = move |bound: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % bound as u64) as usize
    };
    let text =
        |lines: &[&str]| -> String { lines.iter().map(|line| format!("{line}\n")).collect() };
    let mut landed = 0;
    for _ in 0..2000 {
        let mut lines =
            |count: usize| -> Vec<&str> { (0..count).map(|_| ["", "}", "x"][next(3)]).collect() };
        let (base, added) = (lines(12), lines(4));
        let (at, dropped) = (next(9), next(4));
        let mut shared = base.clone();
        shared.splice(at..at + dropped, added);
        let mut more = shared.clone();
        for own in ["one", "two"] {
            more.insert(next(more.len() + 1), own);
        }
        let Some(merge) = merged(&text(&base), &text(&shared), &text(&more)) else {
            continue;
        };
        assert_eq!(merge, text(&more), "{base:?} {shared:?}");
        landed += 1;
    }
    assert!(landed > 0);
}
