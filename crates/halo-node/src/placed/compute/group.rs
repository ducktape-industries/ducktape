//! Each confined run in a process group of its own, killed with the halo that started it (on Linux
//! by the parent's death signal, on macOS by a keeper), under a folder this user alone may enter.
use tokio::process::Command;

#[cfg(target_os = "linux")]
pub fn own_group(command: &mut Command) {
    use rustix::fs::Mode;
    use rustix::process::{Signal, getpid, getppid, set_parent_process_death_signal, umask};
    command.process_group(0);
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
    command.process_group(0);
    unsafe {
        command.pre_exec(|| {
            rustix::process::umask(Mode::from_raw_mode(0o077));
            Ok(())
        });
    }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn own_group(command: &mut Command) {
    command.process_group(0);
}

#[cfg(target_os = "macos")]
pub fn kept(confined: std::process::Command) -> Result<std::process::Command, String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("the machine's own program is not found: {error}"))?;
    let mut keeper = std::process::Command::new(exe);
    keeper
        .arg("keep")
        .arg("--parent")
        .arg(std::process::id().to_string())
        .arg("--")
        .arg(confined.get_program())
        .args(confined.get_args());
    Ok(keeper)
}

#[cfg(not(target_os = "macos"))]
pub fn kept(confined: std::process::Command) -> Result<std::process::Command, String> {
    Ok(confined)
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
