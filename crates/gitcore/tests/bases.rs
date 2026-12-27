//! What a merge starts from where two histories have more than one best common ancestor.
mod common;

use common::{History, Rng, commit, file_tree, git, git_binary, imported, temp_dir};
use gitcore::merge::{Base, Clash, Merge, Reach};
use gitcore::walk::{merge_base, merge_bases, squash_bases};
use gitcore::{Error, Hash, MemoryObjects, Oid};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::ops::Range;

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

fn merge_of(store: &MemoryObjects, ours: &Oid, theirs: &Oid, reach: Reach) -> Merge {
    let bases = merge_bases(store, &[*ours], theirs, reach.walk).unwrap();
    let base = Base::of(store, &bases, reach).unwrap().unwrap();
    base.merge(&tree_of(store, ours), &tree_of(store, theirs), reach)
        .unwrap()
}

/// Commits whose only file `f` holds the text given, the later made the younger.
struct OneFile {
    store: MemoryObjects,
    named: usize,
    time: i64,
}

impl OneFile {
    fn new(named: usize) -> OneFile {
        OneFile {
            store: MemoryObjects::new(Hash::Sha1),
            named,
            time: 0,
        }
    }

    fn holds(&mut self, text: &str, parents: &[Oid]) -> Oid {
        let tree = match text {
            "" => file_tree(&mut self.store, &[]),
            text => file_tree(&mut self.store, &[("f", text)]),
        };
        self.time += 1;
        let message = format!("{} named {}", self.time, self.named);
        commit(&mut self.store, tree, parents, self.time, &message)
    }

    #[track_caller]
    fn merges_to(&mut self, ours: &Oid, theirs: &Oid, text: &str) {
        for (one, other) in [(ours, theirs), (theirs, ours)] {
            let merge = merge_of(&self.store, one, other, REACH);
            assert!(merge.conflicts.is_empty(), "{:?}", merge.conflicts);
            assert_eq!(merge.tree, file_tree(&mut self.store, &[("f", text)]));
        }
    }

    #[track_caller]
    fn clashes(&self, ours: &Oid, theirs: &Oid) {
        for (one, other) in [(ours, theirs), (theirs, ours)] {
            let merge = merge_of(&self.store, one, other, REACH);
            let clashes: Vec<Clash> = merge.conflicts.iter().map(|one| one.clash).collect();
            assert_eq!(clashes, [Clash::Lines]);
        }
    }
}

const HOWEVER_THE_COMMITS_ARE_NAMED: Range<usize> = 0..16;

#[test]
fn what_one_side_alone_edited_since_is_no_conflict_whichever_older_ancestor_has_the_lower_id() {
    for named in HOWEVER_THE_COMMITS_ARE_NAMED {
        let mut file = OneFile::new(named);
        let root = file.holds("first\n", &[]);
        let main = file.holds("second\n", &[root]);
        let lower = file.holds("first\n", &[root]);
        let upper = file.holds("second\n", &[lower, main]);
        let landed = file.holds("third\n", &[main, lower]);
        let upper_goes_on = file.holds("third\n", &[upper, landed]);
        let main_goes_on = file.holds("fourth\n", &[landed, upper]);
        file.merges_to(&main_goes_on, &upper_goes_on, "fourth\n");
    }
}

#[test]
fn histories_that_kept_crossing_are_merged_from_where_they_first_did() {
    let crossings = 300;
    let text = |first: usize, last: usize| format!("{first}\nx\ny\nz\n{last}\n");
    let mut file = OneFile::new(0);
    let root = file.holds(&text(0, 0), &[]);
    let (mut one, mut other) = (root, root);
    for n in 1..=crossings {
        let next = file.holds(&text(n, n - 1), &[one, other]);
        other = file.holds(&text(n - 1, n), &[other, one]);
        one = next;
    }
    let commits = 2 * crossings + 1;
    let reach = |walk| Reach { walk, lines: 100 };
    let merge = merge_of(&file.store, &one, &other, reach(commits));
    assert!(merge.conflicts.is_empty());
    let both = file_tree(&mut file.store, &[("f", &text(crossings, crossings))]);
    assert_eq!(merge.tree, both);
    let bases = merge_bases(&file.store, &[one], &other, commits).unwrap();
    let cut_short = Base::of(&file.store, &bases, reach(commits / 2));
    assert_eq!(cut_short.err(), Some(Error::CapReached));
}

#[test]
fn of_a_file_two_ancestors_added_only_the_lines_that_differ_are_unsettled() {
    let text = |first: &str, differs: &str, last: &str| {
        format!("{first}\na\nb\n{differs}\nc\nd\n{last}\n")
    };
    let mut file = OneFile::new(0);
    let root = file.holds("", &[]);
    let one = file.holds(&text("1", "one", "9"), &[root]);
    let other = file.holds(&text("1", "other", "9"), &[root]);
    let first = file.holds(&text("I", "other", "9"), &[one, other]);
    let last = file.holds(&text("1", "other", "IX"), &[other, one]);
    file.merges_to(&first, &last, &text("I", "other", "IX"));
    let settled_as_one = file.holds(&text("1", "one", "9"), &[one, other]);
    let settled_anew = file.holds(&text("1", "new", "9"), &[other, one]);
    file.clashes(&settled_as_one, &settled_anew);
}

#[test]
fn a_clash_of_ancestors_is_not_taken_for_the_same_clash_of_older_ones() {
    let mut file = OneFile::new(0);
    let root = file.holds("0\n", &[]);
    let old_a = file.holds("a\n", &[root]);
    let old_b = file.holds("b\n", &[root]);
    let a = file.holds("a\n", &[old_a, old_b]);
    let b = file.holds("b\n", &[old_a, old_b]);
    let c = file.holds("c\n", &[old_a, old_b]);
    let settled_as_c = file.holds("c\n", &[a, b, c]);
    let settled_anew = file.holds("d\n", &[a, b, c]);
    file.clashes(&settled_as_c, &settled_anew);
}

const FILES: [&str; 3] = ["a", "b", "c"];
const BRANCHES: usize = 3;
const HISTORIES: usize = 250;
const LINES_GIT_KEEPS_CLASHES_APART_BY: usize = 4;

/// One file of a generated commit: whether it runs, and the two lines of it that change.
type Written = (bool, [usize; 2]);

/// What git makes of a merge: its tree where it is clean, else the files in conflict.
type Made = Result<Oid, BTreeSet<Vec<u8>>>;

fn text_of(file: &str, lines: [usize; 2]) -> String {
    let around = |at: usize| {
        (0..LINES_GIT_KEEPS_CLASHES_APART_BY).map(move |n| format!("{file} {at} {n}\n"))
    };
    (lines.iter().enumerate())
        .flat_map(|(at, line)| [format!("{line}\n")].into_iter().chain(around(at)))
        .collect()
}

fn edit(rng: &mut Rng, files: &mut BTreeMap<&str, Written>, fresh: usize) {
    let file = FILES[rng.below(FILES.len())];
    let Some((runs, lines)) = files.get_mut(file) else {
        let written = (rng.below(2) == 0, [rng.below(3), rng.below(3)]);
        files.insert(file, written);
        return;
    };
    match rng.below(4) {
        0 => {
            files.remove(file);
        }
        1 => *runs = !*runs,
        _ => {
            let line = if rng.below(4) == 0 {
                rng.below(3)
            } else {
                fresh
            };
            lines[rng.below(2)] = line;
        }
    }
}

fn settle(rng: &mut Rng, ours: &mut BTreeMap<&str, Written>, theirs: &BTreeMap<&str, Written>) {
    let the_newer = rng.below(4) > 0;
    for file in FILES {
        let merged = match (ours.get(file).copied(), theirs.get(file).copied()) {
            (Some((runs, lines)), Some((they_run, their_lines))) => {
                let mut line = |at: usize| match the_newer {
                    true => lines[at].max(their_lines[at]),
                    false => [lines, their_lines][rng.below(2)][at],
                };
                Some((runs || they_run, [line(0), line(1)]))
            }
            (one, other) => [one, other][rng.below(2)],
        };
        match merged {
            Some(written) => ours.insert(file, written),
            None => ours.remove(file),
        };
    }
}

fn append_a_history_whose_branches_cross(rng: &mut Rng, made: &mut History) {
    let from = made.commits;
    let mut states: Vec<BTreeMap<&str, Written>> = Vec::new();
    let mut heads: [Option<usize>; BRANCHES] = [None; BRANCHES];
    for n in 0..20 + rng.below(20) {
        let branch = rng.below(BRANCHES);
        let first = match (heads[branch], n) {
            (None, 0) => None,
            (head, _) => head.or_else(|| Some(rng.below(n))),
        };
        let merges = rng.below(10) < 6;
        let second = heads[rng.below(BRANCHES)].filter(|_| merges && first.is_some());
        let second = second.filter(|second| first != Some(*second));
        let mut files = match first {
            Some(first) => states[first].clone(),
            None => BTreeMap::from([("a", (false, [0, 0])), ("b", (false, [0, 0]))]),
        };
        match second {
            Some(second) => settle(rng, &mut files, &states[second]),
            None => edit(rng, &mut files, n),
        }
        let mark = from + n + 1;
        let message = format!("commit {mark}\n");
        let import = &mut made.import;
        write!(
            import,
            "commit refs/heads/b{mark}\nmark :{mark}\ncommitter Ada <ada@example.com> {} +0000\ndata {}\n{message}",
            1_000_000 + n * 60,
            message.len()
        )
        .unwrap();
        for (word, parent) in [("from", first), ("merge", second)] {
            if let Some(parent) = parent {
                writeln!(import, "{word} :{}", from + parent + 1).unwrap();
            }
        }
        writeln!(import, "deleteall").unwrap();
        for (file, (runs, lines)) in &files {
            let mode = if *runs { "100755" } else { "100644" };
            let text = text_of(file, *lines);
            let size = text.len();
            write!(import, "M {mode} inline {file}\ndata {size}\n{text}\n").unwrap();
        }
        writeln!(import).unwrap();
        states.push(files);
        heads[branch] = Some(n);
        made.commits += 1;
    }
}

fn git_merges(answers: &[u8]) -> Vec<Made> {
    let mut fields = answers.split(|byte| *byte == 0);
    let mut merges = Vec::new();
    while let Some(clean) = fields.next().filter(|clean| !clean.is_empty()) {
        let tree = std::str::from_utf8(fields.next().unwrap()).unwrap();
        let tree = Oid::from_hex(Hash::Sha1, tree).unwrap();
        let in_conflict = fields.by_ref().take_while(|name| !name.is_empty());
        let in_conflict = in_conflict.map(<[u8]>::to_vec).collect();
        merges.push(match clean {
            b"1" => Ok(tree),
            _ => Err(in_conflict),
        });
    }
    merges
}

#[test]
fn merges_of_generated_histories_that_kept_crossing_are_what_git_makes() {
    let git_path = git_binary();
    let root = temp_dir("gitcore-crossing");
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut made = History {
        import: Vec::new(),
        commits: 0,
        heads: Vec::new(),
    };
    let mut histories = Vec::new();
    for _ in 0..HISTORIES {
        let from = made.commits;
        append_a_history_whose_branches_cross(&mut rng, &mut made);
        histories.push(from..made.commits);
    }
    let dir = root.join("histories");
    let (store, marked) = imported(&git_path, &dir, &made);
    let mut asked = Vec::new();
    let mut merges = Vec::new();
    for history in histories {
        for _ in 0..100 {
            let [one, other] =
                [(); 2].map(|()| marked[&(history.start + rng.below(history.len()))]);
            let bases = merge_bases(&store, &[one], &other, usize::MAX).unwrap();
            if bases.len() > 1 {
                writeln!(asked, "{} {}", one.to_hex(), other.to_hex()).unwrap();
                merges.push((one, other));
            }
        }
    }
    let asks = [
        "merge-tree",
        "--write-tree",
        "--no-messages",
        "--name-only",
        "--stdin",
    ];
    let answers = git_merges(&git(&git_path, &dir, &asks, &asked));
    assert_eq!(answers.len(), merges.len());
    for ((one, other), git_made) in merges.iter().zip(&answers) {
        let merge = merge_of(&store, one, other, REACH);
        let made: Made = match merge.conflicts.is_empty() {
            true => Ok(merge.tree),
            false => Err(merge.conflicts.into_iter().map(|one| one.path).collect()),
        };
        assert_eq!(&made, git_made, "{} {}", one.to_hex(), other.to_hex());
    }
    let clean = answers.iter().filter(|made| made.is_ok()).count();
    assert!(
        clean > 0 && clean < answers.len(),
        "{clean} of {}",
        answers.len()
    );
    std::fs::remove_dir_all(&root).ok();
}
