//! A database of rows that a node lays again from what it holds elsewhere, or does without. One
//! that fails its own checks is marked, and the next open begins it empty.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use fluent31::{Db, Error, Options, Result, Snapshot, Txn, WriteBatch};

use crate::{Damage, unreadable};

pub type Row = (Vec<u8>, Vec<u8>);

pub fn table_damage(error: &Error) -> Damage {
    let found = match error {
        Error::Corruption(_) | Error::JournalGap(_) => true,
        Error::Io(error) => lost(error),
        _ => false,
    };
    match found {
        true => Damage::Found,
        false => Damage::None,
    }
}

fn lost(error: &io::Error) -> bool {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::InvalidData => true,
        _ => unreadable(error),
    }
}

pub fn reopened<T, E>(
    open: impl Fn() -> std::result::Result<T, E>,
    of_the_table: impl Fn(&E) -> Option<&Error>,
) -> std::result::Result<T, E> {
    let error = match open() {
        Ok(opened) => return Ok(opened),
        Err(error) => error,
    };
    match of_the_table(&error).map(table_damage) {
        Some(Damage::Found) => open(),
        Some(Damage::None | Damage::Suspected) | None => Err(error),
    }
}

pub struct Table {
    db: Db,
    mark: PathBuf,
}

/// Writes that land together, or none of them where another took one of their rows meanwhile.
pub struct Together<'a> {
    table: &'a Table,
    writes: Txn,
}

pub fn open_database(path: &Path, options: Options) -> Result<Db> {
    crate::cpus::computing(|| Db::open(path, options))
}

impl Table {
    pub fn open(path: &Path, options: impl Fn() -> Options) -> Result<Table> {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let mark = path.with_file_name(format!(".{name}.damaged"));
        if mark.try_exists()? {
            emptied(path, &mark)?;
        }
        let db = match open_database(path, options()) {
            Err(error) if table_damage(&error) == Damage::Found => {
                marked(&mark, &error);
                emptied(path, &mark)?;
                open_database(path, options())?
            }
            opened => opened?,
        };
        Ok(Table { db, mark })
    }

    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.checked(self.db.get(key))
    }

    pub fn put(&self, key: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Result<()> {
        self.checked(self.db.put(key, value))
    }

    pub fn write(&self, batch: WriteBatch) -> Result<()> {
        self.checked(self.db.write(batch))
    }

    pub fn sync(&self) -> Result<()> {
        self.checked(self.db.sync_wal())
    }

    pub fn begin(&self) -> Together<'_> {
        Together {
            table: self,
            writes: self.db.begin(),
        }
    }

    pub fn iter(
        &self,
        from: Option<&[u8]>,
        to: Option<&[u8]>,
        reverse: bool,
    ) -> Result<impl Iterator<Item = Result<Row>> + use<>> {
        self.rows(self.db.iter(from, to, reverse))
    }

    pub fn snapshot(&self) -> Snapshot {
        self.db.snapshot()
    }

    pub fn get_at(&self, key: &[u8], at: &Snapshot) -> Result<Option<Vec<u8>>> {
        self.checked(self.db.get_at(key, at))
    }

    pub fn iter_at(
        &self,
        from: Option<&[u8]>,
        to: Option<&[u8]>,
        reverse: bool,
        at: &Snapshot,
    ) -> Result<impl Iterator<Item = Result<Row>> + use<>> {
        self.rows(self.db.iter_at(from, to, reverse, at))
    }

    pub fn flush(&self) -> Result<()> {
        self.checked(self.db.flush())
    }

    pub fn fork_to(&self, to: &Path, name: &str) -> Result<()> {
        let fork = self.checked(self.db.fork(name))?;
        let restored = fluent31::restore_to(&fork.path, &to.join(name), None);
        let deleted = self.db.delete_fork(name);
        self.checked(restored)?;
        self.checked(deleted)
    }

    fn rows<R: Iterator<Item = Result<Row>>>(
        &self,
        rows: Result<R>,
    ) -> Result<impl Iterator<Item = Result<Row>> + use<R>> {
        let rows = self.checked(rows)?;
        let mark = self.mark.clone();
        Ok(rows.map(move |row| checked(&mark, row)))
    }

    fn checked<T>(&self, answered: Result<T>) -> Result<T> {
        checked(&self.mark, answered)
    }
}

impl Together<'_> {
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.table.checked(self.writes.get(key))
    }

    pub fn put(&mut self, key: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Result<()> {
        self.table.checked(self.writes.put(key, value))
    }

    pub fn delete(&mut self, key: impl Into<Vec<u8>>) -> Result<()> {
        self.table.checked(self.writes.delete(key))
    }

    pub fn commit(self) -> Result<()> {
        self.table.checked(self.writes.commit())
    }
}

fn checked<T>(mark: &Path, answered: Result<T>) -> Result<T> {
    let damaged = |error: &&Error| table_damage(error) == Damage::Found;
    if let Some(error) = answered.as_ref().err().filter(damaged) {
        marked(mark, error);
    }
    answered
}

fn marked(mark: &Path, error: &Error) {
    let written = fs::write(mark, error.to_string());
    tracing::error!(
        target: "ducktape::disk",
        event = "table_damaged",
        mark = %mark.display(),
        %error,
        marked = written.is_ok(),
        "a database the node lays again or does without fails its own checks; its next open begins it empty"
    );
}

fn emptied(path: &Path, mark: &Path) -> Result<()> {
    gone(fs::remove_dir_all(path))?;
    gone(fs::remove_file(mark))
}

fn gone(removed: io::Result<()>) -> Result<()> {
    match removed {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
        Ok(()) | Err(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::REFUSED;

    fn opened(dir: &Path) -> Table {
        let small = || Options {
            wasm_enabled: false,
            ..Options::default()
        };
        Table::open(&dir.join("rows"), small).unwrap()
    }

    fn tables(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut folders = vec![dir.join("rows")];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                match path.is_dir() {
                    true => folders.push(path),
                    false => found.push(path),
                }
            }
        }
        found.retain(|path| path.extension().is_some_and(|kind| kind == "tbl"));
        found
    }

    #[test]
    fn a_file_that_is_gone_or_cut_short_is_damage_and_a_full_disk_is_not() {
        let cut = io::ErrorKind::UnexpectedEof.into();
        let missing = io::ErrorKind::NotFound.into();
        let refused = io::Error::from_raw_os_error(REFUSED);
        for error in [cut, missing, refused] {
            assert_eq!(table_damage(&Error::Io(error)), Damage::Found);
        }
        let full = io::Error::from_raw_os_error(28);
        assert_eq!(table_damage(&Error::Io(full)), Damage::None);
        let failed = Error::Background("wal sync failed".into());
        assert_eq!(table_damage(&failed), Damage::None);
    }

    #[test]
    fn a_table_whose_file_is_gone_begins_empty_at_its_next_open() {
        let dir = tempfile::tempdir().unwrap();
        let table = opened(dir.path());
        table.put(b"k".to_vec(), vec![7; 64]).unwrap();
        table.flush().unwrap();
        drop(table);
        let files = tables(dir.path());
        assert!(!files.is_empty(), "the flush wrote the rows' file");
        for file in files {
            fs::remove_file(file).unwrap();
        }
        let table = opened(dir.path());
        let first = table.get(b"k");
        drop(table);
        let table = opened(dir.path());
        assert_eq!(table.get(b"k").unwrap(), None, "first read {first:?}");
        table.put(b"k".to_vec(), b"again".to_vec()).unwrap();
        drop(table);
        assert_eq!(
            opened(dir.path()).get(b"k").unwrap(),
            Some(b"again".to_vec())
        );
    }
}
