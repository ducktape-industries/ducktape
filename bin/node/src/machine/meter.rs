//! What one run uses: its process tree's CPU time, memory and bytes written from /proc, sampled
//! each block while it runs, the storage its folders hold, and the build units its cache layer
//! compiled.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Proc {
    pub ppid: u32,
    pub ticks: u64,
    pub rss_pages: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Used {
    ticks: u64,
    rss: u64,
    written: u64,
    at: Instant,
}

#[derive(Default)]
struct Seen {
    root: Option<u32>,
    folders: Vec<PathBuf>,
    now: Option<Used>,
    beat: Option<Used>,
    peak: Option<u64>,
}

pub struct Meter {
    started: Instant,
    seen: Mutex<Seen>,
}

pub fn hz() -> u64 {
    rustix::param::clock_ticks_per_second().max(1)
}

pub fn page() -> u64 {
    rustix::param::page_size() as u64
}

pub fn stat(text: &str) -> Option<Proc> {
    let (_, rest) = text.rsplit_once(')')?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let number = |at: usize| fields.get(at)?.parse::<u64>().ok();
    let ticks = [11, 12, 13, 14]
        .into_iter()
        .map(number)
        .sum::<Option<u64>>()?;
    Some(Proc {
        ppid: u32::try_from(number(1)?).ok()?,
        ticks,
        rss_pages: number(21)?,
    })
}

pub fn written(io: &str) -> Option<u64> {
    let line = io
        .lines()
        .find_map(|line| line.strip_prefix("write_bytes:"))?;
    line.trim().parse().ok()
}

pub fn procs() -> BTreeMap<u32, Proc> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return BTreeMap::new();
    };
    let read = |entry: std::fs::DirEntry| {
        let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
        let text = std::fs::read_to_string(entry.path().join("stat")).ok()?;
        Some((pid, stat(&text)?))
    };
    entries.flatten().filter_map(read).collect()
}

pub fn written_by(pid: u32) -> Option<u64> {
    let io = std::fs::read_to_string(Path::new("/proc").join(pid.to_string()).join("io"));
    written(&io.ok()?)
}

pub fn tree(procs: &BTreeMap<u32, Proc>, root: u32) -> Option<(u64, u64, Vec<u32>)> {
    let top = procs.get(&root)?;
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (pid, proc) in procs {
        children.entry(proc.ppid).or_default().push(*pid);
    }
    let (mut ticks, mut pages, mut pids) = (top.ticks, top.rss_pages, vec![root]);
    let mut next = children.get(&root).cloned().unwrap_or_default();
    while let Some(pid) = next.pop() {
        let Some(proc) = procs.get(&pid) else {
            continue;
        };
        ticks += proc.ticks;
        pages += proc.rss_pages;
        pids.push(pid);
        next.extend(children.get(&pid).into_iter().flatten().copied());
    }
    Some((ticks, pages, pids))
}

impl Meter {
    pub fn new() -> Meter {
        Meter {
            started: Instant::now(),
            seen: Mutex::new(Seen::default()),
        }
    }

    pub fn started(&self, root: Option<u32>, folders: Vec<PathBuf>) {
        if let Ok(mut seen) = self.seen.lock() {
            seen.root = root;
            seen.folders = folders;
        }
    }

    pub fn folders(&self) -> Vec<PathBuf> {
        let seen = self.seen.lock();
        seen.map(|seen| seen.folders.clone()).unwrap_or_default()
    }

    pub fn sample(
        &self,
        procs: &BTreeMap<u32, Proc>,
        page: u64,
        written_by: impl Fn(u32) -> Option<u64>,
    ) {
        let Ok(mut seen) = self.seen.lock() else {
            return;
        };
        let Some((ticks, pages, pids)) = seen.root.and_then(|root| tree(procs, root)) else {
            return;
        };
        let rss = pages.saturating_mul(page);
        let written = pids.into_iter().filter_map(written_by).sum();
        seen.now = Some(Used {
            ticks,
            rss,
            written,
            at: Instant::now(),
        });
        seen.peak = Some(seen.peak.unwrap_or(0).max(rss));
    }

    pub fn beat(&self, key: &str, node: &str, hz: u64) -> Vec<(String, u64)> {
        let Ok(mut seen) = self.seen.lock() else {
            return Vec::new();
        };
        let mut readings = vec![(format!("{key}.node.{node}"), 1)];
        let Some(now) = seen.now else {
            return readings;
        };
        if let Some(before) = seen.beat {
            let ms = now.at.duration_since(before.at).as_millis() as u64;
            let ticks = now.ticks.saturating_sub(before.ticks);
            if ms > 0 {
                let used = ticks.saturating_mul(1_000_000) / hz.saturating_mul(ms).max(1);
                readings.push((format!("{key}.cpu_used_m"), used));
            }
        }
        readings.push((format!("{key}.memory_used"), now.rss));
        seen.beat = Some(now);
        readings
    }

    pub fn ended(&self, hz: u64, compiled: Option<u64>) -> Vec<(String, u64)> {
        let wall = self.started.elapsed().as_millis() as u64;
        let mut readings = vec![("wall_ms".to_owned(), wall)];
        let (last, peak) = match self.seen.lock() {
            Ok(seen) => (seen.now, seen.peak),
            Err(_) => (None, None),
        };
        let named = [
            (
                "cpu_ms",
                last.map(|last| last.ticks.saturating_mul(1000) / hz.max(1)),
            ),
            ("memory_peak", peak),
            ("disk_written", last.map(|last| last.written)),
            ("cache_compiled", compiled),
        ];
        for (name, value) in named {
            readings.extend(value.map(|value| (name.to_owned(), value)));
        }
        readings
    }
}

pub fn held(folders: &[PathBuf]) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    let mut next = folders.to_vec();
    let mut bytes = 0u64;
    while let Some(path) = next.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        bytes = bytes.saturating_add(meta.blocks().saturating_mul(512));
        if meta.is_dir() {
            let entries = std::fs::read_dir(&path).into_iter().flatten().flatten();
            next.extend(entries.map(|entry| entry.path()));
        }
    }
    bytes
}

const UNBUILT: [&str; 4] = [".fingerprint", "deps", "incremental", "build"];

fn locked(upper: &Path, under: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(upper.join(under)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let is_lock = kind.is_file() && name == ".cargo-lock";
        let is_walked = kind.is_dir() && !UNBUILT.iter().any(|skipped| name == *skipped);
        if is_lock {
            found.push(under.to_path_buf());
        } else if is_walked {
            locked(upper, &under.join(&name), found);
        }
    }
}

fn units_in(dir: &Path) -> u64 {
    let entries = std::fs::read_dir(dir.join(".fingerprint"))
        .into_iter()
        .flatten();
    let dirs = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()));
    dirs.count() as u64
}

pub fn compiled(upper: &Path) -> Option<u64> {
    let mut found = Vec::new();
    locked(upper, Path::new(""), &mut found);
    if found.is_empty() {
        return None;
    }
    Some(found.iter().map(|under| units_in(&upper.join(under))).sum())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT: &str =
        "42 (a (b) c) S 7 42 42 0 -1 4194560 10 0 0 0 30 20 5 4 20 0 1 0 99 1000 250 x";

    fn proc(ppid: u32, ticks: u64, rss_pages: u64) -> Proc {
        Proc {
            ppid,
            ticks,
            rss_pages,
        }
    }

    #[test]
    fn a_stat_line_reads_its_parent_its_own_and_reaped_childrens_ticks_and_its_rss() {
        assert_eq!(stat(STAT), Some(proc(7, 30 + 20 + 5 + 4, 250)));
        assert_eq!(stat("42 (x) S 7"), None);
        let io = "rchar: 9\nwrite_bytes: 4096\ncancelled_write_bytes: 0\n";
        assert_eq!(written(io), Some(4096));
    }

    #[test]
    fn a_tree_sums_the_root_and_every_descendant_and_nothing_beside_it() {
        let procs = BTreeMap::from([
            (1, proc(0, 1000, 1000)),
            (10, proc(1, 5, 1)),
            (11, proc(10, 7, 2)),
            (12, proc(11, 11, 4)),
            (20, proc(1, 900, 900)),
        ]);
        assert_eq!(tree(&procs, 10), Some((23, 7, vec![10, 11, 12])));
        assert_eq!(tree(&procs, 30), None);
    }

    #[test]
    fn a_meter_beats_its_node_and_memory_and_ends_with_what_it_read() {
        let meter = Meter::new();
        assert_eq!(
            meter.beat("run.3.1", "lat1", 100),
            [("run.3.1.node.lat1".to_owned(), 1)]
        );
        meter.started(Some(10), Vec::new());
        let procs = BTreeMap::from([(10, proc(1, 5, 2)), (11, proc(10, 7, 3))]);
        meter.sample(&procs, 4096, |pid| Some(u64::from(pid) * 100));
        let beat = meter.beat("run.3.1", "lat1", 100);
        assert!(beat.contains(&("run.3.1.memory_used".to_owned(), 5 * 4096)));
        assert!(!beat.iter().any(|(name, _)| name.ends_with("cpu_used_m")));
        let ended = meter.ended(100, Some(3));
        let names: Vec<&str> = ended.iter().map(|(name, _)| name.as_str()).collect();
        let all = [
            "wall_ms",
            "cpu_ms",
            "memory_peak",
            "disk_written",
            "cache_compiled",
        ];
        assert_eq!(names, all);
        assert!(ended.contains(&("cpu_ms".to_owned(), 120)));
        assert!(ended.contains(&("memory_peak".to_owned(), 5 * 4096)));
        assert!(ended.contains(&("disk_written".to_owned(), 2100)));
    }

    #[test]
    fn compiled_counts_the_units_each_locked_profile_wrote_in_the_cache_layer() {
        let root = tempfile::tempdir().unwrap();
        let upper = root.path().join("upper");
        for unit in ["a-1", "b-2"] {
            std::fs::create_dir_all(upper.join("target/debug/.fingerprint").join(unit)).unwrap();
        }
        std::fs::create_dir_all(upper.join("target/release/.fingerprint/e-5")).unwrap();
        assert_eq!(compiled(&upper), None);
        std::fs::write(upper.join("target/debug/.cargo-lock"), "").unwrap();
        assert_eq!(compiled(&upper), Some(2));
        std::fs::create_dir_all(upper.join("other/debug")).unwrap();
        std::fs::write(upper.join("other/debug/.cargo-lock"), "").unwrap();
        assert_eq!(compiled(&upper), Some(2));
        let written = held(std::slice::from_ref(&upper));
        assert!(written > 0);
    }
}
