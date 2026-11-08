//! The accounts file and, beside it, whether members may add accounts: JSON, read whole when the
//! node opens them, written whole to a new file only its owner can read and renamed over the old.
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Account, Refused};

#[derive(Serialize, Deserialize)]
struct Members {
    add: bool,
}

fn members(path: &Path) -> PathBuf {
    path.with_file_name("model-members.json")
}

pub(crate) fn members_add(path: &Path) -> Result<bool, Refused> {
    let text = match std::fs::read(members(path)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(Refused::Unread(error.to_string())),
    };
    let kept: Members =
        serde_json::from_slice(&text).map_err(|error| Refused::Unread(error.to_string()))?;
    Ok(kept.add)
}

pub(crate) fn set_members_add(path: &Path, add: bool) -> Result<(), Refused> {
    let text = serde_json::to_vec(&Members { add })
        .map_err(|error| Refused::Unwritten(error.to_string()))?;
    write_private(&members(path), &text)
}

pub(crate) fn read(path: &Path) -> Result<Vec<Account>, Refused> {
    let text = match std::fs::read(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(Refused::Unread(error.to_string())),
    };
    serde_json::from_slice(&text).map_err(|error| Refused::Unread(error.to_string()))
}

pub(crate) fn write(path: &Path, accounts: &[Account]) -> Result<(), Refused> {
    let text = serde_json::to_vec_pretty(accounts)
        .map_err(|error| Refused::Unwritten(error.to_string()))?;
    write_private(path, &text)
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<(), Refused> {
    let unwritten = |error: std::io::Error| Refused::Unwritten(error.to_string());
    let fresh = path.with_extension("new");
    let mut file = owner_only(&fresh).map_err(unwritten)?;
    file.write_all(bytes).map_err(unwritten)?;
    file.sync_all().map_err(unwritten)?;
    std::fs::rename(&fresh, path).map_err(unwritten)
}

#[cfg(unix)]
fn owner_only(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn owner_only(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::create(path)
}
