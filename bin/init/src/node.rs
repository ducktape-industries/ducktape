//! The ducktape node of this machine: its workspace on the state partition, its node key, the
//! process PID 1 runs once the workspace holds node.toml, and the watch that hears it written.

use std::fmt;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::system;

const BINARY: &str = "/usr/bin/ducktape";
const CONFIG: &str = "node.toml";
const INOTIFY_EVENT: usize = std::mem::size_of::<libc::inotify_event>();
const INOTIFY_NAME_LENGTH_AT: usize = 12;
const NAME_MAX: usize = 255;

/// Where the node key a boot reports came from.
pub enum KeyOrigin {
    /// The workspace held it already.
    Kept,
    /// This boot minted it.
    Minted,
}

impl fmt::Display for KeyOrigin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyOrigin::Kept => formatter.write_str("kept"),
            KeyOrigin::Minted => formatter.write_str("minted"),
        }
    }
}

pub struct NodeKey {
    pub public: String,
    pub origin: KeyOrigin,
}

pub fn workspace() -> PathBuf {
    Path::new(crate::STATE_MOUNT).join("ducktape")
}

pub fn config() -> PathBuf {
    workspace().join(CONFIG)
}

pub fn configured() -> bool {
    config().exists()
}

pub fn key() -> io::Result<NodeKey> {
    fs::create_dir_all(workspace())?;
    if let Ok(public) = identity(&[]) {
        return Ok(NodeKey {
            public,
            origin: KeyOrigin::Kept,
        });
    }
    let public = identity(&["--create"])?;
    // SAFETY: sync takes no arguments and only flushes.
    unsafe { libc::sync() };
    Ok(NodeKey {
        public,
        origin: KeyOrigin::Minted,
    })
}

fn identity(flags: &[&str]) -> io::Result<String> {
    let output = Command::new(BINARY)
        .arg("--workspace")
        .arg(workspace())
        .arg("identity")
        .args(flags)
        .output()?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    match output.status.success() {
        true => Ok(text(&output.stdout)),
        false => Err(io::Error::other(text(&output.stderr))),
    }
}

pub fn spawn() -> io::Result<i32> {
    let child = Command::new(BINARY)
        .arg("--workspace")
        .arg(workspace())
        .arg("run")
        .spawn()?;
    i32::try_from(child.id()).map_err(io::Error::other)
}

pub fn watch_config() -> io::Result<OwnedFd> {
    // SAFETY: inotify_init1 only returns a new descriptor or -1.
    let watch = system::owned(unsafe { libc::inotify_init1(libc::IN_CLOEXEC) })?;
    fs::create_dir_all(workspace())?;
    let directory = system::c_path(&workspace())?;
    let heard = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO;
    // SAFETY: directory is a NUL-terminated path that outlives the call.
    system::check(unsafe {
        libc::inotify_add_watch(watch.as_raw_fd(), directory.as_ptr(), heard)
    })?;
    Ok(watch)
}

pub fn config_written(watch: &OwnedFd) -> io::Result<bool> {
    let mut buffer = [0u8; INOTIFY_EVENT + NAME_MAX + 1];
    // SAFETY: buffer is writable for its whole length.
    let read = unsafe { libc::read(watch.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
    let read = usize::try_from(read).map_err(|_| io::Error::last_os_error())?;
    Ok(names_in(&buffer[..read]).any(|name| name == CONFIG.as_bytes()))
}

fn names_in(mut events: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        let header = events.get(..INOTIFY_EVENT)?;
        let length_bytes = header.get(INOTIFY_NAME_LENGTH_AT..INOTIFY_NAME_LENGTH_AT + 4)?;
        let length = u32::from_ne_bytes(length_bytes.try_into().ok()?) as usize;
        let name = events.get(INOTIFY_EVENT..INOTIFY_EVENT + length)?;
        events = &events[INOTIFY_EVENT + length..];
        name.split(|byte| *byte == 0).next()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(name: &[u8], padded_to: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; INOTIFY_EVENT];
        bytes[INOTIFY_NAME_LENGTH_AT..INOTIFY_NAME_LENGTH_AT + 4]
            .copy_from_slice(&(padded_to as u32).to_ne_bytes());
        bytes.extend_from_slice(name);
        bytes.resize(INOTIFY_EVENT + padded_to, 0);
        bytes
    }

    #[test]
    fn every_name_in_a_read_is_heard() {
        let mut events = event(b"identity.key", 16);
        events.extend(event(b"node.toml", 16));
        let names: Vec<&[u8]> = names_in(&events).collect();
        assert_eq!(
            names,
            vec![b"identity.key".as_slice(), b"node.toml".as_slice()]
        );
    }
}
