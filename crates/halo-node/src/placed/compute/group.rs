//! Each confined run in a process group of its own, killed with the halo that started it, under a
//! folder this user alone may enter.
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

#[cfg(all(unix, not(target_os = "linux")))]
pub fn own_group(command: &mut Command) {
    command.process_group(0);
}

#[cfg(not(unix))]
pub fn own_group(_: &mut Command) {}

#[cfg(target_os = "linux")]
pub fn private_root(root: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)?;
    let meta = std::fs::symlink_metadata(root)?;
    let folder = meta.file_type().is_dir();
    let ours = meta.uid() == rustix::process::getuid().as_raw();
    let private = meta.mode() & 0o077 == 0;
    if folder && ours && private {
        return Ok(());
    }
    Err(std::io::Error::other(format!(
        "{} is not a folder this user alone may enter (owned by it, no access for group or others, no symlink)",
        root.display()
    )))
}

#[cfg(not(target_os = "linux"))]
pub fn private_root(_: &std::path::Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "a machine runs work only on Linux, where it keeps each run's folder private and its \
         files under umask 077",
    ))
}

#[cfg(target_os = "linux")]
pub fn kill_group(pid: u32) -> std::io::Result<()> {
    use rustix::process::{Signal, kill_process_group};
    let pid = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .ok_or_else(|| std::io::Error::other(format!("{pid} is no process id")))?;
    Ok(kill_process_group(pid, Signal::KILL)?)
}

#[cfg(not(target_os = "linux"))]
pub fn kill_group(_: u32) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "a process group is stopped only on Linux",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_work_root_is_made_private_and_one_that_is_not_ours_alone_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("work");
        private_root(&root).unwrap();
        let mode = std::fs::metadata(&root).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        private_root(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_root(&root).is_err());
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        assert!(private_root(&link).is_err());
    }
}
