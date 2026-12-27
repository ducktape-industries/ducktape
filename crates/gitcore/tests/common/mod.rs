// Shared helpers for the integration tests: fixture loading and small object builders.

#![allow(dead_code, unused_macros, unused_imports)]

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use gitcore::{
    Commit, Hash, Kind, MemoryObjects, Mode, Object, Objects, Oid, Signature, Tree, TreeEntry,
};

macro_rules! fixture {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/",
            $name
        )) as &[u8]
    };
}
pub(crate) use fixture;

pub fn oid_text(text: &[u8], hash: Hash) -> Oid {
    let trimmed = String::from_utf8_lossy(text);
    Oid::from_hex(hash, trimmed.trim()).expect("fixture oid")
}

pub fn oid_list(text: &[u8], hash: Hash) -> Vec<Oid> {
    String::from_utf8_lossy(text)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| Oid::from_hex(hash, line.trim()).expect("fixture oid"))
        .collect()
}

pub fn sha1(hex: &str) -> Oid {
    Oid::from_hex(Hash::Sha1, hex).expect("hex")
}

pub fn signature(time: i64) -> Signature {
    Signature {
        name: b"Ada".to_vec(),
        email: b"ada@example.com".to_vec(),
        time,
        offset_minutes: 0,
    }
}

pub fn blob(store: &mut MemoryObjects, content: &[u8]) -> Oid {
    store.put(Kind::Blob, content).expect("put blob")
}

pub fn tree(store: &mut MemoryObjects, entries: &[(&str, Mode, Oid)]) -> Oid {
    let tree = Tree {
        entries: entries
            .iter()
            .map(|(name, mode, id)| TreeEntry {
                mode: *mode,
                name: name.as_bytes().to_vec(),
                id: *id,
            })
            .collect(),
    };
    store.put(Kind::Tree, &tree.serialize()).expect("put tree")
}

pub fn commit(
    store: &mut MemoryObjects,
    tree: Oid,
    parents: &[Oid],
    time: i64,
    message: &str,
) -> Oid {
    let commit = Commit {
        tree,
        parents: parents.to_vec(),
        author: signature(time),
        committer: signature(time),
        extra: Vec::new(),
        message: message.as_bytes().to_vec(),
    };
    store
        .put(Kind::Commit, &commit.serialize())
        .expect("put commit")
}

pub fn file_tree(store: &mut MemoryObjects, files: &[(&str, &str)]) -> Oid {
    let entries: Vec<(&str, Mode, Oid)> = files
        .iter()
        .map(|(name, content)| (*name, Mode::Regular, blob(store, content.as_bytes())))
        .collect();
    tree(store, &entries)
}

/// No base held: a pack read that needs one refuses.
pub fn no_base(_: &Oid) -> gitcore::Result<Option<Object>> {
    Ok(None)
}

// The `git` on PATH: a test that checks our bytes with git fails without one.
pub fn git_binary() -> std::path::PathBuf {
    let git = std::path::PathBuf::from("git");
    let found = std::process::Command::new(&git).arg("--version").output();
    assert!(
        found.is_ok_and(|output| output.status.success()),
        "git not on PATH"
    );
    git
}

/// A fresh directory under the system temp dir, named for this process and thread.
pub fn temp_dir(prefix: &str) -> std::path::PathBuf {
    let unique = format!(
        "{prefix}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    );
    let dir = std::env::temp_dir().join(unique);
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub struct Rng(pub u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

pub struct History {
    pub import: Vec<u8>,
    pub commits: usize,
    pub heads: Vec<usize>,
}

pub fn git(git: &Path, dir: &Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut child = Command::new(git)
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let output = std::thread::scope(|scope| {
        scope.spawn(move || stdin.write_all(input).unwrap());
        child.wait_with_output().unwrap()
    });
    assert!(output.status.success(), "git {args:?}");
    output.stdout
}

pub fn loaded(objects: &[u8]) -> MemoryObjects {
    let mut store = MemoryObjects::new(Hash::Sha1);
    let mut rest = objects;
    while !rest.is_empty() {
        let line_end = rest.iter().position(|byte| *byte == b'\n').unwrap();
        let header = std::str::from_utf8(&rest[..line_end]).unwrap();
        let mut fields = header.split(' ');
        let (id, kind, size) = (
            fields.next().unwrap(),
            fields.next().unwrap(),
            fields.next().unwrap().parse::<usize>().unwrap(),
        );
        let body = &rest[line_end + 1..line_end + 1 + size];
        let kind = Kind::parse(kind.as_bytes()).unwrap();
        assert_eq!(store.put(kind, body).unwrap().to_hex(), id);
        rest = &rest[line_end + 1 + size + 1..];
    }
    store
}

pub fn imported(
    git_path: &Path,
    dir: &Path,
    made: &History,
) -> (MemoryObjects, BTreeMap<usize, Oid>) {
    std::fs::create_dir_all(dir).unwrap();
    git(git_path, dir, &["init", "-q", "--bare"], b"");
    let marks = dir.join("marks");
    let export = format!("--export-marks={}", marks.display());
    git(
        git_path,
        dir,
        &["fast-import", "--quiet", &export],
        &made.import,
    );
    let marked: BTreeMap<usize, Oid> = std::fs::read_to_string(&marks)
        .unwrap()
        .lines()
        .map(|line| {
            let (mark, id) = line.split_once(' ').unwrap();
            let mark = mark.trim_start_matches(':').parse::<usize>().unwrap();
            (mark - 1, Oid::from_hex(Hash::Sha1, id).unwrap())
        })
        .collect();
    assert_eq!(marked.len(), made.commits);
    let all = git(
        git_path,
        dir,
        &["cat-file", "--batch-all-objects", "--batch"],
        b"",
    );
    (loaded(&all), marked)
}
