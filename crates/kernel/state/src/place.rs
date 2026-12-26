//! Where a store lies on a machine: its database in a directory, and each partition of its
//! programs' commitments in a directory of its own among the runtime's. Whoever copies, moves or
//! throws away a store takes both halves from here, so neither is left behind.
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use commonware_runtime::Storage;

use crate::commitment::partition_prefix;

pub(crate) fn file(partition: &str, name: &[u8]) -> PathBuf {
    Path::new(partition).join(abi::hex(name))
}

pub fn commitments(runtime: &Path, name: &str) -> io::Result<Vec<String>> {
    let entries = match std::fs::read_dir(runtime) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let of_the_store = partition_prefix(&abi::hex(name.as_bytes()));
    let mut held = Vec::new();
    for entry in entries {
        let partition = entry?.file_name().into_string().ok();
        held.extend(partition.filter(|partition| partition.starts_with(&of_the_store)));
    }
    Ok(held)
}

pub async fn discard(
    context: &impl Storage,
    database: &Path,
    runtime: &Path,
    name: &str,
) -> io::Result<()> {
    match std::fs::remove_dir_all(database) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        Ok(()) | Err(_) => {}
    }
    if let Some(parent) = database.parent() {
        File::open(parent)?.sync_all()?;
    }
    for partition in commitments(runtime, name)? {
        let removed = context.remove(&partition, None).await;
        removed.map_err(io::Error::other)?;
    }
    Ok(())
}

pub fn unreadable(database: &Path, runtime: &Path, name: &str) -> io::Result<bool> {
    let mut held: Vec<PathBuf> = commitments(runtime, name)?
        .iter()
        .map(|partition| runtime.join(partition))
        .collect();
    held.push(database.to_owned());
    disk::refuses(held)
}
