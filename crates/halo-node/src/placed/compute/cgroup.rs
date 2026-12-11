//! The halo and its runs in sibling cgroups of the one its service delegates to it: the halo's leaf
//! keeps all it uses out of reclaim, the runs' leaf has no limit, and a run enters its leaf, marked
//! the first the kernel takes when memory runs out, before anything of it starts.
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const MOUNT: &str = "/sys/fs/cgroup";
const OWN: &str = "/proc/self/cgroup";
pub(crate) const OOM_SCORE_ADJ: &str = "/proc/self/oom_score_adj";
const OOM_SCORE_ADJ_MAX: &str = "1000";
const HALO: &str = "halo";
const RUNS: &str = "runs";
const PROCS: &str = "cgroup.procs";
const DELEGATE: &str = "its service needs Delegate=yes and DelegateSubgroup=halo";

pub(crate) fn own(listed: &str) -> Result<PathBuf, String> {
    let path = listed
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .ok_or("this computer gives the halo no cgroup v2 of its own")?;
    Ok(PathBuf::from(path.trim()))
}

fn at(mount: &Path, own: &Path) -> PathBuf {
    mount.join(own.strip_prefix("/").unwrap_or(own))
}

fn written(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|error| {
        format!(
            "the halo does not write {text} to {}: {error}; {DELEGATE}",
            path.display()
        )
    })
}

pub(crate) fn split(mount: &Path, own: &Path) -> Result<PathBuf, String> {
    let halo = at(mount, own);
    let delegated = match (own.file_name(), halo.parent()) {
        (Some(name), Some(delegated)) if name == HALO => delegated.to_path_buf(),
        _ => {
            return Err(format!(
                "the halo started in {}, not in its service's {HALO} leaf; {DELEGATE}",
                own.display()
            ));
        }
    };
    let runs = delegated.join(RUNS);
    std::fs::create_dir_all(&runs).map_err(|error| {
        format!(
            "the halo makes no cgroup {}: {error}; {DELEGATE}",
            runs.display()
        )
    })?;
    written(&delegated.join("cgroup.subtree_control"), "+memory")?;
    written(&halo.join("memory.min"), "max")?;
    Ok(runs.join(PROCS))
}

pub(crate) fn split_here() -> Result<PathBuf, String> {
    let listed = std::fs::read_to_string(OWN).map_err(|error| format!("{OWN}: {error}"))?;
    split(Path::new(MOUNT), &own(&listed)?)
}

pub(crate) fn entered(procs: &Path, oom: &Path) -> Result<(), String> {
    written(procs, &std::process::id().to_string())?;
    std::fs::write(oom, OOM_SCORE_ADJ_MAX).map_err(|error| {
        format!(
            "the run is not marked the first the kernel takes when memory runs out: {}: {error}",
            oom.display()
        )
    })
}

pub fn enter(procs: PathBuf, oom: PathBuf, command: Vec<OsString>) -> Result<(), String> {
    use std::os::unix::process::CommandExt as _;
    let (program, args) = command.split_first().ok_or("enter names no command")?;
    entered(&procs, &oom)?;
    let error = std::process::Command::new(program).args(args).exec();
    Err(format!(
        "{} does not start: {error}",
        program.to_string_lossy()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn the_halos_own_cgroup_is_its_cgroup_v2_line_and_a_v1_only_list_names_none() {
        let listed = "1:name=systemd:/old\n0::/system.slice/halo-f2.service\n";
        assert_eq!(
            own(listed).unwrap(),
            Path::new("/system.slice/halo-f2.service")
        );
        assert!(own("1:name=systemd:/old\n").is_err());
    }

    #[test]
    fn a_halo_started_in_its_services_halo_leaf_protects_it_beside_an_unlimited_runs_leaf() {
        let mount = tempfile::tempdir().unwrap();
        let unit = mount.path().join("system.slice/halo-f2.service");
        std::fs::create_dir_all(unit.join(HALO)).unwrap();
        let own = Path::new("/system.slice/halo-f2.service/halo");
        let runs = split(mount.path(), own).unwrap();
        assert!(!unit.join("halo/cgroup.procs").exists());
        assert_eq!(read(&unit.join("halo/memory.min")), "max");
        assert_eq!(read(&unit.join("cgroup.subtree_control")), "+memory");
        let runs_leaf = unit.join("runs");
        assert!(runs_leaf.is_dir());
        assert_eq!(std::fs::read_dir(&runs_leaf).unwrap().count(), 0);
        assert_eq!(runs, runs_leaf.join(PROCS));
    }

    #[test]
    fn a_halo_whose_service_delegates_it_no_cgroup_is_told_so() {
        let mount = tempfile::tempdir().unwrap();
        let own = Path::new("/system.slice/halo-f2.service/halo");
        std::fs::write(mount.path().join("system.slice"), "").unwrap();
        let refused = split(mount.path(), own).unwrap_err();
        assert!(refused.contains(DELEGATE), "{refused}");
    }

    #[test]
    fn a_halo_its_service_starts_outside_the_halo_leaf_is_told_the_subgroup_it_needs() {
        let mount = tempfile::tempdir().unwrap();
        let unit = mount.path().join("system.slice/halo-f2.service");
        std::fs::create_dir_all(&unit).unwrap();
        let own = Path::new("/system.slice/halo-f2.service");
        let refused = split(mount.path(), own).unwrap_err();
        assert!(refused.contains(DELEGATE), "{refused}");
        assert_eq!(std::fs::read_dir(&unit).unwrap().count(), 0);
    }

    #[test]
    fn a_run_enters_the_runs_leaf_marked_the_first_the_kernel_takes() {
        let dir = tempfile::tempdir().unwrap();
        let procs = dir.path().join(PROCS);
        let oom = dir.path().join("oom_score_adj");
        entered(&procs, &oom).unwrap();
        assert_eq!(read(&procs), std::process::id().to_string());
        assert_eq!(read(&oom), OOM_SCORE_ADJ_MAX);
        let nowhere = dir.path().join("gone").join(PROCS);
        let refused = entered(&nowhere, &oom).unwrap_err();
        assert!(refused.contains(DELEGATE), "{refused}");
    }
}
