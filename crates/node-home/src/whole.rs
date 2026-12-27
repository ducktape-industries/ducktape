//! Writes a file of a home whole: beside its place, synced, renamed over it, its folder synced;
//! a folder made beside its place is synced and moved there the same way.
//! A stop at any moment leaves each as it was or as it was meant to be.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use tempfile::{Builder, NamedTempFile};

use crate::{On as _, Result};

pub(crate) fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let written = || {
        let beside = beside(path, bytes, readable())?;
        match std::fs::metadata(path) {
            Ok(replaced) => beside.as_file().set_permissions(replaced.permissions())?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        beside.persist(path)?;
        folder_synced(path)
    };
    written().on(path.display())
}

pub(crate) fn replace_program(path: &Path, bytes: &[u8]) -> Result<()> {
    let written = || {
        beside(path, bytes, runnable())?.persist(path)?;
        folder_synced(path)
    };
    written().on(path.display())
}

pub(crate) fn replace_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let written = || {
        beside(path, bytes, Builder::new())?.persist(path)?;
        folder_synced(path)
    };
    written().on(path.display())
}

pub(crate) fn create_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let written = || {
        beside(path, bytes, Builder::new())?.persist_noclobber(path)?;
        folder_synced(path)
    };
    written().on(path.display())
}

pub(crate) fn place(made: &Path, folder: &Path) -> Result<()> {
    let placed = || {
        contents_synced(made)?;
        std::fs::rename(made, folder)?;
        folder_synced(folder)
    };
    placed().on(folder.display())
}

fn contents_synced(folder: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            contents_synced(&entry.path())?;
        }
        if kind.is_file() {
            std::fs::File::open(entry.path())?.sync_all()?;
        }
    }
    std::fs::File::open(folder)?.sync_all()
}

fn beside(
    path: &Path,
    bytes: &[u8],
    mut opened: Builder<'static, 'static>,
) -> std::io::Result<NamedTempFile> {
    let mut beside = opened.suffix(".part").tempfile_in(folder(path))?;
    beside.write_all(bytes)?;
    beside.as_file().sync_all()?;
    Ok(beside)
}

fn folder(path: &Path) -> &Path {
    path.parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn readable() -> Builder<'static, 'static> {
    with_mode(0o666)
}

fn runnable() -> Builder<'static, 'static> {
    with_mode(0o777)
}

fn with_mode(mode: u32) -> Builder<'static, 'static> {
    let mut builder = Builder::new();
    builder.permissions(std::fs::Permissions::from_mode(mode));
    builder
}

fn folder_synced(path: &Path) -> std::io::Result<()> {
    std::fs::File::open(folder(path))?.sync_all()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    use super::{create_private, place, replace, replace_private};

    fn mode(path: &std::path::Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_reader_holding_the_old_file_keeps_it_whole_while_a_new_one_takes_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("node.toml");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let held = std::fs::File::open(&path).unwrap();
        replace(&path, b"new").unwrap();
        assert_eq!(std::io::read_to_string(&held).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_ne!(
            held.metadata().unwrap().ino(),
            std::fs::metadata(&path).unwrap().ino()
        );
        assert_eq!(mode(&path), 0o640);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_private_file_is_read_by_its_owner_alone_and_a_created_one_replaces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.key");
        create_private(&path, b"first").unwrap();
        assert_eq!(mode(&path), 0o600);
        assert!(create_private(&path, b"second").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        replace_private(&path, b"third").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"third");
        assert_eq!(mode(&path), 0o600);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    #[test]
    fn a_folder_made_beside_its_place_takes_it_with_everything_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let made = dir.path().join("made");
        let folder = dir.path().join("pack");
        std::fs::create_dir_all(made.join("programs")).unwrap();
        std::fs::write(made.join("programs/files.wasm"), "code").unwrap();
        std::os::unix::fs::symlink("programs", made.join("linked")).unwrap();
        place(&made, &folder).unwrap();
        assert_eq!(
            std::fs::read(folder.join("linked/files.wasm")).unwrap(),
            b"code"
        );
        assert!(!made.exists());
    }
}
