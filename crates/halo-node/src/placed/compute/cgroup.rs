//! The cgroup v2 child every confined run of this halo lives in, under the halo's own cgroup:
//! eviction reads the memory stalls of its tasks alone, never the rest of the computer's.
use std::os::fd::{AsFd as _, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustix::fs::{Access, Mode, OFlags};
use tokio::process::Command;

use super::{System, load};

const RUNS: &str = "runs";

const PROCS: &str = "cgroup.procs";

const PRESSURE: &str = "memory.pressure";

const OWN: &str = "/proc/self/cgroup";

const MOUNTS: &str = "/proc/self/mountinfo";

#[derive(Debug)]
pub struct Group {
    dir: PathBuf,
    procs: OwnedFd,
}

pub enum Eviction {
    Off,
    On(Arc<Group>),
    Refused(String),
}

impl Eviction {
    pub fn opened(evicts: bool) -> Eviction {
        Eviction::chosen(System::THIS, evicts, own)
    }

    fn chosen(
        system: System,
        evicts: bool,
        own: impl FnOnce() -> Result<PathBuf, String>,
    ) -> Eviction {
        match (system, evicts) {
            (System::Other, _) => Eviction::Refused(
                "confined runs need Linux or macOS, where each run's folder is private and its \
                 process group dies with the halo"
                    .to_owned(),
            ),
            (System::Mac, _) => Eviction::Off,
            (System::Linux, false) => Eviction::Off,
            (System::Linux, true) => Eviction::under(own()),
        }
    }

    fn under(own: Result<PathBuf, String>) -> Eviction {
        match own.and_then(|own| Group::made(&own)) {
            Ok(group) => Eviction::On(Arc::new(group)),
            Err(why) => Eviction::Refused(format!(
                "it evicts runs on their own memory stalls, read from a cgroup of their own it \
                 could not make: {why}; delegate the halo's cgroup to its user on a kernel with \
                 PSI"
            )),
        }
    }

    pub fn refused(&self) -> Option<&str> {
        match self {
            Eviction::Off | Eviction::On(_) => None,
            Eviction::Refused(why) => Some(why),
        }
    }

    pub fn full_total(&self) -> Option<u64> {
        match self {
            Eviction::On(group) => group.full_total().ok(),
            Eviction::Off | Eviction::Refused(_) => None,
        }
    }

    pub fn placing(&self) -> Result<Option<Arc<Group>>, String> {
        match self {
            Eviction::Off => Ok(None),
            Eviction::On(group) => Ok(Some(group.clone())),
            Eviction::Refused(why) => Err(format!("this computer runs no confined work: {why}")),
        }
    }
}

impl Group {
    fn made(own: &Path) -> Result<Group, String> {
        let moved_from = own.join(PROCS);
        rustix::fs::access(moved_from.as_path(), Access::WRITE_OK).map_err(|error| {
            format!(
                "{} is not writable by this halo: {error}",
                moved_from.display()
            )
        })?;
        let dir = own.join(RUNS);
        made_dir(&dir)?;
        let group = Group::opened(dir)?;
        group.full_total()?;
        Ok(group)
    }

    fn opened(dir: PathBuf) -> Result<Group, String> {
        let at = dir.join(PROCS);
        let flags = OFlags::WRONLY | OFlags::CLOEXEC;
        let procs = rustix::fs::open(at.as_path(), flags, Mode::empty())
            .map_err(|error| format!("{} does not open: {error}", at.display()))?;
        Ok(Group { dir, procs })
    }

    pub fn full_total(&self) -> Result<u64, String> {
        let at = self.dir.join(PRESSURE);
        let text = std::fs::read_to_string(&at)
            .map_err(|error| format!("{} is not read: {error}", at.display()))?;
        load::full_total(&text).ok_or_else(|| format!("{} holds no full total", at.display()))
    }

    pub fn join(self: &Arc<Self>, command: &mut Command) {
        let group = self.clone();
        unsafe {
            command.pre_exec(move || {
                rustix::io::write(group.procs.as_fd(), b"0")?;
                Ok(())
            });
        }
    }
}

fn made_dir(dir: &Path) -> Result<(), String> {
    match std::fs::create_dir(dir) {
        Ok(()) => Ok(()),
        Err(error) => match error.kind() {
            std::io::ErrorKind::AlreadyExists => Ok(()),
            _ => Err(format!("{} is not made: {error}", dir.display())),
        },
    }
}

fn own() -> Result<PathBuf, String> {
    let read = |at: &str| {
        std::fs::read_to_string(at).map_err(|error| format!("{at} is not read: {error}"))
    };
    located(&read(OWN)?, &read(MOUNTS)?)
}

fn located(cgroup: &str, mountinfo: &str) -> Result<PathBuf, String> {
    let path = (cgroup.lines())
        .find_map(|line| line.strip_prefix("0::"))
        .ok_or("this halo is in no cgroup v2 hierarchy: /proc/self/cgroup holds no 0:: line")?;
    let mounts: Vec<(&str, &str)> = (mountinfo.lines()).filter_map(cgroup2_mount).collect();
    if mounts.is_empty() {
        return Err("no cgroup2 filesystem is mounted here".to_owned());
    }
    let holding = |(root, point): &(&str, &str)| {
        let inside = Path::new(path).strip_prefix(root).ok()?;
        Some(Path::new(point).join(inside))
    };
    (mounts.iter())
        .find_map(holding)
        .ok_or_else(|| format!("this halo's cgroup {path} lies under no cgroup2 mount here"))
}

fn cgroup2_mount(line: &str) -> Option<(&str, &str)> {
    let (fields, after) = line.split_once(" - ")?;
    let is_cgroup2 = after.split_whitespace().next() == Some("cgroup2");
    if !is_cgroup2 {
        return None;
    }
    let mut fields = fields.split_whitespace();
    let root = fields.nth(3)?;
    let point = fields.next()?;
    Some((root, point))
}

#[cfg(test)]
mod tests {
    use super::*;

    const STALLS: &str = "some avg10=0.00 avg60=0.00 avg300=0.00 total=1200\n\
                          full avg10=0.00 avg60=0.00 avg300=0.00 total=578370\n";

    const MOUNTED: &str = "24 30 0:22 / /proc rw,nosuid shared:13 - proc proc rw\n\
                           35 24 0:30 / /sys/fs/cgroup rw,nosuid shared:9 - cgroup2 cgroup2 \
                           rw,nsdelegate,memory_recursiveprot\n";

    fn own_cgroup(own: &Path) {
        std::fs::write(own.join(PROCS), b"").unwrap();
        std::fs::create_dir(own.join(RUNS)).unwrap();
        std::fs::write(own.join(RUNS).join(PROCS), b"").unwrap();
        std::fs::write(own.join(RUNS).join(PRESSURE), STALLS).unwrap();
    }

    #[test]
    fn a_halos_cgroup_lies_under_the_cgroup2_mount_at_the_path_its_root_leaves() {
        let unit =
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/compute-halo.service\n";
        assert_eq!(
            located(unit, MOUNTED).unwrap(),
            Path::new(
                "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/compute-halo.service"
            )
        );
        assert_eq!(
            located("0::/\n", MOUNTED).unwrap(),
            Path::new("/sys/fs/cgroup")
        );
        let pod = "40 30 0:31 /kubepods/pod1 /sys/fs/cgroup rw - cgroup2 cgroup2 rw\n";
        assert_eq!(
            located("0::/kubepods/pod1/halo\n", pod).unwrap(),
            Path::new("/sys/fs/cgroup/halo")
        );
        let outside = located("0::/system.slice/other\n", pod).unwrap_err();
        assert!(outside.contains("under no cgroup2 mount"), "{outside}");
        let two = "40 30 0:31 /kubepods/pod1 /sys/fs/cgroup rw - cgroup2 cgroup2 rw\n\
                   41 30 0:31 / /mnt/cgroup rw - cgroup2 cgroup2 rw\n";
        assert_eq!(
            located("0::/system.slice/halo.service\n", two).unwrap(),
            Path::new("/mnt/cgroup/system.slice/halo.service")
        );
    }

    #[test]
    fn a_halo_with_no_cgroup2_line_or_mount_is_told_which_it_lacks() {
        let v1 = located("4:memory:/halo\n", MOUNTED).unwrap_err();
        assert!(v1.contains("no 0:: line"), "{v1}");
        let proc_only = "24 30 0:22 / /proc rw shared:13 - proc proc rw\n";
        let unmounted = located("0::/halo\n", proc_only).unwrap_err();
        assert!(unmounted.contains("no cgroup2 filesystem"), "{unmounted}");
    }

    #[tokio::test]
    async fn a_run_joins_the_runs_group_before_it_execs_and_stalls_read_from_that_group() {
        let own = tempfile::tempdir().unwrap();
        own_cgroup(own.path());
        let group = Arc::new(Group::made(own.path()).unwrap());
        assert_eq!(group.full_total(), Ok(578370));
        let mut command = Command::new("sh");
        command.args(["-c", "exit 0"]);
        group.join(&mut command);
        assert!(command.status().await.unwrap().success());
        let joined = std::fs::read_to_string(own.path().join(RUNS).join(PROCS)).unwrap();
        assert_eq!(joined, "0");
    }

    #[test]
    fn a_group_that_keeps_no_pressure_or_whose_parent_takes_no_move_is_refused() {
        let own = tempfile::tempdir().unwrap();
        own_cgroup(own.path());
        std::fs::remove_file(own.path().join(RUNS).join(PRESSURE)).unwrap();
        let no_psi = Group::made(own.path()).unwrap_err();
        assert!(no_psi.contains("memory.pressure is not read"), "{no_psi}");
        let unowned = tempfile::tempdir().unwrap();
        let refused = Group::made(unowned.path()).unwrap_err();
        assert!(
            refused.contains("is not writable by this halo"),
            "{refused}"
        );
        assert!(!unowned.path().join(RUNS).exists());
    }

    #[test]
    fn eviction_off_places_runs_ungrouped_and_a_refused_group_refuses_them_saying_why() {
        assert!(matches!(
            Eviction::chosen(System::Linux, false, own).placing(),
            Ok(None)
        ));
        let refused = Eviction::under(Err("no PSI here".to_owned()));
        let why = refused.placing().unwrap_err();
        assert!(why.contains("no PSI here"), "{why}");
        assert!(!why.contains("evict = false"), "{why}");
        let own = tempfile::tempdir().unwrap();
        own_cgroup(own.path());
        let on = Eviction::under(Ok(own.path().to_path_buf()));
        assert!(matches!(on.placing(), Ok(Some(_))));
    }

    #[test]
    fn a_mac_places_runs_unevicted_and_a_computer_off_both_refuses_them_whatever_evict_says() {
        let unread = || -> Result<PathBuf, String> { panic!("off Linux no cgroup is read") };
        for evicts in [false, true] {
            let placed = Eviction::chosen(System::Mac, evicts, unread).placing();
            assert!(matches!(placed, Ok(None)));
            let why = Eviction::chosen(System::Other, evicts, unread)
                .placing()
                .unwrap_err();
            assert!(why.contains("need Linux or macOS"), "{why}");
        }
    }
}
