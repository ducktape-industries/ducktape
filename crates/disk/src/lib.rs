//! What a failed read says of the disk, and the room the disk has, told in one place for every store
//! a node keeps. Each store asks the first of its own errors alone: a store that can be laid again
//! begins empty, a store that only this node holds stays as it is.
pub mod cpus;
#[cfg(feature = "logs")]
mod logs;
#[cfg(feature = "table")]
mod table;
mod touched;

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(feature = "logs")]
pub use logs::log_damage;
#[cfg(feature = "table")]
pub use table::{Row, Table, Together, open_database, reopened, table_damage};
pub use touched::{read_at, read_whole, touched};

/// What a failure says of what the disk holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Damage {
    None,
    /// A read gave nothing back: the disk refused it, or the runtime was stopping.
    Suspected,
    Found,
}

/// The bytes of the disk a path lies on. What is `available` is what this process may still write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    pub total: u64,
    pub free: u64,
    pub available: u64,
}

impl Space {
    /// The most that any files on it can hold, whatever size they say: a disk that compresses, as btrfs may,
    /// keeps a file in less.
    pub fn taken(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }
}

/// None where the system does not say.
#[cfg(unix)]
pub fn space(path: &Path) -> io::Result<Option<Space>> {
    let told = rustix::fs::statvfs(path)?;
    let bytes = |blocks: u64| blocks.saturating_mul(told.f_frsize);
    Ok(Some(Space {
        total: bytes(told.f_blocks),
        free: bytes(told.f_bfree),
        available: bytes(told.f_bavail),
    }))
}

#[cfg(not(unix))]
pub fn space(_: &Path) -> io::Result<Option<Space>> {
    Ok(None)
}

#[cfg(unix)]
pub const REFUSED: i32 = 5;

#[cfg(windows)]
pub const REFUSED: i32 = 23;

pub fn sync_all(file: &File) -> io::Result<()> {
    cpus::storing(|| file.sync_all())
}

pub fn sync_data(file: &File) -> io::Result<()> {
    cpus::storing(|| file.sync_data())
}

pub fn refused(error: &io::Error) -> bool {
    error.raw_os_error() == Some(REFUSED)
}

pub fn unreadable(error: &io::Error) -> bool {
    let cut = error.kind() == io::ErrorKind::UnexpectedEof;
    cut || refused(error)
}

pub fn refuses(mut paths: Vec<PathBuf>) -> io::Result<bool> {
    while let Some(path) = paths.pop() {
        match read(&path) {
            Ok(within) => paths.extend(within),
            Err(error) if refused(&error) => return Ok(true),
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

fn read(path: &Path) -> io::Result<Vec<PathBuf>> {
    if !path.is_dir() {
        io::copy(&mut File::open(path)?, &mut io::sink())?;
        return Ok(Vec::new());
    }
    let entries = std::fs::read_dir(path)?;
    entries.map(|entry| Ok(entry?.path())).collect()
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn a_path_answers_the_room_of_the_disk_it_lies_on() {
        let dir = tempfile::tempdir().unwrap();
        let space = super::space(dir.path()).unwrap().unwrap();
        assert!(space.total > 0);
        assert!(space.free <= space.total);
        assert!(space.available <= space.free);
        assert_eq!(space.taken(), space.total - space.free);
        assert!(super::space(&dir.path().join("gone")).is_err());
    }
}
