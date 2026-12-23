//! The halo and its runs in sibling cgroups of one delegated to it, by its service or by a scope
//! of the user's systemd: the halo's leaf keeps all it uses out of reclaim, the runs' has no limit and
//! what enters it goes first when memory runs out; and, with a cgroup or without, a run's `run_cpus`.
use std::ffi::OsString;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use node_home::CpuList;
use node_home::cpus::pin;

use crate::verb::LEAD;

const MOUNT: &str = "/sys/fs/cgroup";
const OWN: &str = "/proc/self/cgroup";
pub(crate) const OOM_SCORE_ADJ: &str = "/proc/self/oom_score_adj";
const OOM_SCORE_ADJ_MAX: &str = "1000";
const HALO: &str = "halo";
const RUNS: &str = "runs";
const PROCS: &str = "cgroup.procs";
const DELEGATE: &str = "start it where systemd's user manager runs, or as its service with \
                        Delegate=yes and DelegateSubgroup=halo";
const SYSTEMD_RUN: &str = "systemd-run";
const DELEGATED_SCOPE: [&str; 6] = [
    "--user",
    "--scope",
    "--quiet",
    "--collect",
    "-p",
    "Delegate=yes",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Runs {
    pub procs: Option<PathBuf>,
    pub cpus: Option<CpuList>,
}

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

fn in_halo_leaf(own: &Path) -> bool {
    own.file_name().is_some_and(|name| name == HALO)
}

fn written(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|error| {
        format!(
            "the halo does not write {text} to {}: {error}; {DELEGATE}",
            path.display()
        )
    })
}

fn made(cgroup: &Path) -> Result<(), String> {
    std::fs::create_dir_all(cgroup).map_err(|error| {
        format!(
            "the halo makes no cgroup {}: {error}; {DELEGATE}",
            cgroup.display()
        )
    })
}

pub(crate) fn split(mount: &Path, own: &Path) -> Result<PathBuf, String> {
    let halo = at(mount, own);
    let delegated = match (in_halo_leaf(own), halo.parent()) {
        (true, Some(delegated)) => delegated.to_path_buf(),
        _ => {
            return Err(format!(
                "the halo started in {}, not in a {HALO} leaf; {DELEGATE}",
                own.display()
            ));
        }
    };
    let runs = delegated.join(RUNS);
    made(&runs)?;
    written(&delegated.join("cgroup.subtree_control"), "+memory")?;
    written(&halo.join("memory.min"), "max")?;
    Ok(runs.join(PROCS))
}

pub(crate) fn split_here() -> Result<PathBuf, String> {
    let listed = std::fs::read_to_string(OWN).map_err(|error| format!("{OWN}: {error}"))?;
    split(Path::new(MOUNT), &own(&listed)?)
}

fn delegated_scope(image: &Path, line: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut words: Vec<OsString> = DELEGATED_SCOPE.into_iter().map(OsString::from).collect();
    words.extend([
        OsString::from("--"),
        image.into(),
        LEAD.into(),
        "--".into(),
        image.into(),
    ]);
    words.extend(line);
    words
}

fn user_manager_delegates_a_scope() -> bool {
    Command::new(SYSTEMD_RUN)
        .args(DELEGATED_SCOPE)
        .arg("true")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

pub fn delegated() -> Result<(), String> {
    let linux = cfg!(target_os = "linux");
    if !linux {
        return Ok(());
    }
    let Ok(listed) = std::fs::read_to_string(OWN) else {
        return Ok(());
    };
    let Ok(own) = own(&listed) else {
        return Ok(());
    };
    if in_halo_leaf(&own) {
        return Ok(());
    }
    if !user_manager_delegates_a_scope() {
        return Ok(());
    }
    let image = std::env::current_exe()
        .map_err(|error| format!("this program does not find its own image: {error}"))?;
    let error = Command::new(SYSTEMD_RUN)
        .args(delegated_scope(&image, std::env::args_os().skip(1)))
        .exec();
    Err(format!("{SYSTEMD_RUN} does not start: {error}"))
}

fn led(mount: &Path, own: &Path) -> Result<PathBuf, String> {
    let leaf = at(mount, own).join(HALO);
    made(&leaf)?;
    let procs = leaf.join(PROCS);
    written(&procs, &std::process::id().to_string())?;
    Ok(procs)
}

pub fn lead(command: Vec<OsString>) -> Result<(), String> {
    let (program, args) = command.split_first().ok_or("lead names no command")?;
    let listed = std::fs::read_to_string(OWN).map_err(|error| format!("{OWN}: {error}"))?;
    led(Path::new(MOUNT), &own(&listed)?)?;
    let error = Command::new(program).args(args).exec();
    Err(format!(
        "{} does not start: {error}",
        program.to_string_lossy()
    ))
}

pub(crate) fn onto(cpus: Option<&CpuList>) -> std::io::Result<()> {
    match cpus {
        Some(cpus) => pin(cpus.cpus()),
        None => Ok(()),
    }
}

fn in_the_runs_leaf(procs: &Path, oom: &Path) -> Result<(), String> {
    written(procs, &std::process::id().to_string())?;
    std::fs::write(oom, OOM_SCORE_ADJ_MAX).map_err(|error| {
        format!(
            "the run is not marked the first the kernel takes when memory runs out: {}: {error}",
            oom.display()
        )
    })
}

fn entered(leaf: Option<(&Path, &Path)>, cpus: Option<&CpuList>) -> Result<(), String> {
    if let Some((procs, oom)) = leaf {
        in_the_runs_leaf(procs, oom)?;
    }
    onto(cpus).map_err(|error| format!("the run does not move onto the run_cpus: {error}"))
}

pub fn enter(
    leaf: Option<(PathBuf, PathBuf)>,
    cpus: Option<CpuList>,
    command: Vec<OsString>,
) -> Result<(), String> {
    let (program, args) = command.split_first().ok_or("enter names no command")?;
    let leaf = leaf.as_ref().map(|(procs, oom)| (&**procs, &**oom));
    entered(leaf, cpus.as_ref())?;
    let error = Command::new(program).args(args).exec();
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
    fn a_process_the_user_manager_scopes_leads_itself_into_the_leaf_its_halo_splits() {
        let mount = tempfile::tempdir().unwrap();
        let scope = Path::new("/user.slice/user-1000.slice/user@1000.service/run-u7.scope");
        std::fs::create_dir_all(at(mount.path(), scope)).unwrap();
        assert!(!in_halo_leaf(scope));
        let procs = led(mount.path(), scope).unwrap();
        assert_eq!(read(&procs), std::process::id().to_string());
        let leaf = scope.join(HALO);
        assert!(in_halo_leaf(&leaf));
        let runs = split(mount.path(), &leaf).unwrap();
        assert_eq!(runs, at(mount.path(), scope).join(RUNS).join(PROCS));
    }

    #[test]
    fn a_process_whose_scope_is_not_delegated_to_it_is_told_where_to_start() {
        let mount = tempfile::tempdir().unwrap();
        let scope = Path::new("/user.slice/user-1000.slice/session-3.scope");
        std::fs::write(mount.path().join("user.slice"), "").unwrap();
        let refused = led(mount.path(), scope).unwrap_err();
        assert!(refused.contains(DELEGATE), "{refused}");
    }

    #[test]
    fn a_scoped_start_runs_the_same_image_through_lead_with_every_word_it_was_started_with() {
        let image = Path::new("/home/kim/.ducktape/bin/ducktape");
        let line = ["--workspace", "/home/kim/.ducktape/w", "run"].map(OsString::from);
        let words = delegated_scope(image, line);
        let expected: Vec<OsString> = [
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "-p",
            "Delegate=yes",
            "--",
            "/home/kim/.ducktape/bin/ducktape",
            "lead",
            "--",
            "/home/kim/.ducktape/bin/ducktape",
            "--workspace",
            "/home/kim/.ducktape/w",
            "run",
        ]
        .map(OsString::from)
        .into();
        assert_eq!(words, expected);
    }

    #[test]
    fn a_run_enters_the_runs_leaf_marked_the_first_the_kernel_takes() {
        let dir = tempfile::tempdir().unwrap();
        let procs = dir.path().join(PROCS);
        let oom = dir.path().join("oom_score_adj");
        entered(Some((&procs, &oom)), None).unwrap();
        assert_eq!(read(&procs), std::process::id().to_string());
        assert_eq!(read(&oom), OOM_SCORE_ADJ_MAX);
        let nowhere = dir.path().join("gone").join(PROCS);
        let refused = entered(Some((&nowhere, &oom)), None).unwrap_err();
        assert!(refused.contains(DELEGATE), "{refused}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_run_enters_onto_its_cpus_with_a_leaf_or_none_though_its_halo_is_kept_off_them() {
        use node_home::cpus::usable;
        let dir = tempfile::tempdir().unwrap();
        let (procs, oom) = (dir.path().join(PROCS), dir.path().join("oom_score_adj"));
        let first = usable().unwrap()[0];
        let runs = CpuList::of(vec![first]);
        for leaf in [None, Some((&*procs, &*oom))] {
            let entering = || {
                pin(&runs.others().unwrap()).unwrap();
                entered(leaf, Some(&runs)).unwrap();
                usable().unwrap()
            };
            let on = std::thread::scope(|scope| scope.spawn(entering).join().unwrap());
            assert_eq!(on, [first]);
        }
        assert_eq!(read(&procs), std::process::id().to_string());
    }
}
