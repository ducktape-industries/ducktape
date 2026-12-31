//! Where a store lies on a machine: its database, and each partition of its programs' commitments
//! among the runtime's. Whoever copies, moves or throws away a store takes both halves from here,
//! and removes partitions in the order given, an unfinished program's sign after its files.
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use commonware_runtime::Storage;

use crate::commitment::{copy_prefix, partition_prefix, unfinished};

pub(crate) fn file(partition: &str, name: &[u8]) -> PathBuf {
    Path::new(partition).join(abi::hex(name))
}

pub fn commitments(runtime: &Path, name: &str) -> io::Result<Vec<String>> {
    let mut held = partitions(runtime, &partition_prefix(&abi::hex(name.as_bytes())))?;
    held.sort_by_key(|partition| unfinished::is_sign(partition));
    Ok(held)
}

pub fn copies(runtime: &Path, name: &str) -> io::Result<Vec<String>> {
    partitions(runtime, &copy_prefix(&abi::hex(name.as_bytes())))
}

fn partitions(runtime: &Path, of_the_store: &str) -> io::Result<Vec<String>> {
    let entries = match std::fs::read_dir(runtime) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut held = Vec::new();
    for entry in entries {
        let partition = entry?.file_name().into_string().ok();
        held.extend(partition.filter(|partition| partition.starts_with(of_the_store)));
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
        disk::sync_all(&File::open(parent)?)?;
    }
    let placed = copies(runtime, name)?;
    for partition in commitments(runtime, name)?.into_iter().chain(placed) {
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
