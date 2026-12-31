//! What a cgroup holds, and what is left below the limits this process lies under. A limit counts all that
//! lies below it, so what others there hold is no longer left. The files they read are: the kernel takes
//! those back before it refuses anybody.
use std::io;
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

const OWN: &str = "/proc/self/cgroup";
const STAT: &str = "memory.stat";
const SPARED: &str = "memory.min";
const ALL: &str = "max";

/// One of the two trees a Linux keeps its cgroups in, and the names of its files.
struct Tree {
    mount: &'static str,
    controller: &'static str,
    limits: &'static [&'static str],
    held: &'static str,
    given_back: &'static [&'static str],
}

const UNIFIED: Tree = Tree {
    mount: "/sys/fs/cgroup",
    controller: "",
    limits: &["memory.max", "memory.high"],
    held: "memory.current",
    given_back: &["active_file", "inactive_file", "slab_reclaimable"],
};

const OF_MEMORY_ALONE: Tree = Tree {
    mount: "/sys/fs/cgroup/memory",
    controller: "memory",
    limits: &["memory.limit_in_bytes"],
    held: "memory.usage_in_bytes",
    given_back: &["total_active_file", "total_inactive_file"],
};

/// What the processes of a cgroup hold: `kept` until they let it go, and `given_back` as soon as anybody
/// needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held {
    pub kept: u64,
    pub given_back: u64,
}

pub fn held(cgroup: &Path) -> io::Result<Held> {
    UNIFIED.held(cgroup)
}

/// The least that is left below a limit this process lies under, none where it lies under none.
pub(crate) fn left_here() -> io::Result<Option<u64>> {
    let Some(listed) = text(Path::new(OWN))? else {
        return Ok(None);
    };
    let mut least = None;
    for tree in [UNIFIED, OF_MEMORY_ALONE] {
        if let Some(own) = tree.own(&listed) {
            let left = tree.left(Path::new(tree.mount), &own)?;
            least = least.into_iter().chain(left).min();
        }
    }
    Ok(least)
}

fn text(file: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn number(text: &str) -> io::Result<u64> {
    text.trim().parse().map_err(io::Error::other)
}

/// The bytes a file sets, `u64::MAX` where it says all there are; none where there is no such file.
fn set(file: &Path) -> io::Result<Option<u64>> {
    match text(file)?.as_deref().map(str::trim) {
        None => Ok(None),
        Some(ALL) => Ok(Some(u64::MAX)),
        Some(bytes) => number(bytes).map(Some),
    }
}

fn counted(stat: &str, kind: &str) -> io::Result<u64> {
    let of_kind = |line: &str| line.strip_prefix(kind)?.strip_prefix(' ').map(number);
    let counted = stat.lines().find_map(of_kind);
    counted.unwrap_or_else(|| Err(io::Error::other(format!("{STAT} has no {kind}"))))
}

impl Tree {
    /// Where this process lies in this tree, by what `/proc/self/cgroup` lists.
    fn own(&self, listed: &str) -> Option<PathBuf> {
        listed.lines().find_map(|line| {
            let (controllers, own) = line.split_once(':')?.1.split_once(':')?;
            let is_this = controllers.split(',').any(|name| name == self.controller);
            is_this.then(|| PathBuf::from(own))
        })
    }

    fn held(&self, cgroup: &Path) -> io::Result<Held> {
        let all = number(&std::fs::read_to_string(cgroup.join(self.held))?)?;
        let stat = std::fs::read_to_string(cgroup.join(STAT))?;
        let kinds = self.given_back.iter().map(|kind| counted(&stat, kind));
        let given_back = kinds.sum::<io::Result<u64>>()?;
        Ok(Held {
            kept: all.saturating_sub(given_back),
            given_back,
        })
    }

    fn left(&self, mount: &Path, own: &Path) -> io::Result<Option<u64>> {
        let own = mount.join(own.strip_prefix("/").unwrap_or(own));
        let mut least = None;
        for cgroup in own.ancestors().take_while(|above| above.starts_with(mount)) {
            let Some(limit) = self.limit(cgroup)? else {
                continue;
            };
            let is_right_above = own.parent() == Some(cgroup);
            let spared = if is_right_above {
                self.spared(&own)?
            } else {
                0
            };
            let left = limit.saturating_sub(self.held(cgroup)?.kept + spared);
            least = least.into_iter().chain([left]).min();
        }
        Ok(least)
    }

    fn limit(&self, cgroup: &Path) -> io::Result<Option<u64>> {
        let mut least = None;
        for file in self.limits {
            let limit = set(&cgroup.join(file))?.filter(|limit| *limit != u64::MAX);
            least = least.into_iter().chain(limit).min();
        }
        Ok(least)
    }

    /// Of the files the processes of a cgroup read, those the kernel leaves them as the one right above
    /// meets its limit.
    fn spared(&self, cgroup: &Path) -> io::Result<u64> {
        let Some(least) = set(&cgroup.join(SPARED))?.filter(|least| *least > 0) else {
            return Ok(0);
        };
        let held = self.held(cgroup)?;
        Ok(held.given_back.min(least.saturating_sub(held.kept)))
    }
}
