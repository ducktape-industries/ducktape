// The 3-way merge a squash takes: trees merged where the sides differ, a file both sides changed merged line by line (diff3), every clash named by its path.

use crate::diff::{Op, changed, fewest_edits, myers, slid_down, split_lines};
use crate::error::{Error, Result};
use crate::object::{Kind, Mode, Object, Tree, TreeEntry};
use crate::oid::{Hash, Oid};
use crate::store::{Link, Objects, load_kind};
use crate::walk::{ReadOnce, commit_of, merge_bases, tree_of};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clash {
    // both sides changed the same lines, or lines next to each other
    Lines,
    // the edits are too long or too interleaved to search within the cost a line merge is held to
    Searched,
    // both sides changed a file that holds a NUL
    Binary,
    // both sides changed its mode, differently
    Mode,
    // one side deleted it and the other changed it
    Deleted,
    // changed on both sides, and not as two files: a directory against a file, a symlink, a gitlink
    Kind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub path: Vec<u8>,
    pub clash: Clash,
    pub hunks: Vec<Hunk>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineRange {
    pub start: usize,
    pub count: usize,
}

impl From<Range<usize>> for LineRange {
    fn from(range: Range<usize>) -> Self {
        Self {
            start: range.start + usize::from(!range.is_empty()),
            count: range.len(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkKind {
    BothChanged,
    AddAdd,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub kind: HunkKind,
    pub base: LineRange,
    pub target: LineRange,
    pub change: LineRange,
    pub base_text: Vec<u8>,
    pub target_text: Vec<u8>,
    pub change_text: Vec<u8>,
}

// The merged root tree and the objects it adds; it stands only when `conflicts` is empty.
#[derive(Clone, Debug)]
pub struct Merge {
    pub tree: Oid,
    pub objects: BTreeMap<Oid, Object>,
    pub conflicts: Vec<Conflict>,
}

/// How far a merge may look: commits walked for a base, edits searched in one file.
#[derive(Clone, Copy, Debug)]
pub struct Reach {
    pub walk: usize,
    pub lines: usize,
}

/// The tree a merge starts from, over the store it reads: one common ancestor's, or several merged.
pub struct Base<'a, S: ?Sized> {
    store: &'a S,
    pub tree: Oid,
    made: BTreeMap<Oid, Object>,
}

impl<S: Objects + ?Sized> Objects for Base<'_, S> {
    fn get(&self, id: &Oid) -> Result<Option<Object>> {
        match self.made.get(id) {
            Some(made) => Ok(Some(made.clone())),
            None => self.store.get(id),
        }
    }

    fn has(&self, id: &Oid) -> Result<bool> {
        Ok(self.made.contains_key(id) || self.store.has(id)?)
    }

    fn link(&self, id: &Oid) -> Result<Option<Link>> {
        match self.made.get(id) {
            Some(made) => Link::of(made, id.hash()).map(Some),
            None => self.store.link(id),
        }
    }
}

impl<'a, S: Objects + ?Sized> Base<'a, S> {
    pub fn of(store: &'a S, bases: &[Oid], reach: Reach) -> Result<Option<Base<'a, S>>> {
        let Some(first) = bases.first() else {
            return Ok(None);
        };
        let mut folding = Folding {
            history: ReadOnce::of(store),
            reach,
            base: Base {
                store,
                tree: commit_of(store, first)?.tree,
                made: BTreeMap::new(),
            },
            folded: BTreeMap::from([(Vec::new(), None)]),
        };
        let mut left = vec![folding.fold_of(bases)?];
        while let Some(fold) = left.pop() {
            match folding.not_folded_yet(&fold) {
                Some(older) => {
                    let older = folding.fold_of(&older)?;
                    left.extend([fold, older]);
                }
                None => folding.fold(fold)?,
            }
        }
        Ok(Some(folding.base))
    }

    pub fn merge(&self, ours: &Oid, theirs: &Oid, reach: Reach) -> Result<Merge> {
        trees(self, Some(&self.tree), ours, theirs, reach.lines)
    }
}

/// Common ancestors to merge by age, each younger one with the older ones it shares with those before it.
struct Fold {
    of: Vec<Oid>,
    oldest: Oid,
    others: Vec<(Oid, Vec<Oid>)>,
}

/// Common ancestors merged into one tree, and first, by the same rule, the older ones each merge starts from.
struct Folding<'a, S: ?Sized> {
    history: ReadOnce<&'a S>,
    reach: Reach,
    base: Base<'a, S>,
    folded: BTreeMap<Vec<Oid>, Option<Oid>>,
}

impl<S: Objects + ?Sized> Folding<'_, S> {
    fn fold_of(&self, ancestors: &[Oid]) -> Result<Fold> {
        let mut by_age = BTreeSet::new();
        for id in ancestors {
            by_age.insert((commit_of(&self.history, id)?.time, *id));
        }
        let by_age: Vec<Oid> = by_age.into_iter().map(|(_, id)| id).collect();
        let mut others = Vec::new();
        for (before, id) in by_age.iter().enumerate().skip(1) {
            let shared = merge_bases(&self.history, &by_age[..before], id, self.reach.walk)?;
            others.push((*id, shared));
        }
        let walked_too_far = self.history.links_read() > self.reach.walk;
        if walked_too_far {
            return Err(Error::CapReached);
        }
        Ok(Fold {
            of: ancestors.to_vec(),
            oldest: by_age[0],
            others,
        })
    }

    fn not_folded_yet(&self, fold: &Fold) -> Option<Vec<Oid>> {
        let mut older = fold.others.iter().map(|(_, shared)| shared);
        older
            .find(|shared| !self.folded.contains_key(*shared))
            .cloned()
    }

    fn fold(&mut self, fold: Fold) -> Result<()> {
        self.base.tree = commit_of(&self.history, &fold.oldest)?.tree;
        for (brought_by, shared) in fold.others {
            let theirs = commit_of(&self.history, &brought_by)?.tree;
            let merge = merged_trees(
                &self.base,
                self.folded[&shared].as_ref(),
                (&self.base.tree, &theirs),
                self.reach.lines,
                Unsettled::AsInTheBase { brought_by },
            )?;
            self.base.tree = merge.tree;
            self.base.made.extend(merge.objects);
        }
        self.folded.insert(fold.of, Some(self.base.tree));
        Ok(())
    }
}

// Merges `theirs` onto `ours` from `base` (none: the empty tree). Only trees that differ on
// both sides are read; every conflict over the whole walk is gathered.
pub fn trees<S: Objects + ?Sized>(
    store: &S,
    base: Option<&Oid>,
    ours: &Oid,
    theirs: &Oid,
    max_cost: usize,
) -> Result<Merge> {
    merged_trees(store, base, (ours, theirs), max_cost, Unsettled::AsInOurs)
}

/// What stands in the merged tree where the two sides clash.
#[derive(Clone, Copy)]
enum Unsettled {
    /// ours, and of lines both sides whole between markers, for someone to settle
    AsInOurs,
    /// what stood before, and of lines only what differs between markers of this merge's own
    AsInTheBase { brought_by: Oid },
}

fn merged_trees<S: Objects + ?Sized>(
    store: &S,
    base: Option<&Oid>,
    (ours, theirs): (&Oid, &Oid),
    max_cost: usize,
    unsettled: Unsettled,
) -> Result<Merge> {
    let mut merging = Merging {
        store,
        hash: ours.hash(),
        max_cost,
        unsettled,
        objects: BTreeMap::new(),
        conflicts: Vec::new(),
    };
    let root = merging.tree(&mut Vec::new(), base.copied(), Some(*ours), Some(*theirs))?;
    let tree = match root {
        Some(tree) => tree,
        None => merging.keep(Kind::Tree, Vec::new())?,
    };
    Ok(Merge {
        tree,
        objects: merging.objects,
        conflicts: merging.conflicts,
    })
}

type Entry = (Mode, Oid);

struct Merging<'a, S: ?Sized> {
    store: &'a S,
    hash: Hash,
    max_cost: usize,
    unsettled: Unsettled,
    objects: BTreeMap<Oid, Object>,
    conflicts: Vec<Conflict>,
}

impl<S: Objects + ?Sized> Merging<'_, S> {
    fn keep(&mut self, kind: Kind, body: Vec<u8>) -> Result<Oid> {
        let object = Object::new(kind, body);
        let id = object.id(self.hash)?;
        self.objects.insert(id, object);
        Ok(id)
    }

    fn clash(&mut self, path: &[u8], clash: Clash) {
        self.conflicts.push(Conflict {
            path: path.to_vec(),
            clash,
            hunks: Vec::new(),
        });
    }

    fn stands_unsettled(&self, base: Option<Entry>, ours: Option<Entry>) -> Option<Entry> {
        match self.unsettled {
            Unsettled::AsInOurs => ours,
            Unsettled::AsInTheBase { .. } => base,
        }
    }

    fn entries(&self, tree: Option<Oid>) -> Result<BTreeMap<Vec<u8>, Entry>> {
        let Some(id) = tree else {
            return Ok(BTreeMap::new());
        };
        let entries = tree_of(self.store, &id)?.entries;
        Ok(entries
            .into_iter()
            .map(|entry| (entry.name, (entry.mode, entry.id)))
            .collect())
    }

    fn tree(
        &mut self,
        path: &mut Vec<u8>,
        base: Option<Oid>,
        ours: Option<Oid>,
        theirs: Option<Oid>,
    ) -> Result<Option<Oid>> {
        if theirs == base {
            return Ok(ours);
        }
        if ours == base || ours == theirs {
            return Ok(theirs);
        }
        let base = self.entries(base)?;
        let ours = self.entries(ours)?;
        let theirs = self.entries(theirs)?;
        let names: BTreeSet<&Vec<u8>> = base
            .keys()
            .chain(ours.keys())
            .chain(theirs.keys())
            .collect();
        let mut entries = Vec::new();
        for name in names {
            let at = path.len();
            if at > 0 {
                path.push(b'/');
            }
            path.extend_from_slice(name);
            let sides = [base.get(name), ours.get(name), theirs.get(name)].map(|e| e.copied());
            let merged = self.entry(path, sides)?;
            path.truncate(at);
            if let Some((mode, id)) = merged {
                entries.push(TreeEntry {
                    mode,
                    name: name.clone(),
                    id,
                });
            }
        }
        if entries.is_empty() {
            return Ok(None);
        }
        let body = Tree { entries }.serialize();
        self.keep(Kind::Tree, body).map(Some)
    }

    fn entry(
        &mut self,
        path: &mut Vec<u8>,
        [base, ours, theirs]: [Option<Entry>; 3],
    ) -> Result<Option<Entry>> {
        if theirs == base {
            return Ok(ours);
        }
        if ours == base || ours == theirs {
            return Ok(theirs);
        }
        let (Some(our), Some(their)) = (ours, theirs) else {
            self.clash(path, Clash::Deleted);
            return Ok(self.stands_unsettled(base, ours));
        };
        if our.0.is_directory() && their.0.is_directory() {
            let base = base
                .filter(|(mode, _)| mode.is_directory())
                .map(|(_, id)| id);
            let tree = self.tree(path, base, Some(our.1), Some(their.1))?;
            return Ok(tree.map(|id| (Mode::Directory, id)));
        }
        let files =
            our.0.is_file() && their.0.is_file() && base.is_none_or(|(mode, _)| mode.is_file());
        if !files {
            self.clash(path, Clash::Kind);
            return Ok(self.stands_unsettled(base, ours));
        }
        self.file(path, base, our, their)
    }

    fn file(
        &mut self,
        path: &[u8],
        base: Option<Entry>,
        ours: Entry,
        theirs: Entry,
    ) -> Result<Option<Entry>> {
        let settled = settle_one_sided_change(base.map(|(mode, _)| mode), ours.0, theirs.0);
        let mode = match (settled, self.unsettled) {
            (Some(mode), _) => mode,
            (None, Unsettled::AsInTheBase { .. }) => ours.0,
            (None, Unsettled::AsInOurs) => {
                self.clash(path, Clash::Mode);
                return Ok(Some(ours));
            }
        };
        let base_id = base.map(|(_, id)| id);
        let id = match settle_one_sided_change(base_id, ours.1, theirs.1) {
            Some(id) => id,
            None => match self.lines(path, base_id, ours.1, theirs.1)? {
                Some(id) => id,
                None => return Ok(self.stands_unsettled(base, Some(ours))),
            },
        };
        Ok(Some((mode, id)))
    }

    fn lines(
        &mut self,
        path: &[u8],
        base: Option<Oid>,
        ours: Oid,
        theirs: Oid,
    ) -> Result<Option<Oid>> {
        let base = match base {
            Some(id) => self.blob(&id)?,
            None => Vec::new(),
        };
        let (ours, theirs) = (self.blob(&ours)?, self.blob(&theirs)?);
        if [&base, &ours, &theirs]
            .iter()
            .any(|bytes| bytes.contains(&0))
        {
            self.clash(path, Clash::Binary);
            return Ok(None);
        }
        match merged_lines(&base, &ours, &theirs, self.max_cost, self.unsettled) {
            Ok(merged) => {
                if !merged.hunks.is_empty() {
                    self.conflicts.push(Conflict {
                        path: path.to_vec(),
                        clash: Clash::Lines,
                        hunks: merged.hunks,
                    });
                }
                self.keep(Kind::Blob, merged.text).map(Some)
            }
            Err(Error::CapReached) => {
                self.clash(path, Clash::Searched);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn blob(&self, id: &Oid) -> Result<Vec<u8>> {
        Ok(load_kind(self.store, id, Kind::Blob)?.body)
    }
}

fn settle_one_sided_change<T: PartialEq + Copy>(base: Option<T>, ours: T, theirs: T) -> Option<T> {
    if ours == theirs || base == Some(theirs) {
        return Some(ours);
    }
    if base == Some(ours) {
        return Some(theirs);
    }
    None
}

// A line of the base that both sides kept, by its place in each file.
#[derive(Clone, Copy)]
struct Kept {
    base: usize,
    ours: usize,
    theirs: usize,
}

struct Gap {
    base: Range<usize>,
    ours: Range<usize>,
    theirs: Range<usize>,
}

fn whole_files(base: usize, ours: usize, theirs: usize) -> Gap {
    Gap {
        base: 0..base,
        ours: 0..ours,
        theirs: 0..theirs,
    }
}

fn kept_at(ops: &[Op]) -> Vec<Option<usize>> {
    let mut places = Vec::new();
    let mut at = 0;
    for op in ops {
        match op {
            Op::Equal => places.push(Some(at)),
            Op::Delete => places.push(None),
            Op::Insert => {}
        }
        at += usize::from(*op != Op::Delete);
    }
    places
}

fn added(ops: &[Op]) -> Vec<bool> {
    let of_the_new_text = ops.iter().filter(|op| **op != Op::Delete);
    of_the_new_text.map(|op| *op == Op::Insert).collect()
}

fn gaps_between(kept: &[Kept], within: &Gap) -> Vec<Gap> {
    let mut gaps = Vec::new();
    let mut from = [within.base.start, within.ours.start, within.theirs.start];
    let end = Kept {
        base: within.base.end,
        ours: within.ours.end,
        theirs: within.theirs.end,
    };
    for line in kept.iter().chain([&end]) {
        gaps.push(Gap {
            base: from[0]..line.base,
            ours: from[1]..line.ours,
            theirs: from[2]..line.theirs,
        });
        from = [line.base + 1, line.ours + 1, line.theirs + 1];
    }
    gaps
}

/// The two sides of a merge lined up with each other, beside what each added to the base.
struct Across<'a> {
    base: &'a [&'a [u8]],
    ours: &'a [&'a [u8]],
    theirs: &'a [&'a [u8]],
    added_by_ours: Vec<bool>,
    added_by_theirs: Vec<bool>,
    in_theirs: Vec<Option<usize>>,
    in_theirs_alone: Vec<bool>,
    is_the_shortest: bool,
    max_cost: usize,
}

impl Across<'_> {
    fn lines_up(&self, line: &Kept) -> bool {
        self.in_theirs[line.ours] == Some(line.theirs)
    }

    fn both_added_a_new_line(&self, ours: usize, gap: &Gap) -> bool {
        let Some(theirs) = self.in_theirs[ours] else {
            return false;
        };
        let both_added_it = self.added_by_ours[ours] && self.added_by_theirs[theirs];
        let elsewhere = !gap.theirs.contains(&theirs);
        both_added_it && elsewhere && !self.base.contains(&self.ours[ours])
    }

    fn shows_a_change_both_made(&self, gap: &Gap) -> bool {
        let before = &self.base[gap.base.clone()];
        let ours_changed = self.ours[gap.ours.clone()] != *before;
        let theirs_changed = self.theirs[gap.theirs.clone()] != *before;
        let mut held_by_theirs = self.in_theirs[gap.ours.clone()].iter();
        let theirs_has_all_of_ours = held_by_theirs.all(Option::is_some);
        let ours_has_all_of_theirs = !self.in_theirs_alone[gap.theirs.clone()].contains(&true);
        (ours_changed && theirs_has_all_of_ours)
            || (theirs_changed && ours_has_all_of_theirs)
            || (gap.ours.clone()).any(|ours| self.both_added_a_new_line(ours, gap))
    }

    fn is_shorter_than_through(&self, gaps: &[Gap], stretch: &Gap) -> bool {
        if !self.is_the_shortest {
            return true;
        }
        let in_ours_alone = self.in_theirs[stretch.ours.clone()].iter();
        let in_theirs_alone = self.in_theirs_alone[stretch.theirs.clone()].iter();
        let mut edits_left = in_ours_alone.filter(|theirs| theirs.is_none()).count()
            + in_theirs_alone.filter(|alone| **alone).count();
        for gap in gaps {
            let (ours, theirs) = (gap.ours.clone(), gap.theirs.clone());
            let most = edits_left.min(self.max_cost);
            let left = fewest_edits(&self.ours[ours], &self.theirs[theirs], most)
                .and_then(|found| edits_left.checked_sub(changed(&found.ops)));
            let Some(left) = left else {
                return true;
            };
            edits_left = left;
        }
        false
    }

    fn kept_lines_that_pass_a_change_both_made(&self, kept: &[Kept]) -> BTreeSet<usize> {
        let files = whole_files(self.base.len(), self.ours.len(), self.theirs.len());
        let (lined_up, others): (Vec<Kept>, Vec<Kept>) =
            kept.iter().partition(|line| self.lines_up(line));
        let mut others = others.into_iter().peekable();
        let mut passing = BTreeSet::new();
        for stretch in gaps_between(&lined_up, &files) {
            let next_here = || others.next_if(|line| line.base < stretch.base.end);
            let here: Vec<Kept> = std::iter::from_fn(next_here).collect();
            if here.is_empty() {
                continue;
            }
            let gaps = gaps_between(&here, &stretch);
            let passes = gaps.iter().any(|gap| self.shows_a_change_both_made(gap))
                && self.is_shorter_than_through(&gaps, &stretch);
            if passes {
                passing.extend(here.iter().map(|line| line.base));
            }
        }
        passing
    }
}

fn lines_both_sides_kept(
    base: &[&[u8]],
    ours: &[&[u8]],
    theirs: &[&[u8]],
    max_cost: usize,
) -> Result<Vec<Kept>> {
    let to_ours = slid_down(myers(base, ours, max_cost)?.ops, base, ours);
    let to_theirs = slid_down(myers(base, theirs, max_cost)?.ops, base, theirs);
    let max_cost = max_cost.saturating_mul(2);
    let edits = myers(ours, theirs, max_cost)?;
    let across = Across {
        base,
        ours,
        theirs,
        added_by_ours: added(&to_ours),
        added_by_theirs: added(&to_theirs),
        in_theirs: kept_at(&edits.ops),
        in_theirs_alone: added(&edits.ops),
        is_the_shortest: edits.are_the_fewest,
        max_cost,
    };
    let mut kept: Vec<Kept> = kept_at(&to_ours)
        .into_iter()
        .zip(kept_at(&to_theirs))
        .enumerate()
        .filter_map(|(base, (ours, theirs))| {
            Some(Kept {
                base,
                ours: ours?,
                theirs: theirs?,
            })
        })
        .collect();
    let give_way = across.kept_lines_that_pass_a_change_both_made(&kept);
    kept.retain(|line| !give_way.contains(&line.base));
    Ok(kept)
}

pub fn diff3(base: &[u8], ours: &[u8], theirs: &[u8], max_cost: usize) -> Result<Option<Vec<u8>>> {
    let merged = diff3_marked(base, ours, theirs, max_cost)?;
    Ok((merged.hunks.is_empty()).then_some(merged.text))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marked {
    pub text: Vec<u8>,
    pub hunks: Vec<Hunk>,
}

pub fn diff3_marked(base: &[u8], ours: &[u8], theirs: &[u8], max_cost: usize) -> Result<Marked> {
    merged_lines(base, ours, theirs, max_cost, Unsettled::AsInOurs)
}

fn merged_lines(
    base: &[u8],
    ours: &[u8],
    theirs: &[u8],
    max_cost: usize,
    unsettled: Unsettled,
) -> Result<Marked> {
    let base = split_lines(base);
    let our_lines = split_lines(ours);
    let their_lines = split_lines(theirs);
    let kept = lines_both_sides_kept(&base, &our_lines, &their_lines, max_cost)?;
    let mut merged = Vec::new();
    let mut hunks = Vec::new();
    let whole = whole_files(base.len(), our_lines.len(), their_lines.len());
    for gap in gaps_between(&kept, &whole) {
        let before = &base[gap.base.clone()];
        let ours = &our_lines[gap.ours.clone()];
        let theirs = &their_lines[gap.theirs.clone()];
        match settle_one_sided_change(Some(before), ours, theirs) {
            Some(lines) => merged.extend(lines.concat()),
            None => {
                let kind = if before.is_empty() {
                    HunkKind::AddAdd
                } else {
                    HunkKind::BothChanged
                };
                merged.extend(marked(ours, theirs, max_cost, unsettled)?);
                hunks.push(Hunk {
                    kind,
                    base: gap.base.clone().into(),
                    target: gap.ours.into(),
                    change: gap.theirs.into(),
                    base_text: before.concat(),
                    target_text: ours.concat(),
                    change_text: theirs.concat(),
                });
            }
        }
        let kept_line = base[gap.base.end..].iter().take(1);
        merged.extend(kept_line.copied().flatten());
    }
    Ok(Marked {
        text: merged,
        hunks,
    })
}

fn marked(
    ours: &[&[u8]],
    theirs: &[&[u8]],
    max_cost: usize,
    unsettled: Unsettled,
) -> Result<Vec<u8>> {
    match unsettled {
        Unsettled::AsInOurs => Ok(between_markers(("ours", ours), ("theirs", theirs))),
        Unsettled::AsInTheBase { brought_by } => {
            marked_where_they_differ(ours, theirs, max_cost, &brought_by.to_hex())
        }
    }
}

fn marked_where_they_differ(
    ours: &[&[u8]],
    theirs: &[&[u8]],
    max_cost: usize,
    brought_by: &str,
) -> Result<Vec<u8>> {
    let across = myers(ours, theirs, max_cost.saturating_mul(2))?.ops;
    let kept: Vec<Kept> = kept_at(&across)
        .into_iter()
        .enumerate()
        .filter_map(|(ours, theirs)| {
            Some(Kept {
                base: ours,
                ours,
                theirs: theirs?,
            })
        })
        .collect();
    let before = format!("before {brought_by}");
    let mut text = Vec::new();
    for gap in gaps_between(&kept, &whole_files(ours.len(), ours.len(), theirs.len())) {
        let kept_line = ours.get(gap.ours.end).copied();
        let (one, other) = (&ours[gap.ours], &theirs[gap.theirs]);
        match one == other {
            true => text.extend(one.concat()),
            false => text.extend(between_markers((&before, one), (brought_by, other))),
        }
        text.extend_from_slice(kept_line.unwrap_or_default());
    }
    Ok(text)
}

fn between_markers((one, ours): (&str, &[&[u8]]), (other, theirs): (&str, &[&[u8]])) -> Vec<u8> {
    let mut text = format!("<<<<<<< {one}\n").into_bytes();
    push_closed_lines(&mut text, ours.concat());
    text.extend_from_slice(b"=======\n");
    push_closed_lines(&mut text, theirs.concat());
    text.extend_from_slice(format!(">>>>>>> {other}\n").as_bytes());
    text
}

fn push_closed_lines(text: &mut Vec<u8>, lines: Vec<u8>) {
    let last_line_open = lines.last().is_some_and(|last| *last != b'\n');
    text.extend(lines);
    if last_line_open {
        text.push(b'\n');
    }
}

#[cfg(test)]
mod tests {
    mod alike;
    mod hunks;
    use super::*;
    use crate::store::MemoryObjects;

    fn merged(base: &str, ours: &str, theirs: &str) -> Option<String> {
        let merged = diff3(base.as_bytes(), ours.as_bytes(), theirs.as_bytes(), 100).unwrap();
        merged.map(|bytes| String::from_utf8(bytes).unwrap())
    }

    #[test]
    fn edits_apart_merge_and_edits_that_touch_conflict() {
        let base = "1\n2\n3\n4\n5\n";
        let apart = merged(base, "one\n2\n3\n4\n5\n", "1\n2\n3\n4\nfive\n");
        assert_eq!(apart.as_deref(), Some("one\n2\n3\n4\nfive\n"));
        let same = merged(base, "1\ntwo\n3\n4\n5\n", "1\ntwo\n3\n4\n5\n");
        assert_eq!(same.as_deref(), Some("1\ntwo\n3\n4\n5\n"));
        let deleted = merged(base, "2\n3\n4\n5\n", "1\n2\n3\nfour\n5\n");
        assert_eq!(deleted.as_deref(), Some("2\n3\nfour\n5\n"));
        let one_side = merged(base, base, "1\n2\nthree\n4\n5\n");
        assert_eq!(one_side.as_deref(), Some("1\n2\nthree\n4\n5\n"));
        assert_eq!(
            merged(base, "1\nII\n3\n4\n5\n", "1\n2\n3\n4\n5\n6\n").as_deref(),
            Some("1\nII\n3\n4\n5\n6\n")
        );
        assert_eq!(
            merged(base, "1\ntwo\n3\n4\n5\n", "1\n2\n3\n4\nV\n").as_deref(),
            Some("1\ntwo\n3\n4\nV\n")
        );
        assert_eq!(merged(base, "1\nA\n3\n4\n5\n", "1\nB\n3\n4\n5\n"), None);
        assert_eq!(
            merged(base, "1\ntwo\n3\n4\n5\n", "1\n2\nthree\n4\n5\n"),
            None
        );
    }

    #[test]
    fn insertions_at_one_point_conflict_unless_they_agree() {
        let base = "1\n2\n3\n";
        assert_eq!(merged(base, "1\n2\na\n3\n", "1\n2\nb\n3\n"), None);
        let agreed = merged(base, "1\n2\na\n3\n", "1\n2\na\n3\n");
        assert_eq!(agreed.as_deref(), Some("1\n2\na\n3\n"));
        let apart = merged(base, "0\n1\n2\n3\n", "1\n2\n3\n4\n");
        assert_eq!(apart.as_deref(), Some("0\n1\n2\n3\n4\n"));
        assert_eq!(merged("", "a\n", "b\n"), None);
        assert_eq!(merged("", "a\n", "a\n").as_deref(), Some("a\n"));
    }

    #[test]
    fn a_line_clash_is_marked_and_the_rest_merged() {
        let base = b"1\n2\n3\n4\n5\n";
        let marked = diff3_marked(base, b"one\n2\n3\n4\nA", b"1\n2\n3\n4\nB\n", 100).unwrap();
        let expected = "one\n2\n3\n4\n<<<<<<< ours\nA\n=======\nB\n>>>>>>> theirs\n";
        assert_eq!(String::from_utf8(marked.text).unwrap(), expected);
        assert!(!marked.hunks.is_empty());
    }

    #[test]
    fn a_missing_final_newline_is_kept() {
        let kept = merged("a\nb\nc", "A\nb\nc", "a\nb\nC");
        assert_eq!(kept.as_deref(), Some("A\nb\nC"));
    }

    #[test]
    fn one_line_merges_into_a_file_the_other_side_rewrote() {
        let locked = |version: fn(usize) -> usize| -> String {
            let package = |n| format!("[[package]]\nname = \"{n}\"\nversion = {}\n\n", version(n));
            (0..1500).map(package).collect()
        };
        let base = locked(|_| 1);
        let ours = locked(|n| if n % 5 == 0 { 1 } else { 2 });
        let theirs = locked(|n| if n == 700 { 3 } else { 1 });
        let both = locked(|n| match (n, n % 5) {
            (700, _) => 3,
            (_, 0) => 1,
            _ => 2,
        });
        let merged = diff3(base.as_bytes(), ours.as_bytes(), theirs.as_bytes(), 1024);
        assert!(merged == Ok(Some(both.into_bytes())));
    }

    #[test]
    fn long_blocks_one_side_added_leave_the_search_its_steps() {
        let line = |n: usize| format!("line {n}\n");
        let text = |with_blocks: bool, twelfth: &str, sixteenth: &str| -> String {
            let at = |n: usize| match n {
                12 => format!("{twelfth}\n"),
                16 => format!("{sixteenth}\n"),
                0..5 if with_blocks => (0..500).map(|added| line(100 + n * 500 + added)).collect(),
                _ => String::new(),
            };
            (0..20).map(|n| line(n) + &at(n)).collect()
        };
        let base = text(false, "a", "b");
        let ours = text(true, "ours", "b");
        let theirs = text(false, "a", "theirs");
        let merged = diff3(base.as_bytes(), ours.as_bytes(), theirs.as_bytes(), 1024);
        assert!(merged == Ok(Some(text(true, "ours", "theirs").into_bytes())));
    }

    #[test]
    fn a_search_past_its_cost_is_refused() {
        let refused = diff3(b"a\nb\nc\n", b"x\nb\ny\n", b"a\nb\nc\n", 0);
        assert_eq!(refused, Err(Error::CapReached));
    }

    fn files(store: &mut MemoryObjects, listed: &[(&str, &str)]) -> Oid {
        let mut entries = Vec::new();
        let mut dirs: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
        for (path, text) in listed {
            match path.split_once('/') {
                Some((dir, rest)) => dirs.entry(dir).or_default().push((rest, *text)),
                None => entries.push(TreeEntry {
                    mode: Mode::Regular,
                    name: path.as_bytes().to_vec(),
                    id: store.put(Kind::Blob, text.as_bytes()).unwrap(),
                }),
            }
        }
        for (dir, inside) in dirs {
            entries.push(TreeEntry {
                mode: Mode::Directory,
                name: dir.as_bytes().to_vec(),
                id: files(store, &inside),
            });
        }
        store
            .put(Kind::Tree, &Tree { entries }.serialize())
            .unwrap()
    }

    type Files<'a> = &'a [(&'a str, &'a str)];

    fn three(store: &mut MemoryObjects, base: Files, ours: Files, theirs: Files) -> Merge {
        let (base, ours, theirs) = (files(store, base), files(store, ours), files(store, theirs));
        trees(&*store, Some(&base), &ours, &theirs, 100).unwrap()
    }

    #[test]
    fn each_side_keeps_what_only_it_changed() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let base = [("a", "1\n"), ("b", "1\n"), ("d/x", "1\n2\n3\n")];
        let ours = [("a", "2\n"), ("b", "1\n"), ("d/x", "one\n2\n3\n")];
        let theirs = [("a", "1\n"), ("c", "3\n"), ("d/x", "1\n2\nthree\n")];
        let merge = three(&mut store, &base, &ours, &theirs);
        assert!(merge.conflicts.is_empty());
        let expected = files(
            &mut store,
            &[("a", "2\n"), ("c", "3\n"), ("d/x", "one\n2\nthree\n")],
        );
        assert_eq!(merge.tree, expected);
        let again = three(&mut store, &base, &ours, &theirs);
        assert_eq!(again.tree, merge.tree);
        assert_eq!(again.objects, merge.objects);
    }

    #[test]
    fn every_clash_is_named_by_its_path() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let base = [("a", "1\n"), ("b", "1\n"), ("c", "1\n"), ("d/z", "\0a")];
        let ours = [("a", "2\n"), ("c", "2\n"), ("d/z", "\0b")];
        let theirs = [("a", "3\n"), ("b", "2\n"), ("c/x", "1\n"), ("d/z", "\0c")];
        let merge = three(&mut store, &base, &ours, &theirs);
        let clash = |path: &str, clash| {
            let hunks = match clash {
                Clash::Lines => diff3_marked(b"1\n", b"2\n", b"3\n", 100).unwrap().hunks,
                _ => Vec::new(),
            };
            Conflict {
                path: path.as_bytes().to_vec(),
                clash,
                hunks,
            }
        };
        assert_eq!(
            merge.conflicts,
            [
                clash("a", Clash::Lines),
                clash("b", Clash::Deleted),
                clash("c", Clash::Kind),
                clash("d/z", Clash::Binary)
            ]
        );
    }

    #[test]
    fn a_directory_both_sides_emptied_is_dropped() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let base = [("d/x", "x"), ("d/y", "y")];
        let merge = three(&mut store, &base, &[("d/x", "x")], &[("d/y", "y")]);
        assert!(merge.conflicts.is_empty());
        assert_eq!(merge.tree, files(&mut store, &[]));
    }
}
