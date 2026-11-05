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
    let unpacked_before = unpacked(dir, name).is_some_and(|kept| kept == wanted);
    if unpacked_before {
        return Ok(folder);
    }
    let bytes = fetched(name, url, sha256).await?;
    let part = dir.join(format!("{name}.part"));
    unpacked_from(bytes, wanted, part, folder.clone()).await?;
    Ok(folder)
}

pub(crate) async fn fetched(name: &str, url: &str, sha256: &[u8; 32]) -> Result<bytes::Bytes> {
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
            "the {name} at {url} are not the ones this build names: sha256 {} is not {}",
            hex::encode(got),
            hex::encode(sha256)
        )));
    }
    Ok(bytes)
}

async fn unpacked_from(
    bytes: bytes::Bytes,
    sum: String,
    part: PathBuf,
    folder: PathBuf,
) -> Result<()> {
    let unpacked = tokio::task::spawn_blocking(move || unpack(&bytes, &sum, (part, folder)));
    unpacked
        .await
        .map_err(|error| Error::Setup(error.to_string()))?
}

pub(crate) fn unpacked(dir: &Path, name: &str) -> Option<String> {
    let kept = std::fs::read_to_string(dir.join(name).join(UNPACKED_SUM)).ok()?;
    Some(kept.trim().to_owned())
}

pub(crate) async fn unpacked_once(
    bytes: bytes::Bytes,
    sum: String,
    part: PathBuf,
    folder: PathBuf,
) -> Result<()> {
    let unpacked = tokio::task::spawn_blocking(move || unpack_once(&bytes, &sum, &part, &folder));
    unpacked
        .await
        .map_err(|error| Error::Setup(error.to_string()))?
}

fn unpack(archive: &[u8], sum: &str, (part, folder): (PathBuf, PathBuf)) -> Result<()> {
    std::fs::remove_dir_all(&part).ok();
    unpack_into(archive, sum, &part)?;
    std::fs::remove_dir_all(&folder).ok();
    std::fs::rename(&part, &folder)?;
    Ok(())
}

pub(crate) fn unpack_once(archive: &[u8], sum: &str, part: &Path, folder: &Path) -> Result<()> {
    std::fs::remove_dir_all(part).ok();
    let unpacked =
        unpack_into(archive, sum, part).and_then(|()| Ok(std::fs::rename(part, folder)?));
    std::fs::remove_dir_all(part).ok();
    let whole =
        std::fs::read_to_string(folder.join(UNPACKED_SUM)).is_ok_and(|kept| kept.trim() == sum);
    let placed_by_another = unpacked.is_err() && whole;
    if placed_by_another {
        return Ok(());
    }
    unpacked
}

fn unpack_into(archive: &[u8], sum: &str, part: &Path) -> Result<()> {
    let decoded = zstd::stream::read::Decoder::new(archive)?;
    tar::Archive::new(decoded).unpack(part)?;
    std::fs::write(part.join(UNPACKED_SUM), sum)?;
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
