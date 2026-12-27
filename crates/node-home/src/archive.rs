//! A zstd-compressed tar a build names by URL and sha256, downloaded once into a folder of the workspace and kept
//! there beside the sha256 it was unpacked from, so a later start finds it in place.
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::{Error, On as _, Result, whole};

const UNPACKED_SUM: &str = ".sha256";

pub async fn fetched(
    name: &str,
    url: &str,
    sha256: &[u8; 32],
    told: impl FnMut(u64, Option<u64>),
) -> Result<bytes::Bytes> {
    let bytes = downloaded(url, told)
        .await
        .map_err(|why| Error::Setup(format!("the {name} at {url}: {why}")))?;
    let got: [u8; 32] = Sha256::digest(&bytes).into();
    if got != *sha256 {
        return Err(Error::Setup(format!(
            "the {name} at {url} are not the ones this build names: sha256 {} is not {}",
            hex::encode(got),
            hex::encode(sha256)
        )));
    }
    Ok(bytes.into())
}

/// What `url` answers, whole, or why not, in words that leave the URL to whoever asked.
pub(crate) async fn downloaded(
    url: &str,
    mut told: impl FnMut(u64, Option<u64>),
) -> std::result::Result<Vec<u8>, String> {
    let failed = |what: &str, error: reqwest::Error| format!("{what}: {}", error.without_url());
    let answer = reqwest::get(url)
        .await
        .map_err(|error| failed("not reached", error))?;
    let mut answer = answer
        .error_for_status()
        .map_err(|error| failed("refused", error))?;
    let of = answer.content_length();
    let mut bytes = Vec::new();
    let cut_short = |error: reqwest::Error| failed("cut short", error);
    while let Some(chunk) = answer.chunk().await.map_err(cut_short)? {
        bytes.extend_from_slice(&chunk);
        told(bytes.len() as u64, of);
    }
    Ok(bytes)
}

pub fn unpacked(dir: &Path, name: &str) -> Option<String> {
    let kept = std::fs::read_to_string(dir.join(name).join(UNPACKED_SUM)).ok()?;
    Some(kept.trim().to_owned())
}

pub fn removed(folder: &Path) {
    std::fs::remove_file(folder.join(UNPACKED_SUM)).ok();
    std::fs::remove_dir_all(folder).ok();
}

pub async fn unpacked_once(
    bytes: bytes::Bytes,
    sum: String,
    part: PathBuf,
    folder: PathBuf,
) -> Result<()> {
    let unpacked =
        tokio::task::spawn_blocking(move || unpack_once(&bytes, &sum, &part, &folder, |_| Ok(())));
    unpacked
        .await
        .map_err(|error| Error::Setup(error.to_string()))?
}

pub fn unpack_once(
    archive: &[u8],
    sum: &str,
    part: &Path,
    folder: &Path,
    finish: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    std::fs::remove_dir_all(part).ok();
    let unpacked = unpack_into(archive, sum, part)
        .and_then(|()| finish(part))
        .and_then(|()| whole::place(part, folder));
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
    let frame = "the archive's zstd frame";
    let decoded = zstd::stream::read::Decoder::new(archive).on(frame)?;
    tar::Archive::new(decoded).unpack(part).on(part.display())?;
    let kept = part.join(UNPACKED_SUM);
    std::fs::write(&kept, sum).on(kept.display())
}
