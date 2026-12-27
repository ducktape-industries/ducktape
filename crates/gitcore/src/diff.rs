// Tree diff between two trees in the store, Myers line diff, and unified-diff text.

use crate::error::{Error, Result};
use crate::object::{Mode, TreeEntry};
use crate::oid::{Oid, push_decimal};
use crate::store::Objects;
use crate::walk::{tree_at_path, tree_of};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added {
        mode: Mode,
        id: Oid,
    },
    Deleted {
        mode: Mode,
        id: Oid,
    },
    Modified {
        old_mode: Mode,
        new_mode: Mode,
        old: Oid,
        new: Oid,
    },
    ModeChanged {
        old_mode: Mode,
        new_mode: Mode,
        id: Oid,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: Vec<u8>,
    pub kind: ChangeKind,
}

pub fn tree_diff<S: Objects + ?Sized>(
    store: &S,
    old: Option<&Oid>,
    new: Option<&Oid>,
) -> Result<Vec<Change>> {
    let mut out = Vec::new();
    diff_trees(store, old.copied(), new.copied(), &mut Vec::new(), &mut out)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

// What differs at the one file `path` names: its entry is looked up on each side, so the folders
// above it are read and nothing else, however much the two trees differ elsewhere.
pub fn file_diff<S: Objects + ?Sized>(
    store: &S,
    old: Option<&Oid>,
    new: Option<&Oid>,
    path: &[u8],
) -> Result<Option<Change>> {
    let file = |root: Option<&Oid>| -> Result<Option<TreeEntry>> {
        let Some(root) = root else {
            return Ok(None);
        };
        let entry = tree_at_path(store, root, path)?;
        Ok(entry.filter(|entry| !entry.mode.is_directory()))
    };
    let mut at = path.to_vec();
    let mut out = Vec::new();
    match (file(old)?, file(new)?) {
        (None, Some(added)) => add_entry(store, &added, &mut at, &mut out)?,
        (Some(deleted), None) => delete_entry(store, &deleted, &mut at, &mut out)?,
        (Some(before), Some(after)) => diff_entry(store, &before, &after, &mut at, &mut out)?,
        (None, None) => {}
    }
    Ok(out.pop())
}

fn entries_of<S: Objects + ?Sized>(
    store: &S,
    tree: Option<Oid>,
) -> Result<BTreeMap<Vec<u8>, TreeEntry>> {
    let Some(id) = tree else {
        return Ok(BTreeMap::new());
    };
    Ok(tree_of(store, &id)?
        .entries
        .into_iter()
        .map(|entry| (entry.name.clone(), entry))
        .collect())
}

fn diff_trees<S: Objects + ?Sized>(
    store: &S,
    old: Option<Oid>,
    new: Option<Oid>,
    prefix: &mut Vec<u8>,
    out: &mut Vec<Change>,
) -> Result<()> {
    let identical = old.is_some() && old == new;
    if identical {
        return Ok(());
    }
    let old_entries = entries_of(store, old)?;
    let new_entries = entries_of(store, new)?;
    let names: BTreeSet<&Vec<u8>> = old_entries.keys().chain(new_entries.keys()).collect();
    for name in names {
        let base_len = prefix.len();
        if !prefix.is_empty() {
            prefix.push(b'/');
        }
        prefix.extend_from_slice(name);
        match (old_entries.get(name), new_entries.get(name)) {
            (None, Some(added)) => add_entry(store, added, prefix, out)?,
            (Some(deleted), None) => delete_entry(store, deleted, prefix, out)?,
            (Some(before), Some(after)) => diff_entry(store, before, after, prefix, out)?,
            (None, None) => {}
        }
        prefix.truncate(base_len);
    }
    Ok(())
}

fn add_entry<S: Objects + ?Sized>(
    store: &S,
    entry: &TreeEntry,
    prefix: &mut Vec<u8>,
    out: &mut Vec<Change>,
) -> Result<()> {
    if entry.mode.is_directory() {
        return diff_trees(store, None, Some(entry.id), prefix, out);
    }
    out.push(Change {
        path: prefix.clone(),
        kind: ChangeKind::Added {
            mode: entry.mode,
            id: entry.id,
        },
    });
    Ok(())
}

fn delete_entry<S: Objects + ?Sized>(
    store: &S,
    entry: &TreeEntry,
    prefix: &mut Vec<u8>,
    out: &mut Vec<Change>,
) -> Result<()> {
    if entry.mode.is_directory() {
        return diff_trees(store, Some(entry.id), None, prefix, out);
    }
    out.push(Change {
        path: prefix.clone(),
        kind: ChangeKind::Deleted {
            mode: entry.mode,
            id: entry.id,
        },
    });
    Ok(())
}

fn diff_entry<S: Objects + ?Sized>(
    store: &S,
    before: &TreeEntry,
    after: &TreeEntry,
    prefix: &mut Vec<u8>,
    out: &mut Vec<Change>,
) -> Result<()> {
    let unchanged = before.id == after.id && before.mode == after.mode;
    if unchanged {
        return Ok(());
    }
    match (before.mode.is_directory(), after.mode.is_directory()) {
        (true, true) => diff_trees(store, Some(before.id), Some(after.id), prefix, out),
        (true, false) => {
            delete_entry(store, before, prefix, out)?;
            add_entry(store, after, prefix, out)
        }
        (false, true) => {
            delete_entry(store, before, prefix, out)?;
            add_entry(store, after, prefix, out)
        }
        (false, false) => {
            let same_content = before.id == after.id;
            let kind = if same_content {
                ChangeKind::ModeChanged {
                    old_mode: before.mode,
                    new_mode: after.mode,
                    id: before.id,
                }
            } else {
                ChangeKind::Modified {
                    old_mode: before.mode,
                    new_mode: after.mode,
                    old: before.id,
                    new: after.id,
                }
            };
            out.push(Change {
                path: prefix.clone(),
                kind,
            });
            Ok(())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Equal,
    Insert,
    Delete,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub op: Op,
    pub old: Range<usize>,
    pub new: Range<usize>,
}

pub fn split_lines(text: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(rest.len(), |i| i + 1);
        lines.push(&rest[..end]);
        rest = &rest[end..];
    }
    lines
}

pub fn lines(old: &[u8], new: &[u8], max_cost: usize) -> Result<Vec<Hunk>> {
    let a = split_lines(old);
    let b = split_lines(new);
    Ok(coalesce(&myers(&a, &b, max_cost)?.ops))
}

/// The edits that make one text the other, line by line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Edits {
    pub ops: Vec<Op>,
    pub are_the_fewest: bool,
}

pub(crate) fn changed(ops: &[Op]) -> usize {
    ops.iter().filter(|op| **op != Op::Equal).count()
}

pub(crate) fn myers<T: Ord>(a: &[T], b: &[T], max_cost: usize) -> Result<Edits> {
    if let Some(found) = fewest_edits(a, b, max_cost) {
        return Ok(Edits {
            ops: found.ops,
            are_the_fewest: true,
        });
    }
    let ops = edits_between_lines_held_once(a, b, max_cost).ok_or(Error::CapReached)?;
    Ok(Edits {
        ops,
        are_the_fewest: false,
    })
}

/// A shortest edit; `searched` counts what a search found of it, none where one text alone has lines.
pub(crate) struct Found {
    pub ops: Vec<Op>,
    searched: usize,
}

pub(crate) fn fewest_edits<T: PartialEq>(a: &[T], b: &[T], most: usize) -> Option<Found> {
    let head = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[head..], &b[head..]);
    let tail = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (a, b) = (&a[..a.len() - tail], &b[..b.len() - tail]);
    let mut ops = vec![Op::Equal; head];
    let mut searched = 0;
    if a.is_empty() || b.is_empty() {
        ops.extend(std::iter::repeat_n(Op::Delete, a.len()));
        ops.extend(std::iter::repeat_n(Op::Insert, b.len()));
    } else {
        let between = search(a, b, most)?;
        searched = changed(&between);
        ops.extend(between);
    }
    ops.extend(std::iter::repeat_n(Op::Equal, tail));
    Some(Found { ops, searched })
}

pub(crate) fn slid_down<T: PartialEq>(mut ops: Vec<Op>, old: &[T], new: &[T]) -> Vec<Op> {
    let (mut in_old, mut in_new) = (0, 0);
    let (mut run_end, mut stays_until) = (0, 0);
    for at in 0..ops.len() {
        let kind = ops[at];
        let may_slide = kind != Op::Equal && at >= stays_until;
        if may_slide {
            run_end = run_end.max(at);
            while ops.get(run_end) == Some(&kind) {
                run_end += 1;
            }
            let (lines, first) = match kind {
                Op::Insert => (new, in_new),
                _ => (old, in_old),
            };
            let slides =
                ops.get(run_end) == Some(&Op::Equal) && lines[first] == lines[first + run_end - at];
            if slides {
                ops.swap(at, run_end);
            } else {
                let changes = ops[at..].iter().take_while(|op| **op != Op::Equal);
                stays_until = at + changes.count();
            }
        }
        in_old += usize::from(ops[at] != Op::Insert);
        in_new += usize::from(ops[at] != Op::Delete);
    }
    ops
}

fn edits_between_lines_held_once<T: Ord>(a: &[T], b: &[T], max_cost: usize) -> Option<Vec<Op>> {
    let mut steps_left_for_all_parts = max_cost.saturating_mul(max_cost);
    let mut ops = Vec::with_capacity(a.len().max(b.len()));
    let mut from = (0, 0);
    let ends = (a.len(), b.len());
    for (old, new) in longest_run_in_one_order(&held_once(a, b))
        .into_iter()
        .chain([ends])
    {
        let most = steps_left_for_all_parts.isqrt();
        let part = fewest_edits(&a[from.0..old], &b[from.1..new], most)?;
        steps_left_for_all_parts -= part.searched * part.searched;
        ops.extend(part.ops);
        let at_a_shared_line = old < a.len();
        ops.extend(at_a_shared_line.then_some(Op::Equal));
        from = (old + 1, new + 1);
    }
    Some(ops)
}

fn held_once<T: Ord>(a: &[T], b: &[T]) -> Vec<(usize, usize)> {
    let (in_a, in_b) = (places_of_lines_held_once(a), places_of_lines_held_once(b));
    let mut shared: Vec<(usize, usize)> = in_a
        .into_iter()
        .filter_map(|(line, old)| Some((old?, in_b.get(line).copied().flatten()?)))
        .collect();
    shared.sort_unstable();
    shared
}

fn places_of_lines_held_once<T: Ord>(lines: &[T]) -> BTreeMap<&T, Option<usize>> {
    let mut places = BTreeMap::new();
    for (at, line) in lines.iter().enumerate() {
        places
            .entry(line)
            .and_modify(|place| *place = None)
            .or_insert(Some(at));
    }
    places
}

fn longest_run_in_one_order(shared: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut last_of_each_length: Vec<usize> = Vec::new();
    let mut before: Vec<Option<usize>> = Vec::with_capacity(shared.len());
    for (at, (_, new)) in shared.iter().enumerate() {
        let length = last_of_each_length.partition_point(|last| shared[*last].1 < *new);
        before.push(
            length
                .checked_sub(1)
                .map(|shorter| last_of_each_length[shorter]),
        );
        match last_of_each_length.get_mut(length) {
            Some(last) => *last = at,
            None => last_of_each_length.push(at),
        }
    }
    let mut kept: Vec<(usize, usize)> =
        std::iter::successors(last_of_each_length.last().copied(), |at| before[*at])
            .map(|at| shared[at])
            .collect();
    kept.reverse();
    kept
}

fn search<T: PartialEq>(a: &[T], b: &[T], most: usize) -> Option<Vec<Op>> {
    let n = a.len() as isize;
    let m = b.len() as isize;
    let max = n + m;
    let offset = (max + 1) as usize;
    let mut v = vec![0isize; 2 * offset + 1];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    for d in 0..=max {
        let over_cost = d as usize > most;
        if over_cost {
            return None;
        }
        let low = (offset as isize - d) as usize;
        let high = (offset as isize + d) as usize;
        trace.push(v[low..=high].to_vec());
        let mut k = -d;
        while k <= d {
            let index = (k + offset as isize) as usize;
            let down = k == -d || (k != d && v[index - 1] < v[index + 1]);
            let mut x = if down { v[index + 1] } else { v[index - 1] + 1 };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[index] = x;
            let reached_end = x >= n && y >= m;
            if reached_end {
                return Some(backtrack(&trace, n, m));
            }
            k += 2;
        }
    }
    None
}

fn backtrack(trace: &[Vec<isize>], n: isize, m: isize) -> Vec<Op> {
    let mut ops = Vec::new();
    let mut x = n;
    let mut y = m;
    for (d, v) in trace.iter().enumerate().rev() {
        let d = d as isize;
        let at = |k: isize| v[(k + d) as usize];
        let k = x - y;
        let start = d == 0;
        if start {
            while x > 0 && y > 0 {
                ops.push(Op::Equal);
                x -= 1;
                y -= 1;
            }
            break;
        }
        let down = k == -d || (k != d && at(k - 1) < at(k + 1));
        let prev_k = if down { k + 1 } else { k - 1 };
        let prev_x = at(prev_k);
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            ops.push(Op::Equal);
            x -= 1;
            y -= 1;
        }
        ops.push(if down { Op::Insert } else { Op::Delete });
        x = prev_x;
        y = prev_y;
    }
    ops.reverse();
    ops
}

fn coalesce(ops: &[Op]) -> Vec<Hunk> {
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut old = 0;
    let mut new = 0;
    for op in ops {
        let (old_step, new_step) = match op {
            Op::Equal => (1, 1),
            Op::Insert => (0, 1),
            Op::Delete => (1, 0),
        };
        let extends_last = hunks.last().is_some_and(|last| last.op == *op);
        if extends_last {
            let last = hunks.last_mut().expect("checked above");
            last.old.end += old_step;
            last.new.end += new_step;
        } else {
            hunks.push(Hunk {
                op: *op,
                old: old..old + old_step,
                new: new..new + new_step,
            });
        }
        old += old_step;
        new += new_step;
    }
    hunks
}

struct LineOp {
    op: Op,
    old_index: usize,
    new_index: usize,
}

fn line_ops(ops: &[Op]) -> Vec<LineOp> {
    let mut old_index = 0;
    let mut new_index = 0;
    let mut out = Vec::with_capacity(ops.len());
    for op in ops {
        out.push(LineOp {
            op: *op,
            old_index,
            new_index,
        });
        match op {
            Op::Equal => {
                old_index += 1;
                new_index += 1;
            }
            Op::Insert => new_index += 1,
            Op::Delete => old_index += 1,
        }
    }
    out
}

pub fn unified(old: &[u8], new: &[u8], context: usize, max_cost: usize) -> Result<Vec<u8>> {
    let a = split_lines(old);
    let b = split_lines(new);
    let ops = line_ops(&myers(&a, &b, max_cost)?.ops);
    let changes: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, op)| op.op != Op::Equal)
        .map(|(index, _)| index)
        .collect();
    let mut out = Vec::new();
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for change in changes {
        let joins_last = groups
            .last()
            .is_some_and(|(_, last)| change - last - 1 <= 2 * context);
        if joins_last {
            groups.last_mut().expect("checked above").1 = change;
        } else {
            groups.push((change, change));
        }
    }
    for (first, last) in groups {
        let start = first.saturating_sub(context);
        let end = (last + context + 1).min(ops.len());
        let window = &ops[start..end];
        let old_count = window.iter().filter(|op| op.op != Op::Insert).count();
        let new_count = window.iter().filter(|op| op.op != Op::Delete).count();
        out.extend_from_slice(b"@@ -");
        push_range(&mut out, window[0].old_index, old_count);
        out.extend_from_slice(b" +");
        push_range(&mut out, window[0].new_index, new_count);
        out.extend_from_slice(b" @@\n");
        for op in window {
            let (marker, line) = match op.op {
                Op::Equal => (b' ', a[op.old_index]),
                Op::Delete => (b'-', a[op.old_index]),
                Op::Insert => (b'+', b[op.new_index]),
            };
            out.push(marker);
            out.extend_from_slice(line);
            let unterminated = !line.ends_with(b"\n");
            if unterminated {
                out.extend_from_slice(b"\n\\ No newline at end of file\n");
            }
        }
    }
    Ok(out)
}

fn push_range(out: &mut Vec<u8>, start: usize, count: usize) {
    match count {
        0 => {
            push_decimal(out, start as u64);
            out.extend_from_slice(b",0");
        }
        1 => push_decimal(out, start as u64 + 1),
        _ => {
            push_decimal(out, start as u64 + 1);
            out.push(b',');
            push_decimal(out, count as u64);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn myers_edit_scripts() {
        assert_eq!(myers(b"abc", b"abc", 10).unwrap().ops, [Op::Equal; 3]);
        assert_eq!(changed(&myers(b"abcabba", b"cbabac", 10).unwrap().ops), 5);
        assert_eq!(myers(b"", b"ab", 10).unwrap().ops, [Op::Insert, Op::Insert]);
        assert_eq!(myers(b"ab", b"", 10).unwrap().ops, [Op::Delete, Op::Delete]);
        assert_eq!(myers::<u8>(b"", b"", 10).unwrap().ops, Vec::<Op>::new());
        assert_eq!(myers(b"abcd", b"xbcy", 1), Err(Error::CapReached));
    }

    #[test]
    fn one_sided_edits_are_not_searched() {
        let long: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        assert_eq!(myers(b"", &long, 0).unwrap().ops, vec![Op::Insert; 5000]);
        assert_eq!(myers(&long, b"", 0).unwrap().ops, vec![Op::Delete; 5000]);
        let mut grown = b"ab".to_vec();
        grown.extend_from_slice(&long);
        grown.extend_from_slice(b"cd");
        let mut expected = vec![Op::Equal; 2];
        expected.extend(vec![Op::Insert; 5000]);
        expected.extend(vec![Op::Equal; 2]);
        assert_eq!(myers(b"abcd", &grown, 0).unwrap().ops, expected);
        assert_eq!(
            myers(b"abXcdYef", b"abPcdQef", 10).unwrap().ops,
            [
                Op::Equal,
                Op::Equal,
                Op::Delete,
                Op::Insert,
                Op::Equal,
                Op::Equal,
                Op::Delete,
                Op::Insert,
                Op::Equal,
                Op::Equal
            ]
        );
        assert_eq!(myers(b"abXcdYef", b"abPcdQef", 1), Err(Error::CapReached));
    }

    #[test]
    fn texts_far_apart_are_searched_between_the_lines_they_share() {
        let part = |n: usize, line: &str| format!("name {n}\n{line}\n\n");
        let old: String = (0..400).map(|n| part(n, "version 1")).collect();
        let new: String = (0..400).map(|n| part(n, "version 2")).collect();
        let (a, b) = (split_lines(old.as_bytes()), split_lines(new.as_bytes()));
        assert_eq!(search(&a, &b, 60), None);
        let Edits { ops, .. } = myers(&a, &b, 60).unwrap();
        let of_one_part = [Op::Equal, Op::Delete, Op::Insert, Op::Equal];
        assert_eq!(ops, of_one_part.repeat(400));
        assert_eq!(myers(&a, &b, 30), Err(Error::CapReached));
    }

    #[test]
    fn a_run_slides_past_lines_equal_to_its_own_and_takes_the_next_run_along() {
        use Op::{Delete, Equal, Insert};
        let slid = |old: &[u8], new: &[u8], ops: &[Op]| slid_down(ops.to_vec(), old, new);
        let added = slid(b"xx", b"xxx", &[Insert, Equal, Equal]);
        assert_eq!(added, [Equal, Equal, Insert]);
        let taken_out = slid(b"abab", b"ab", &[Delete, Delete, Equal, Equal]);
        assert_eq!(taken_out, [Equal, Equal, Delete, Delete]);
        let two_runs = slid(b"aac", b"aaaac", &[Insert, Equal, Insert, Equal, Equal]);
        assert_eq!(two_runs, [Equal, Equal, Insert, Insert, Equal]);
        let written_over = [Delete, Insert, Equal];
        assert_eq!(slid(b"ab", b"bb", &written_over), written_over);
    }

    #[test]
    fn a_line_that_moved_is_no_place_to_split_at() {
        assert_eq!(
            longest_run_in_one_order(&held_once(b"abcde", b"bcdea")),
            [(1, 0), (2, 1), (3, 2), (4, 3)]
        );
        assert!(held_once(b"aab", b"abb").is_empty());
    }

    #[test]
    fn trimming_and_sliding_keep_the_plain_search_answer() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |bound: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % bound
        };
        for _ in 0..2000 {
            let mut text = || -> Vec<u8> { (0..next(12)).map(|_| b'a' + next(3) as u8).collect() };
            let (a, b) = (text(), text());
            let cost = next(14) as usize;
            let plain = search(&a, &b, cost);
            let trimmed = myers(&a, &b, cost);
            let Ok(Edits { ops, .. }) = trimmed else {
                assert!(plain.is_none(), "{a:?} {b:?} {cost}");
                continue;
            };
            let ops = slid_down(ops, &a, &b);
            let (mut i, mut j) = (0, 0);
            for op in &ops {
                match op {
                    Op::Equal => {
                        assert_eq!(a[i], b[j]);
                        (i, j) = (i + 1, j + 1);
                    }
                    Op::Insert => j += 1,
                    Op::Delete => i += 1,
                }
            }
            assert_eq!((i, j), (a.len(), b.len()));
            match plain {
                Some(plain) => assert_eq!(changed(&ops), changed(&plain), "{a:?} {b:?}"),
                None => assert!(changed(&ops) > cost, "{a:?} {b:?} {cost}"),
            }
        }
    }

    #[test]
    fn edit_script_replays_old_into_new() {
        let old = b"the quick brown fox jumps";
        let new = b"a quick red fox leaps high";
        let ops = myers(old, new, 100).unwrap().ops;
        let mut rebuilt = Vec::new();
        let mut i = 0;
        let mut j = 0;
        for op in ops {
            match op {
                Op::Equal => {
                    assert_eq!(old[i], new[j]);
                    rebuilt.push(old[i]);
                    i += 1;
                    j += 1;
                }
                Op::Insert => {
                    rebuilt.push(new[j]);
                    j += 1;
                }
                Op::Delete => i += 1,
            }
        }
        assert_eq!(rebuilt, new);
    }

    #[test]
    fn split_keeps_newlines_and_last_partial_line() {
        assert_eq!(split_lines(b"a\nb\nc"), [&b"a\n"[..], b"b\n", b"c"]);
        assert_eq!(split_lines(b"a\n"), [&b"a\n"[..]]);
        assert!(split_lines(b"").is_empty());
    }
}
