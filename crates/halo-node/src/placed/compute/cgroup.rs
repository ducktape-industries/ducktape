//! The halo and its runs in sibling cgroups of one delegated to it, by its service or by a scope of
//! the user's systemd: the halo's leaf keeps all it uses out of reclaim, each run's own leaf gives it
//! an equal share of the CPU and goes first when memory runs out; and a run's `run_cpus`.
use std::ffi::OsString;
use std::fs::File;
use std::io;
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
const KEEPERS: &str = "keepers";
const CONTROL: &str = ".control";
const PROCS: &str = "cgroup.procs";
const SUBTREE_CONTROL: &str = "cgroup.subtree_control";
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
    pub keepers: Option<PathBuf>,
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

fn taken(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|error| {
        format!(
            "the halo does not write {text} to {}: {error}",
            path.display()
        )
    })
}

fn written(path: &Path, text: &str) -> Result<(), String> {
    taken(path, text).map_err(|why| format!("{why}; {DELEGATE}"))
}

fn made(cgroup: &Path) -> Result<(), String> {
    std::fs::create_dir_all(cgroup).map_err(|error| {
        format!(
            "the halo makes no cgroup {}: {error}; {DELEGATE}",
            cgroup.display()
        )
    })
}

fn cpu_shared_by_run(delegated: &Path, keepers: &Path) -> Result<(), String> {
    taken(&delegated.join(SUBTREE_CONTROL), "+cpu")?;
    taken(&keepers.join(SUBTREE_CONTROL), "+cpu")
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
    let keepers = delegated.join(KEEPERS);
    made(&keepers)?;
    if let Err(why) = cpu_shared_by_run(&delegated, &keepers) {
        tracing::warn!(
            target: super::TARGET,
            event = "cpu_shared_by_thread",
            %why,
            "runs share this computer's CPU by thread, so a run of one thread gets little beside a run of many"
        );
    }
    written(&delegated.join(SUBTREE_CONTROL), "+memory")?;
    written(&halo.join("memory.min"), "max")?;
    Ok(keepers)
}

pub(crate) fn split_here() -> Result<PathBuf, String> {
    let listed = std::fs::read_to_string(OWN).map_err(|error| format!("{OWN}: {error}"))?;
    split(Path::new(MOUNT), &own(&listed)?)
}

fn handed_down_no_more(cgroup: &Path) -> Result<(), String> {
    let control = cgroup.join(SUBTREE_CONTROL);
    let on = std::fs::read_to_string(&control)
        .map_err(|error| format!("{}: {error}", control.display()))?;
    let off: Vec<String> = on
        .split_whitespace()
        .map(|controller| format!("-{controller}"))
        .collect();
    if off.is_empty() {
        return Ok(());
    }
    taken(&control, &off.join(" "))
}

fn unsplit(mount: &Path, own: &Path) -> Result<(), String> {
    let stop_post = at(mount, own);
    let in_control_leaf = own.file_name().is_some_and(|name| name == CONTROL);
    let delegated = match (in_control_leaf, stop_post.parent()) {
        (true, Some(delegated)) => delegated,
        _ => {
            return Err(format!(
                "unsplit started in {}, not in a {CONTROL} leaf; it is the ExecStopPost of a \
                 service with Delegate=yes",
                own.display()
            ));
        }
    };
    let keepers = delegated.join(KEEPERS);
    if keepers.is_dir() {
        handed_down_no_more(&keepers)?;
    }
    handed_down_no_more(delegated)
}

pub fn unsplit_here() -> Result<(), String> {
    let listed = std::fs::read_to_string(OWN).map_err(|error| format!("{OWN}: {error}"))?;
    unsplit(Path::new(MOUNT), &own(&listed)?)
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

fn held_alone(keepers: &Path) -> io::Result<File> {
    let entrance = File::open(keepers)?;
    entrance.lock()?;
    Ok(entrance)
}

fn left_empty_removed(keepers: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(keepers)? {
        let _still_held = std::fs::remove_dir(entry?.path());
    }
    Ok(())
}

fn in_a_leaf_of_its_own(keepers: &Path, oom: &Path) -> Result<(), String> {
    let unentered = |error: io::Error| {
        format!(
            "no run enters the cgroup {}: {error}; {DELEGATE}",
            keepers.display()
        )
    };
    let pid = std::process::id().to_string();
    let own = keepers.join(&pid);
    let entrance = held_alone(keepers).map_err(unentered)?;
    left_empty_removed(keepers).map_err(unentered)?;
    made(&own)?;
    written(&own.join(PROCS), &pid)?;
    drop(entrance);
    std::fs::write(oom, OOM_SCORE_ADJ_MAX).map_err(|error| {
        format!(
            "the run is not marked the first the kernel takes when memory runs out: {}: {error}",
            oom.display()
        )
    })
}

fn entered(leaf: Option<(&Path, &Path)>, cpus: Option<&CpuList>) -> Result<(), String> {
    if let Some((keepers, oom)) = leaf {
        in_a_leaf_of_its_own(keepers, oom)?;
    }
    onto(cpus).map_err(|error| format!("the run does not move onto the run_cpus: {error}"))
}

pub fn enter(
    leaf: Option<(PathBuf, PathBuf)>,
    cpus: Option<CpuList>,
    command: Vec<OsString>,
) -> Result<(), String> {
    let (program, args) = command.split_first().ok_or("enter names no command")?;
    let leaf = leaf.as_ref().map(|(keepers, oom)| (&**keepers, &**oom));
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
    fn a_halo_started_in_its_services_halo_leaf_protects_it_beside_runs_that_share_the_cpu_alike() {
        let mount = tempfile::tempdir().unwrap();
        let unit = mount.path().join("system.slice/halo-f2.service");
        std::fs::create_dir_all(unit.join(HALO)).unwrap();
        let own = Path::new("/system.slice/halo-f2.service/halo");
        let keepers = split(mount.path(), own).unwrap();
        assert!(!unit.join("halo/cgroup.procs").exists());
        assert_eq!(read(&unit.join("halo/memory.min")), "max");
        assert_eq!(read(&unit.join(SUBTREE_CONTROL)), "+memory");
        assert_eq!(read(&unit.join("keepers").join(SUBTREE_CONTROL)), "+cpu");
        assert_eq!(keepers, unit.join("keepers"));
    }

    #[test]
    fn a_computer_that_hands_the_halo_no_cpu_controller_still_runs_beside_a_protected_halo() {
        let mount = tempfile::tempdir().unwrap();
        let unit = mount.path().join("system.slice/halo-f2.service");
        std::fs::create_dir_all(unit.join(HALO)).unwrap();
        std::fs::create_dir_all(unit.join("keepers").join(SUBTREE_CONTROL)).unwrap();
        assert!(cpu_shared_by_run(&unit, &unit.join("keepers")).is_err());
        let own = Path::new("/system.slice/halo-f2.service/halo");
        assert_eq!(split(mount.path(), own).unwrap(), unit.join("keepers"));
        assert_eq!(read(&unit.join(SUBTREE_CONTROL)), "+memory");
        assert_eq!(read(&unit.join("halo/memory.min")), "max");
    }

    #[test]
    fn a_halo_that_ended_beside_a_live_keeper_leaves_a_cgroup_that_takes_the_next_one() {
        let mount = tempfile::tempdir().unwrap();
        let unit = mount.path().join("system.slice/halo-f2.service");
        let keepers = unit.join(KEEPERS);
        let living = holding(&keepers, "11");
        std::fs::write(keepers.join(SUBTREE_CONTROL), "cpu\n").unwrap();
        std::fs::write(unit.join(SUBTREE_CONTROL), "cpu memory\n").unwrap();
        let own = Path::new("/system.slice/halo-f2.service/.control");
        unsplit(mount.path(), own).unwrap();
        assert_eq!(read(&keepers.join(SUBTREE_CONTROL)), "-cpu");
        assert_eq!(read(&unit.join(SUBTREE_CONTROL)), "-cpu -memory");
        assert_eq!(read(&living.join(PROCS)), "11");
    }

    #[test]
    fn a_cgroup_is_unsplit_from_its_keepers_up_as_the_kernel_takes_it() {
        let mount = tempfile::tempdir().unwrap();
        let unit = mount.path().join("system.slice/halo-f2.service");
        std::fs::create_dir_all(unit.join(KEEPERS).join(SUBTREE_CONTROL)).unwrap();
        std::fs::write(unit.join(SUBTREE_CONTROL), "cpu memory\n").unwrap();
        let own = Path::new("/system.slice/halo-f2.service/.control");
        assert!(unsplit(mount.path(), own).is_err());
        assert_eq!(read(&unit.join(SUBTREE_CONTROL)), "cpu memory\n");
    }

    #[test]
    fn a_halo_that_ended_before_it_split_leaves_nothing_to_undo() {
        let mount = tempfile::tempdir().unwrap();
        let unit = mount.path().join("system.slice/halo-f2.service");
        std::fs::create_dir_all(&unit).unwrap();
        std::fs::write(unit.join(SUBTREE_CONTROL), "\n").unwrap();
        let own = Path::new("/system.slice/halo-f2.service/.control");
        unsplit(mount.path(), own).unwrap();
        assert_eq!(read(&unit.join(SUBTREE_CONTROL)), "\n");
    }

    #[test]
    fn unsplit_outside_a_services_control_leaf_turns_nothing_off() {
        let mount = tempfile::tempdir().unwrap();
        let slice = mount.path().join("system.slice");
        std::fs::create_dir_all(slice.join("halo-f2.service")).unwrap();
        std::fs::write(slice.join(SUBTREE_CONTROL), "cpu memory\n").unwrap();
        let own = Path::new("/system.slice/halo-f2.service");
        let refused = unsplit(mount.path(), own).unwrap_err();
        assert!(refused.contains("ExecStopPost"), "{refused}");
        assert_eq!(read(&slice.join(SUBTREE_CONTROL)), "cpu memory\n");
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
        let keepers = split(mount.path(), &leaf).unwrap();
        assert_eq!(keepers, at(mount.path(), scope).join(KEEPERS));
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

    fn holding(keepers: &Path, pid: &str) -> PathBuf {
        let cgroup = keepers.join(pid);
        std::fs::create_dir_all(&cgroup).unwrap();
        std::fs::write(cgroup.join(PROCS), pid).unwrap();
        cgroup
    }

    #[test]
    fn a_run_enters_a_leaf_of_its_own_marked_the_first_the_kernel_takes_and_removes_those_left() {
        let dir = tempfile::tempdir().unwrap();
        let (keepers, oom) = (dir.path().join(KEEPERS), dir.path().join("oom_score_adj"));
        let going = holding(&keepers, "11");
        let left = keepers.join("12");
        std::fs::create_dir(&left).unwrap();
        std::fs::write(keepers.join(SUBTREE_CONTROL), "+cpu").unwrap();
        entered(Some((&keepers, &oom)), None).unwrap();
        let pid = std::process::id().to_string();
        assert_eq!(read(&keepers.join(&pid).join(PROCS)), pid);
        assert_eq!(read(&oom), OOM_SCORE_ADJ_MAX);
        assert!(going.is_dir());
        assert!(!left.exists());
        assert_eq!(read(&keepers.join(SUBTREE_CONTROL)), "+cpu");
        let nowhere = dir.path().join("gone");
        let refused = entered(Some((&nowhere, &oom)), None).unwrap_err();
        assert!(refused.contains(DELEGATE), "{refused}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_run_enters_onto_its_cpus_with_a_leaf_or_none_though_its_halo_is_kept_off_them() {
        use node_home::cpus::usable;
        let dir = tempfile::tempdir().unwrap();
        let (keepers, oom) = (dir.path().join(KEEPERS), dir.path().join("oom_score_adj"));
        std::fs::create_dir(&keepers).unwrap();
        let first = usable().unwrap()[0];
        let runs = CpuList::of(vec![first]);
        for leaf in [None, Some((&*keepers, &*oom))] {
            let entering = || {
                pin(&runs.others().unwrap()).unwrap();
                entered(leaf, Some(&runs)).unwrap();
                usable().unwrap()
            };
            let on = std::thread::scope(|scope| scope.spawn(entering).join().unwrap());
            assert_eq!(on, [first]);
        }
        let pid = std::process::id().to_string();
        assert_eq!(read(&keepers.join(&pid).join(PROCS)), pid);
    }
}
