//! A machine's build cache, one line per requester: numbered versions, each read-only once made. A
//! run sees its requester's newest through an overlay of its own; a passed run's upper layer is
//! merged into that line's next version of hard links, and a version neither newest nor seen goes.
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::wrap::Overlay;

const RUNS: &str = "runs";
const NEXT: &str = "next";
const ACCOUNTS: &str = "accounts";
const MARKS: [&str; 2] = ["user.overlay.", "trusted.overlay."];

pub struct Cache {
    root: PathBuf,
    users: Mutex<BTreeMap<(u64, u64), usize>>,
    merging: Mutex<()>,
}

pub struct Lease {
    requester: u64,
    version: u64,
    run: PathBuf,
    pub overlay: Overlay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Whiteout,
    Opaque,
    Dir,
    Plain,
}

fn said(path: &Path) -> impl Fn(io::Error) -> String + '_ {
    move |error| format!("{}: {error}", path.display())
}

fn poisoned<T>(_: T) -> String {
    "the machine's cache is poisoned".into()
}

fn removed(path: &Path) -> Result<(), String> {
    let gone = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => Err(error),
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path).or_else(|_| {
            opened(path);
            fs::remove_dir_all(path)
        }),
        Ok(_) => fs::remove_file(path),
    };
    gone.map_err(said(path))
}

fn opened(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            opened(&entry.path());
        }
    }
}

fn versions(root: &Path) -> Result<Vec<u64>, String> {
    let mut versions: Vec<u64> = fs::read_dir(root)
        .map_err(said(root))?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    versions.sort_unstable();
    Ok(versions)
}

fn newest(root: &Path) -> Result<u64, String> {
    let versions = versions(root)?;
    versions
        .last()
        .copied()
        .ok_or_else(|| format!("the cache {} holds no version", root.display()))
}

impl Cache {
    pub fn open(root: &Path) -> Result<Self, String> {
        fs::create_dir_all(root).map_err(said(root))?;
        for entry in fs::read_dir(root).map_err(said(root))? {
            let entry = entry.map_err(said(root))?;
            if entry.file_name() != ACCOUNTS {
                removed(&entry.path())?;
            }
        }
        fs::create_dir_all(root.join(RUNS)).map_err(said(root))?;
        let accounts = root.join(ACCOUNTS);
        fs::create_dir_all(&accounts).map_err(said(&accounts))?;
        for entry in fs::read_dir(&accounts).map_err(said(&accounts))? {
            let line = entry.map_err(said(&accounts))?.path();
            removed(&line.join(NEXT))?;
            for older in versions(&line)?.iter().rev().skip(1) {
                removed(&line.join(older.to_string()))?;
            }
        }
        Ok(Cache {
            root: root.to_path_buf(),
            users: Mutex::default(),
            merging: Mutex::default(),
        })
    }

    pub fn scratch(&self) -> PathBuf {
        self.root.join(RUNS).join("probe")
    }

    fn line(&self, requester: u64) -> PathBuf {
        self.root.join(ACCOUNTS).join(requester.to_string())
    }

    pub fn lease(&self, run: &str, requester: u64, at: PathBuf) -> Result<Lease, String> {
        let mut users = self.users.lock().map_err(poisoned)?;
        let line = self.line(requester);
        fs::create_dir_all(&line).map_err(said(&line))?;
        let version = match versions(&line)?.last() {
            Some(newest) => *newest,
            None => {
                fs::create_dir(line.join("0")).map_err(said(&line))?;
                0
            }
        };
        let dir = self.root.join(RUNS).join(run);
        removed(&dir)?;
        for part in ["upper", "work"] {
            fs::create_dir_all(dir.join(part)).map_err(said(&dir))?;
        }
        *users.entry((requester, version)).or_default() += 1;
        let overlay = Overlay {
            lower: line.join(version.to_string()),
            upper: dir.join("upper"),
            work: dir.join("work"),
            at,
        };
        Ok(Lease {
            requester,
            version,
            run: dir,
            overlay,
        })
    }

    pub fn release(&self, lease: Lease, passed: bool) -> Result<(), String> {
        let line = self.line(lease.requester);
        let merged = match passed {
            true => self.merge(&line, &lease.overlay.upper),
            false => Ok(()),
        };
        let mut users = self.users.lock().map_err(poisoned)?;
        let leased = (lease.requester, lease.version);
        if let Some(count) = users.get_mut(&leased) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                users.remove(&leased);
            }
        }
        let newest = newest(&line)?;
        for version in versions(&line)? {
            let seen = users.contains_key(&(lease.requester, version));
            if version != newest && !seen {
                removed(&line.join(version.to_string()))?;
            }
        }
        drop(users);
        removed(&lease.run)?;
        merged
    }

    fn merge(&self, line: &Path, upper: &Path) -> Result<(), String> {
        let _merging = self.merging.lock().map_err(poisoned)?;
        let newest = newest(line)?;
        let next = line.join(NEXT);
        removed(&next)?;
        linked(&line.join(newest.to_string()), &next).map_err(said(&next))?;
        applied(upper, &next, &mark).map_err(said(upper))?;
        let made = line.join((newest + 1).to_string());
        fs::rename(&next, &made).map_err(said(&made))
    }
}

fn linked(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            linked(&source, &target)?;
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&source)?, &target)?;
        } else {
            fs::hard_link(&source, &target)?;
        }
    }
    fs::set_permissions(to, fs::symlink_metadata(from)?.permissions())
}

fn marked(path: &Path, what: &str) -> bool {
    MARKS.iter().any(|prefix| {
        let mut value = [0u8; 8];
        let name = format!("{prefix}{what}");
        let read = rustix::fs::lgetxattr(path, name.as_str(), &mut value[..]);
        read.is_ok_and(|len| what == "whiteout" || value[..len].starts_with(b"y"))
    })
}

pub fn mark(path: &Path, meta: &fs::Metadata) -> Mark {
    let kind = meta.file_type();
    let whiteout = kind.is_char_device() && meta.rdev() == 0;
    if whiteout || marked(path, "whiteout") {
        return Mark::Whiteout;
    }
    match kind.is_dir() {
        true if marked(path, "opaque") => Mark::Opaque,
        true => Mark::Dir,
        false => Mark::Plain,
    }
}

fn cleared(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
    }
}

pub fn applied(
    upper: &Path,
    into: &Path,
    mark: &dyn Fn(&Path, &fs::Metadata) -> Mark,
) -> io::Result<()> {
    for entry in fs::read_dir(upper)? {
        let entry = entry?;
        let (from, to) = (entry.path(), into.join(entry.file_name()));
        let meta = fs::symlink_metadata(&from)?;
        let onto_dir = fs::symlink_metadata(&to).is_ok_and(|meta| meta.is_dir());
        match mark(&from, &meta) {
            Mark::Whiteout => cleared(&to)?,
            Mark::Dir if onto_dir => applied(&from, &to, mark)?,
            Mark::Dir | Mark::Opaque | Mark::Plain => {
                cleared(&to)?;
                fs::rename(&from, &to)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn put(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn text(path: &Path) -> Option<String> {
        fs::read_to_string(path).ok()
    }

    #[test]
    fn an_upper_layer_merges_over_hard_links_and_leaves_the_version_it_came_from_whole() {
        let root = tempfile::tempdir().unwrap();
        let (old, upper, next) = (
            root.path().join("0"),
            root.path().join("upper"),
            root.path().join("1"),
        );
        put(&old.join("a/keep"), "old");
        put(&old.join("a/drop"), "x");
        put(&old.join("b/x"), "x");
        put(&old.join("c"), "c");
        put(&upper.join("a/keep"), "new");
        put(&upper.join("a/drop"), "");
        put(&upper.join("b/y"), "y");
        put(&upper.join("d"), "d");
        let whiteouts = BTreeSet::from([upper.join("a/drop")]);
        let opaque = BTreeSet::from([upper.join("b")]);
        let marks = |path: &Path, meta: &fs::Metadata| match () {
            () if whiteouts.contains(path) => Mark::Whiteout,
            () if opaque.contains(path) => Mark::Opaque,
            () if meta.is_dir() => Mark::Dir,
            () => Mark::Plain,
        };
        linked(&old, &next).unwrap();
        applied(&upper, &next, &marks).unwrap();
        assert_eq!(text(&next.join("a/keep")).as_deref(), Some("new"));
        assert_eq!(text(&next.join("a/drop")), None);
        assert_eq!(
            text(&next.join("b/x")),
            None,
            "an opaque folder hides the old one"
        );
        assert_eq!(text(&next.join("b/y")).as_deref(), Some("y"));
        assert_eq!(text(&next.join("c")).as_deref(), Some("c"));
        assert_eq!(text(&next.join("d")).as_deref(), Some("d"));
        assert_eq!(text(&old.join("a/keep")).as_deref(), Some("old"));
        assert_eq!(text(&old.join("a/drop")).as_deref(), Some("x"));
        assert_eq!(text(&old.join("b/x")).as_deref(), Some("x"));
    }

    #[test]
    fn a_layer_overlayfs_left_with_mode_000_is_still_cleared() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let shut = root.path().join(RUNS).join("r-1").join("work").join("work");
        fs::create_dir_all(&shut).unwrap();
        fs::create_dir(shut.join("inner")).unwrap();
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
        Cache::open(root.path()).unwrap();
        assert!(!root.path().join(RUNS).join("r-1").exists());
    }

    #[test]
    fn a_passed_run_makes_the_next_version_and_a_failed_one_leaves_none() {
        let root = tempfile::tempdir().unwrap();
        let line = root.path().join(ACCOUNTS).join("7");
        let cache = Cache::open(root.path()).unwrap();
        let first = cache.lease("r-1", 7, "/w/r-1/cache".into()).unwrap();
        assert_eq!(first.overlay.lower, line.join("0"));
        put(&first.overlay.upper.join("registry/crate"), "bytes");
        let held = cache.lease("r-2", 7, "/w/r-2/cache".into()).unwrap();
        cache.release(first, true).unwrap();
        assert_eq!(
            versions(&line).unwrap(),
            [0, 1],
            "a version a run sees stays"
        );
        let made = line.join("1/registry/crate");
        assert_eq!(text(&made).as_deref(), Some("bytes"));
        put(&held.overlay.upper.join("broken"), "x");
        cache.release(held, false).unwrap();
        assert_eq!(versions(&line).unwrap(), [1]);
        assert!(!line.join("1/broken").exists());
        let next = cache.lease("r-3", 7, "/w/r-3/cache".into()).unwrap();
        assert_eq!(next.overlay.lower, line.join("1"));
        assert!(next.overlay.upper.starts_with(root.path().join(RUNS)));
        drop(cache);
        Cache::open(root.path()).unwrap();
        assert!(
            !next.overlay.upper.exists(),
            "a run cut by a stop is cleared"
        );
        assert_eq!(versions(&line).unwrap(), [1]);
    }

    #[test]
    fn a_run_sees_only_its_own_requesters_cache() {
        let root = tempfile::tempdir().unwrap();
        let cache = Cache::open(root.path()).unwrap();
        let one = cache.lease("r-1", 7, "/w/r-1/cache".into()).unwrap();
        put(&one.overlay.upper.join("target/lib.rlib"), "seven's");
        cache.release(one, true).unwrap();
        let other = cache.lease("r-2", 8, "/w/r-2/cache".into()).unwrap();
        let lower = &other.overlay.lower;
        assert_eq!(*lower, root.path().join(ACCOUNTS).join("8").join("0"));
        assert!(!lower.join("target/lib.rlib").exists());
        let again = cache.lease("r-3", 7, "/w/r-3/cache".into()).unwrap();
        let built = again.overlay.lower.join("target/lib.rlib");
        assert_eq!(text(&built).as_deref(), Some("seven's"));
    }

    #[test]
    fn opening_clears_all_but_each_requesters_newest_version() {
        let root = tempfile::tempdir().unwrap();
        put(&root.path().join("3/target/old"), "unkeyed");
        let line = root.path().join(ACCOUNTS).join("7");
        put(&line.join("0/a"), "a");
        put(&line.join("1/a"), "b");
        put(&line.join(NEXT).join("a"), "c");
        Cache::open(root.path()).unwrap();
        assert!(!root.path().join("3").exists());
        assert_eq!(versions(&line).unwrap(), [1]);
        assert!(!line.join(NEXT).exists());
    }
}
