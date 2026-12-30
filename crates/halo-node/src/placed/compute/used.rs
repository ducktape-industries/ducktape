//! What a halo's commands and runs use of its computer, as the kernel counts it in their cgroups: read
//! while they go on, and kept in each one's folder by its keeper as it ends, for a cgroup goes with the
//! last process in it. What this computer doesn't count is none.
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::cgroup::leaf_here;

/// The file a keeper leaves what its command used in, which stays in a run's folder beside its end.
pub(crate) const USED: &str = "used";
const CGROUP: &str = "cgroup";
const GIVEN_BACK: [&str; 3] = ["active_file", "inactive_file", "slab_reclaimable"];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Used {
    pub(crate) cpu_us: Option<u64>,
    /// The memory that can't be given back, so without `files_read`.
    #[serde(skip)]
    pub(crate) memory: Option<u64>,
    #[serde(skip)]
    pub(crate) files_read: Option<u64>,
    pub(crate) memory_most: Option<u64>,
    pub(crate) ran_out_of_memory: bool,
}

fn number(text: &str) -> Option<u64> {
    text.trim().parse().ok()
}

fn named(text: &str, name: &str) -> Option<u64> {
    let said = |line: &str| number(line.strip_prefix(name)?.strip_prefix(' ')?);
    text.lines().find_map(said)
}

/// What `cgroup` and those in it use, and took since they were made.
pub(crate) fn of(cgroup: &Path) -> Used {
    let text = |file: &str| std::fs::read_to_string(cgroup.join(file)).ok();
    let held = text("memory.current").and_then(|text| number(&text));
    let files_read = text("memory.stat").and_then(|stat| {
        let kinds = GIVEN_BACK.iter().map(|kind| named(&stat, kind));
        kinds.sum::<Option<u64>>()
    });
    let ended = text("memory.events").and_then(|events| named(&events, "oom_kill"));
    Used {
        cpu_us: text("cpu.stat").and_then(|stat| named(&stat, "usage_usec")),
        memory: (held.zip(files_read)).map(|(held, files)| held.saturating_sub(files)),
        files_read,
        memory_most: text("memory.peak").and_then(|text| number(&text)),
        ran_out_of_memory: ended.is_some_and(|ended| ended > 0),
    }
}

/// Says in its folder which cgroup a keeper's command lies in.
pub(crate) fn began(folder: &Path) -> io::Result<()> {
    match leaf_here() {
        Some(leaf) => std::fs::write(folder.join(CGROUP), leaf.as_os_str().as_encoded_bytes()),
        None => Ok(()),
    }
}

/// Keeps in its folder what a keeper's command used, once it ended and while its keeper goes on.
pub(crate) fn ended(folder: &Path) -> io::Result<()> {
    let used = match leaf_here() {
        Some(leaf) => of(&leaf),
        None => Used {
            cpu_us: children_took(),
            ..Used::default()
        },
    };
    let text = serde_json::to_vec(&used).map_err(io::Error::other)?;
    std::fs::write(folder.join(USED), text)
}

fn children_took() -> Option<u64> {
    let mut took = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage fills the struct it is given where it answers 0, and only then is it read.
    let took = unsafe {
        match libc::getrusage(libc::RUSAGE_CHILDREN, took.as_mut_ptr()) {
            0 => took.assume_init(),
            _ => return None,
        }
    };
    let us = |time: libc::timeval| {
        let seconds = u64::try_from(time.tv_sec).ok()?;
        let rest = u64::try_from(time.tv_usec).ok()?;
        Some(seconds * 1_000_000 + rest)
    };
    Some(us(took.ru_utime)? + us(took.ru_stime)?)
}

/// What the command kept in `folder` used, or uses in a cgroup of `group` while it goes on.
pub(crate) fn of_the_one_in(folder: &Path, group: Option<&Path>) -> Used {
    let ended = std::fs::read(folder.join(USED)).ok();
    if let Some(ended) = ended {
        return serde_json::from_slice(&ended).unwrap_or_default();
    }
    let leaf = std::fs::read_to_string(folder.join(CGROUP)).map(PathBuf::from);
    match (leaf, group) {
        (Ok(leaf), Some(group)) if leaf.parent() == Some(group) => of(&leaf),
        _ => Used::default(),
    }
}

/// The memory of this computer.
pub(crate) fn memory_here() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kilobytes = text
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?;
    number(kilobytes.trim_end_matches("kB")).map(|kilobytes| kilobytes * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counted(cgroup: &Path, peak: &str, ended: u64) {
        let files = [
            (
                "cpu.stat",
                "usage_usec 5000000\nuser_usec 4000000\n".to_owned(),
            ),
            ("memory.current", "1000\n".to_owned()),
            (
                "memory.stat",
                "anon 300\nfile 650\ninactive_file 400\nactive_file 200\nslab_reclaimable 50\n"
                    .to_owned(),
            ),
            ("memory.peak", peak.to_owned()),
            ("memory.events", format!("max 7\noom 1\noom_kill {ended}\n")),
        ];
        std::fs::create_dir_all(cgroup).unwrap();
        for (file, text) in files {
            std::fs::write(cgroup.join(file), text).unwrap();
        }
    }

    #[test]
    fn memory_a_command_holds_is_told_apart_from_the_files_it_read() {
        let dir = tempfile::tempdir().unwrap();
        counted(dir.path(), "1500\n", 0);
        let used = Used {
            cpu_us: Some(5_000_000),
            memory: Some(350),
            files_read: Some(650),
            memory_most: Some(1500),
            ran_out_of_memory: false,
        };
        assert_eq!(of(dir.path()), used);
        counted(dir.path(), "1500\n", 2);
        assert!(of(dir.path()).ran_out_of_memory);
    }

    #[test]
    fn what_a_kernel_does_not_count_is_none_and_never_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("cpu.stat"), "usage_usec 0\n").unwrap();
        let used = Used {
            cpu_us: Some(0),
            ..Used::default()
        };
        assert_eq!(of(dir.path()), used);
    }

    #[test]
    fn a_command_is_read_in_its_halos_group_while_it_goes_on_and_in_its_folder_once_it_ended() {
        let dir = tempfile::tempdir().unwrap();
        let (group, folder) = (dir.path().join("group"), dir.path().join("run"));
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(of_the_one_in(&folder, Some(&group)), Used::default());
        let leaf = group.join("77");
        counted(&leaf, "1500\n", 0);
        std::fs::write(folder.join(CGROUP), leaf.to_str().unwrap()).unwrap();
        assert_eq!(of_the_one_in(&folder, Some(&group)), of(&leaf));
        let another = dir.path().join("another");
        assert_eq!(of_the_one_in(&folder, Some(&another)), Used::default());
        let kept = r#"{"cpu_us":9,"memory_most":8,"ran_out_of_memory":true,"later":1}"#;
        std::fs::write(folder.join(USED), kept).unwrap();
        let used = Used {
            cpu_us: Some(9),
            memory_most: Some(8),
            ran_out_of_memory: true,
            ..Used::default()
        };
        assert_eq!(of_the_one_in(&folder, None), used);
    }

    #[test]
    fn a_keeper_without_a_cgroup_of_its_own_keeps_the_time_of_the_commands_it_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        began(dir.path()).unwrap();
        ended(dir.path()).unwrap();
        let used = of_the_one_in(dir.path(), None);
        assert!(used.cpu_us.is_some());
        assert_eq!((used.memory, used.memory_most), (None, None));
    }
}
