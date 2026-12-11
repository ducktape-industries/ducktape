//! Each confined run in a process group of its own, ended with the halo that started it: on Linux
//! by the parent's death signal, on macOS by a keeper that hears the halo go and runs it as the
//! halo's user or, on a halo that serves others' work, as a user of its own.
use std::ffi::OsStr;

use tokio::process::Command;

use super::System;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunsAs {
    Halo,
    UserOfItsOwn,
}

pub fn runs_as(
    system: System,
    requester: u64,
    owner: u64,
    users: &Result<(), String>,
) -> Result<RunsAs, String> {
    let as_halo = system != System::Mac || requester == owner;
    match (as_halo, users) {
        (true, _) => Ok(RunsAs::Halo),
        (false, Ok(())) => Ok(RunsAs::UserOfItsOwn),
        (false, Err(why)) => Err(format!(
            "this run is account {requester}'s, not this halo's owner's ({owner}), so it runs \
             only as a macOS user of its own, and {why}"
        )),
    }
}

#[cfg(target_os = "linux")]
pub fn own_group(command: &mut Command) {
    use rustix::fs::Mode;
    use rustix::process::{Signal, getpid, getppid, set_parent_process_death_signal, umask};
    command.process_group(0).kill_on_drop(true);
    let parent = getpid();
    unsafe {
        command.pre_exec(move || {
            umask(Mode::from_raw_mode(0o077));
            set_parent_process_death_signal(Some(Signal::KILL))?;
            orphaned(getppid(), parent)?;
            Ok(())
        });
    }
}

#[cfg(target_os = "linux")]
fn orphaned(
    now: Option<rustix::process::Pid>,
    parent: rustix::process::Pid,
) -> std::io::Result<()> {
    let still = now == Some(parent);
    if still {
        return Ok(());
    }
    Err(rustix::io::Errno::SRCH.into())
}

#[cfg(target_os = "macos")]
pub fn own_group(command: &mut Command) {
    use rustix::fs::Mode;
    command.process_group(0).stdin(std::process::Stdio::piped());
    unsafe {
        command.pre_exec(|| {
            rustix::process::umask(Mode::from_raw_mode(0o077));
            Ok(())
        });
    }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn own_group(command: &mut Command) {
    command.process_group(0).kill_on_drop(true);
}

pub const RUN_AS: &str = "/usr/local/libexec/halo-run-as";

#[cfg(target_os = "macos")]
pub fn as_user<K: AsRef<OsStr>, V: AsRef<OsStr>>(
    confined: std::process::Command,
    env: impl IntoIterator<Item = (K, V)>,
    trees: &[&std::path::Path],
    runs_as: RunsAs,
) -> Result<std::process::Command, String> {
    match runs_as {
        RunsAs::Halo => kept(confined, env),
        RunsAs::UserOfItsOwn => Ok(helped(confined, env, trees)),
    }
}

#[cfg(target_os = "macos")]
fn kept<K: AsRef<OsStr>, V: AsRef<OsStr>>(
    confined: std::process::Command,
    env: impl IntoIterator<Item = (K, V)>,
) -> Result<std::process::Command, String> {
    use std::os::unix::process::CommandExt as _;
    let halo = std::env::current_exe().map_err(|error| {
        format!("this halo's binary, which keeps the run, is not found: {error}")
    })?;
    let mut kept = std::process::Command::new(halo);
    kept.arg0(super::kept::NAME)
        .arg(confined.get_program())
        .args(confined.get_args())
        .env_clear()
        .envs(env);
    Ok(kept)
}

#[cfg(target_os = "macos")]
fn helped<K: AsRef<OsStr>, V: AsRef<OsStr>>(
    confined: std::process::Command,
    env: impl IntoIterator<Item = (K, V)>,
    trees: &[&std::path::Path],
) -> std::process::Command {
    let mut helped = std::process::Command::new("/usr/bin/sudo");
    helped.arg("-n").arg(RUN_AS);
    for tree in trees {
        helped.arg("--tree").arg(tree);
    }
    helped.arg("--").arg("/usr/bin/env").arg("-i");
    for (name, value) in env {
        let mut pair = name.as_ref().to_owned();
        pair.push("=");
        pair.push(value);
        helped.arg(pair);
    }
    helped.arg(confined.get_program()).args(confined.get_args());
    helped
}

#[cfg(not(target_os = "macos"))]
pub fn as_user<K: AsRef<OsStr>, V: AsRef<OsStr>>(
    mut confined: std::process::Command,
    env: impl IntoIterator<Item = (K, V)>,
    _: &[&std::path::Path],
    _: RunsAs,
) -> Result<std::process::Command, String> {
    confined.env_clear().envs(env);
    Ok(confined)
}

pub fn stopping(child: &mut tokio::process::Child) -> Result<super::backend::Kill, String> {
    match super::System::THIS {
        super::System::Mac => (child.stdin.take())
            .map(super::backend::Kill::Stdin)
            .ok_or_else(|| "the run's keeper has no stdin to be stopped by".to_string()),
        _ => Ok(super::backend::Kill::Group(child.id())),
    }
}

#[cfg(not(unix))]
pub fn own_group(_: &mut Command) {}

#[cfg(unix)]
pub fn private_root(root: &std::path::Path) -> std::io::Result<()> {
    use rustix::fs::{Mode, OFlags};
    use std::os::unix::fs::DirBuilderExt as _;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)?;
    let refused = |why: String| {
        std::io::Error::other(format!(
            "{} is not a folder this user owns ({why})",
            root.display()
        ))
    };
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let folder =
        rustix::fs::open(root, flags, Mode::empty()).map_err(|error| refused(error.to_string()))?;
    let stat = rustix::fs::fstat(&folder)?;
    if stat.st_uid != rustix::process::getuid().as_raw() {
        return Err(refused(format!("owned by uid {}", stat.st_uid)));
    }
    if stat.st_mode & 0o077 != 0 {
        rustix::fs::fchmod(&folder, Mode::from_raw_mode(0o700))?;
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn private_root(_: &std::path::Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "a machine runs work only on Linux or macOS, where it keeps each run's folder private \
         and its files under umask 077",
    ))
}

#[cfg(unix)]
pub fn kill_group(pid: u32) -> std::io::Result<()> {
    use rustix::process::{Signal, kill_process_group};
    let pid = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .ok_or_else(|| std::io::Error::other(format!("{pid} is no process id")))?;
    Ok(kill_process_group(pid, Signal::KILL)?)
}

#[cfg(not(unix))]
pub fn kill_group(_: u32) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "a process group is stopped only on Linux or macOS",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mac_runs_its_owners_work_as_itself_and_others_apart_or_not_at_all() {
        let lent = Ok(());
        let unlent = Err("the helper is not installed".to_owned());
        for users in [&lent, &unlent] {
            assert_eq!(runs_as(System::Mac, 7, 7, users), Ok(RunsAs::Halo));
            assert_eq!(runs_as(System::Linux, 9, 7, users), Ok(RunsAs::Halo));
        }
        assert_eq!(runs_as(System::Mac, 9, 7, &lent), Ok(RunsAs::UserOfItsOwn));
        let refused = runs_as(System::Mac, 9, 7, &unlent).unwrap_err();
        for named in ["account 9's", "owner's (7)", "the helper is not installed"] {
            assert!(refused.contains(named), "{refused}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_work_root_is_made_private_even_when_made_open_first_and_a_symlink_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("work");
        private_root(&root).unwrap();
        assert_eq!(mode(&root) & 0o777, 0o700);
        let open = dir.path().join("open");
        std::fs::create_dir_all(open.join("cache")).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        private_root(&open).unwrap();
        assert_eq!(mode(&open) & 0o777, 0o700);
        let file = dir.path().join("file");
        std::fs::write(&file, b"").unwrap();
        assert!(private_root(&file).is_err());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        assert!(private_root(&link).is_err());
    }
}

#[cfg(all(test, target_os = "macos"))]
mod mac_tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::Path;

    fn argv(command: &std::process::Command) -> Vec<String> {
        (command.get_args())
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_mac_run_of_others_work_is_started_by_the_helper_with_its_env_on_its_command_line() {
        let mut confined = std::process::Command::new("/usr/bin/sandbox-exec");
        confined.arg("-p").arg("(version 1)");
        let env = [("HOME", "/w/1/tmp"), ("PATH", "/bin")];
        let trees = [Path::new("/w/1"), Path::new("/c/1")];
        let helped = as_user(confined, env, &trees, RunsAs::UserOfItsOwn).unwrap();
        assert_eq!(helped.get_program(), "/usr/bin/sudo");
        let expected = [
            "-n",
            RUN_AS,
            "--tree",
            "/w/1",
            "--tree",
            "/c/1",
            "--",
            "/usr/bin/env",
            "-i",
            "HOME=/w/1/tmp",
            "PATH=/bin",
            "/usr/bin/sandbox-exec",
            "-p",
            "(version 1)",
        ];
        assert_eq!(argv(&helped), expected);
    }

    #[test]
    fn a_mac_run_of_the_owners_work_is_kept_by_this_binary_with_its_env_alone() {
        let mut confined = std::process::Command::new("/usr/bin/sandbox-exec");
        confined.arg("-p").arg("(version 1)");
        let env = [("HOME", "/w/1/tmp")];
        let kept = as_user(confined, env, &[Path::new("/w/1")], RunsAs::Halo).unwrap();
        assert_eq!(
            Path::new(kept.get_program()),
            std::env::current_exe().unwrap()
        );
        assert_eq!(argv(&kept), ["/usr/bin/sandbox-exec", "-p", "(version 1)"]);
        let envs: Vec<(OsString, Option<OsString>)> = (kept.get_envs())
            .map(|(name, value)| (name.to_owned(), value.map(ToOwned::to_owned)))
            .collect();
        assert_eq!(envs, [("HOME".into(), Some("/w/1/tmp".into()))]);
    }

    #[tokio::test]
    async fn a_mac_runs_stop_pipe_is_held_by_its_kill_so_only_a_stop_closes_it() {
        use super::super::decide::{End, Ending};
        let mut command = Command::new("/bin/cat");
        own_group(&mut command);
        let mut child = command.spawn().unwrap();
        let kill = stopping(&mut child).unwrap();
        assert!(child.stdin.is_none());
        let (stopper, stop) = tokio::sync::oneshot::channel();
        stopper.send(Ending::Stopped).unwrap();
        let (end, ending) = super::super::backend::wait(child, kill, stop).await;
        assert_eq!(ending, Ending::Stopped);
        assert_eq!(end, End::Exited(0));
    }
}
