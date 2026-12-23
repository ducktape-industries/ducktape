//! Diff3 groups retain original-file coordinates, including empty sides.
use super::*;

fn coordinates(base: &[u8], target: &[u8], change: &[u8]) -> Vec<Hunk> {
    let hunks = diff3_marked(base, target, change, 100).unwrap().hunks;
    let placed = |hunk: Hunk| Hunk {
        base_text: Vec::new(),
        target_text: Vec::new(),
        change_text: Vec::new(),
        ..hunk
    };
    hunks.into_iter().map(placed).collect()
}

fn hunk(
    kind: HunkKind,
    base: (usize, usize),
    target: (usize, usize),
    change: (usize, usize),
) -> Hunk {
    let range = |(start, count)| LineRange { start, count };
    Hunk {
        kind,
        base: range(base),
        target: range(target),
        change: range(change),
        base_text: Vec::new(),
        target_text: Vec::new(),
        change_text: Vec::new(),
    }
}

#[test]
fn each_group_holds_its_lines_from_the_base_and_both_sides() {
    let base = b"a\nb\nc\nd\n";
    let target = b"a\nB\nc\nd\n";
    let change = b"a\nBB\nc\nd\nadded\n";
    let hunks = diff3_marked(base, target, change, 100).unwrap().hunks;
    let texts: Vec<_> = hunks
        .iter()
        .map(|hunk| {
            (
                &hunk.base_text[..],
                &hunk.target_text[..],
                &hunk.change_text[..],
            )
        })
        .collect();
    assert_eq!(texts, vec![(&b"b\n"[..], &b"B\n"[..], &b"BB\n"[..])]);
}

#[test]
fn all_groups_retain_original_side_coordinates_after_independent_edits() {
    let base = b"a\nb\nc\nd\ne\nf\ng\nh\ni\n";
    let target = b"extra\na\nb\nc\nD\ne\nf\ng\nH\ni\n";
    let change = b"a\nb\nc\nDD\ne\nf\ng\nHH\ni\n";
    assert_eq!(
        coordinates(base, target, change),
        vec![
            hunk(HunkKind::BothChanged, (4, 1), (5, 1), (4, 1)),
            hunk(HunkKind::BothChanged, (8, 1), (9, 1), (8, 1)),
        ]
    );
}

#[test]
fn empty_ranges_use_the_preceding_line_including_before_the_first() {
    assert_eq!(
        coordinates(b"", b"a\n", b"b\n"),
        vec![hunk(HunkKind::AddAdd, (0, 0), (1, 1), (1, 1)),]
    );
    assert_eq!(
        coordinates(b"a\n", b"x\na\n", b"y\na\n"),
        vec![hunk(HunkKind::AddAdd, (0, 0), (1, 1), (1, 1)),]
    );
    assert_eq!(
        coordinates(b"a\n", b"a\nx\n", b"a\ny\n"),
        vec![hunk(HunkKind::AddAdd, (1, 0), (2, 1), (2, 1)),]
    );
    assert_eq!(
        coordinates(b"a\nb\nc\n", b"a\nc\n", b"a\nB\nc\n"),
        vec![hunk(HunkKind::BothChanged, (2, 1), (1, 0), (2, 1)),]
    );
    assert_eq!(
        coordinates(b"a\nb\nc\n", b"a\nB\nc\n", b"a\nc\n"),
        vec![hunk(HunkKind::BothChanged, (2, 1), (2, 1), (1, 0)),]
    );
}

#[test]
fn touching_edits_are_one_group_and_line_endings_do_not_change_coordinates() {
    assert_eq!(
        coordinates(b"a\nb\nc\nd", b"a\nB\nc\nd", b"a\nb\nC\nd"),
        vec![hunk(HunkKind::BothChanged, (2, 2), (2, 2), (2, 2)),]
    );
    assert_eq!(
        coordinates(b"a\r\nb\r\nc", b"a\r\nB\r\nc", b"a\r\nBB\r\nc"),
        vec![hunk(HunkKind::BothChanged, (2, 1), (2, 1), (2, 1)),]
    );
    assert!(coordinates(b"a\nb\nc\nd\ne", b"A\nb\nc\nd\ne", b"a\nb\nc\nd\nE").is_empty());
    assert!(coordinates(b"a", b"b", b"b").is_empty());
}

#[test]
fn deleted_prefix_and_expanding_replacements_keep_each_side_independent() {
    assert_eq!(
        coordinates(
            b"a\nb\nc\nd\ne\nf\ng\nh\n",
            b"b\nc\nD1\nD2\ne\nf\ng\nH\n",
            b"a\nb\nc\nDD\ne\nf\ng\nHH\n",
        ),
        vec![
            hunk(HunkKind::BothChanged, (4, 1), (3, 2), (4, 1)),
            hunk(HunkKind::BothChanged, (8, 1), (8, 1), (8, 1)),
        ]
    );
}
