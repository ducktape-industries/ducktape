//! The node binary a node's network adopted for a protocol version on this platform (valset's
//! `CORES`), taken from the node's own blobs into the workspace's `core/<version>/`, which
//! `ducktape start` runs from then on.
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use abi::BlobId;
use valset_contract::protocol::{Binary, Core, Platform};

use crate::{Error, Result};

const FOLDER: &str = "core";
const NODE: &str = "ducktape";
const TAKEN: &str = "node.blob";
const PART: &str = ".part";
const RUNS: u32 = 0o755;
const READS: u32 = 0o644;

/// What a workspace has to do for its platform's binaries at a protocol version.
#[derive(Debug, PartialEq, Eq)]
pub enum Due<'a> {
    /// The workspace already holds the node the vote adopted.
    Taken,
    /// The vote adopted these binaries, which the workspace does not hold yet.
    Take(&'a Platform),
    /// The vote adopted no binaries for this platform at this version.
    Unreleased,
}

pub fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

pub fn due<'a>(adopted: Option<&'a Core>, platform: &str, taken: Option<BlobId>) -> Due<'a> {
    let Some(binaries) = adopted.and_then(|core| named(core, platform)) else {
        return Due::Unreleased;
    };
    let held = taken == Some(binaries.node.blob);
    match held {
        true => Due::Taken,
        false => Due::Take(binaries),
    }
}

fn named<'a>(core: &'a Core, platform: &str) -> Option<&'a Platform> {
    core.platforms.iter().find(|entry| entry.name == platform)
}

pub fn folder(workspace: &Path, version: u64) -> PathBuf {
    workspace.join(FOLDER).join(format!("{version:020}"))
}

pub fn taken(workspace: &Path, version: u64) -> Result<Option<BlobId>> {
    let path = folder(workspace, version).join(TAKEN);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    abi::decode(&bytes)
        .map(Some)
        .map_err(|error| Error::Corrupt(format!("{}: {error:?}", path.display())))
}

pub fn take(
    workspace: &Path,
    version: u64,
    binaries: &Platform,
    framed: impl Fn(&BlobId) -> Result<Option<Vec<u8>>>,
) -> Result<()> {
    let dir = folder(workspace, version);
    std::fs::create_dir_all(&dir)?;
    placed(&dir.join(NODE), &body(&binaries.node, &framed)?, RUNS)?;
    placed(&dir.join(TAKEN), &abi::encode(&binaries.node.blob), READS)
}

pub fn newest(workspace: &Path) -> Result<Option<PathBuf>> {
    let entries = match std::fs::read_dir(workspace.join(FOLDER)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut versions = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        versions.extend(name.to_str().and_then(|name| name.parse::<u64>().ok()));
    }
    let Some(version) = versions.into_iter().max() else {
        return Ok(None);
    };
    let node = folder(workspace, version).join(NODE);
    Ok(node.exists().then_some(node))
}

fn body(binary: &Binary, framed: &impl Fn(&BlobId) -> Result<Option<Vec<u8>>>) -> Result<Vec<u8>> {
    let held = framed(&binary.blob)?.ok_or(Error::Unheld(binary.blob))?;
    let Some((_, body)) = blob::parse(&held) else {
        return Err(Error::Corrupt(format!(
            "the blob {:?} is not framed",
            binary.blob
        )));
    };
    Ok(body.to_vec())
}

fn placed(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let mut part = path.as_os_str().to_owned();
    part.push(PART);
    let part = PathBuf::from(part);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(&part)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&part, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adopted(platform: &str, node: u8) -> Core {
        Core {
            version: 3,
            platforms: vec![Platform {
                name: platform.to_owned(),
                node: Binary {
                    blob: BlobId::Sha256([node; 32]),
                    len: 1,
                },
                halo: Binary {
                    blob: BlobId::Sha256([9; 32]),
                    len: 1,
                },
            }],
        }
    }

    fn held(id: &BlobId) -> Result<Option<Vec<u8>>> {
        Ok(Some(blob::frame("program", &id.digest()[..1]).unwrap()))
    }

    #[test]
    fn a_platform_takes_the_node_its_vote_adopted_once_and_none_named_is_unreleased() {
        let core = adopted("linux-x86_64", 1);
        let binaries = &core.platforms[0];
        assert_eq!(due(Some(&core), "linux-x86_64", None), Due::Take(binaries));
        let same = Some(BlobId::Sha256([1; 32]));
        assert_eq!(due(Some(&core), "linux-x86_64", same), Due::Taken);
        let patched = Some(BlobId::Sha256([2; 32]));
        assert_eq!(
            due(Some(&core), "linux-x86_64", patched),
            Due::Take(binaries)
        );
        assert_eq!(due(Some(&core), "macos-aarch64", None), Due::Unreleased);
        assert_eq!(due(None, "linux-x86_64", None), Due::Unreleased);
    }

    #[test]
    fn taking_writes_each_body_and_the_node_it_took_and_the_newest_version_runs() {
        let workspace = tempfile::tempdir().unwrap();
        let dir = workspace.path();
        assert_eq!(newest(dir).unwrap(), None);
        take(dir, 3, &adopted("linux-x86_64", 1).platforms[0], held).unwrap();
        take(dir, 2, &adopted("linux-x86_64", 4).platforms[0], held).unwrap();
        let three = folder(dir, 3);
        assert_eq!(std::fs::read(three.join(NODE)).unwrap(), vec![1]);
        assert!(!three.join("halo").exists());
        assert_eq!(taken(dir, 3).unwrap(), Some(BlobId::Sha256([1; 32])));
        assert_eq!(taken(dir, 5).unwrap(), None);
        assert_eq!(newest(dir).unwrap(), Some(three.join(NODE)));
    }

    #[test]
    fn a_binary_the_node_does_not_hold_is_unheld_and_its_node_is_not_placed() {
        let workspace = tempfile::tempdir().unwrap();
        let dir = workspace.path();
        let unheld = take(dir, 3, &adopted("linux-x86_64", 1).platforms[0], |_| {
            Ok(None)
        });
        assert!(matches!(unheld, Err(Error::Unheld(_))));
        assert_eq!(newest(dir).unwrap(), None);
        assert_eq!(taken(dir, 3).unwrap(), None);
    }
}
