//! The accounts file: JSON, read whole when the node opens it, written whole to a new file with
//! only its owner able to read it and renamed over the old one.
use std::io::Write;
use std::path::Path;

use crate::{Account, Refused};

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
