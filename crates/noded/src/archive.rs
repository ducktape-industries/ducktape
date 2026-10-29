//! A zstd-compressed tar a build names by URL and sha256, downloaded once into a folder of the workspace and kept
//! there beside the sha256 it was unpacked from, so a later start finds it in place.
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::{Error, Result};

const UNPACKED_SUM: &str = ".sha256";

pub(crate) async fn placed(
    dir: &Path,
    name: &str,
    url: &str,
    sha256: &[u8; 32],
) -> Result<PathBuf> {
    let folder = dir.join(name);
    let wanted = hex::encode(sha256);
    let kept = std::fs::read_to_string(folder.join(UNPACKED_SUM)).ok();
    let unpacked_before = kept.is_some_and(|kept| kept.trim() == wanted);
    if unpacked_before {
        return Ok(folder);
    }
    let failed = |what: &str, error: &dyn std::fmt::Display| {
        Error::Setup(format!("the {name} at {url}: {what}: {error}"))
    };
    let answer = reqwest::get(url)
        .await
        .map_err(|error| failed("not reached", &error))?;
    let answer = answer
        .error_for_status()
        .map_err(|error| failed("refused", &error))?;
    let bytes = answer
        .bytes()
        .await
        .map_err(|error| failed("cut short", &error))?;
    let got: [u8; 32] = Sha256::digest(&bytes).into();
    if got != *sha256 {
        return Err(Error::Setup(format!(
            "the {name} at {url} are not the ones this build names: sha256 {} is not {wanted}",
            hex::encode(got)
        )));
    }
    let part = dir.join(format!("{name}.part"));
    let unpacking = (part, folder.clone());
    let unpacked = tokio::task::spawn_blocking(move || unpack(&bytes, &wanted, unpacking));
    unpacked
        .await
        .map_err(|error| Error::Setup(error.to_string()))??;
    Ok(folder)
}

fn unpack(archive: &[u8], sum: &str, (part, folder): (PathBuf, PathBuf)) -> Result<()> {
    std::fs::remove_dir_all(&part).ok();
    let decoded = zstd::stream::read::Decoder::new(archive)?;
    tar::Archive::new(decoded).unpack(&part)?;
    std::fs::write(part.join(UNPACKED_SUM), sum)?;
    std::fs::remove_dir_all(&folder).ok();
    std::fs::rename(&part, &folder)?;
    Ok(())
}

pub(crate) fn copied(from: &Path, dir: &Path, name: &str) -> Result<PathBuf> {
    let folder = dir.join(name);
    let part = dir.join(format!("{name}.part"));
    std::fs::remove_dir_all(&part).ok();
    copy_tree(from, &part)?;
    std::fs::remove_dir_all(&folder).ok();
    std::fs::rename(&part, &folder)?;
    Ok(folder)
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        match entry.file_type()?.is_dir() {
            true => copy_tree(&entry.path(), &target)?,
            false => {
                std::fs::copy(entry.path(), &target)?;
            }
        }
    }
    Ok(())
}
