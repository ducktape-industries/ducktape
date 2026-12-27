//! Every key a person or a device keeps: a wallet's, sealed under a password in the workspace, and
//! one a device made for itself, in the OS key store or a file. The CLI, git's remote helper and
//! the desktop app each link this, so a rule about losing a key is written once, here.

#[cfg(feature = "device")]
pub mod device;
pub mod kind;
pub mod userkey;
pub mod wallet;

pub use kind::Kind;

/// Writes `bytes` to a new file at `path`: born 0600 beside it, synced, then given its name, so a
/// stop at any moment leaves the whole file or none, and never over one already there.
pub fn new_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let parent = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    let folder = parent.unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(folder)?;
    let mut beside = tempfile::NamedTempFile::new_in(folder)?;
    beside.write_all(bytes)?;
    beside.as_file().sync_all()?;
    beside
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    #[cfg(unix)]
    std::fs::File::open(folder)?.sync_all()?;
    Ok(())
}
