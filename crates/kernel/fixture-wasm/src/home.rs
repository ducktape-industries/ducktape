//! A node's folder for a test. It starts with links to what the nodes of earlier tests compiled of the
//! fixtures, and gives back as it ends what its own had to compile, so the compiler works on a fixture
//! once and not once a test. A build of the fixtures removes what is kept.
use std::fs::{self, DirEntry, Permissions};
use std::io;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};

use tempfile::{NamedTempFile, TempDir};

const IMAGES: &str = "images";
const OUT: &str = env!("OUT_DIR");
const MADE: &str = concat!(env!("OUT_DIR"), "/images");
const PART: &str = ".part";
const READ_ONLY: u32 = 0o444;

pub struct Home(TempDir);

pub fn home() -> Home {
    let home = Home(tempfile::tempdir().unwrap());
    linked(Path::new(MADE), &home.images()).unwrap();
    home
}

impl Home {
    pub fn path(&self) -> &Path {
        self.0.path()
    }

    fn images(&self) -> PathBuf {
        self.path().join(IMAGES)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        if let Err(error) = given(&self.images(), Path::new(MADE)) {
            eprintln!("what this node made of the fixtures is made again by the next: {error}");
        }
    }
}

fn linked(made: &Path, images: &Path) -> io::Result<()> {
    for engine in entries(made)? {
        let folder = images.join(engine.file_name());
        fs::create_dir_all(&folder)?;
        for image in entries(&engine.path())? {
            match symlink(image.path(), folder.join(image.file_name())) {
                Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
                _ => {}
            }
        }
    }
    Ok(())
}

fn given(images: &Path, made: &Path) -> io::Result<()> {
    for engine in entries(images)? {
        let folder = made.join(engine.file_name());
        for image in entries(&engine.path())? {
            let name = image.file_name();
            let its_own = image.file_type()?.is_file() && !name.to_string_lossy().ends_with(PART);
            if its_own {
                fs::create_dir_all(&folder)?;
                let part = NamedTempFile::new_in(OUT)?;
                fs::copy(image.path(), part.path())?;
                fs::set_permissions(part.path(), Permissions::from_mode(READ_ONLY))?;
                part.persist(folder.join(name))?;
            }
        }
    }
    Ok(())
}

fn entries(folder: &Path) -> io::Result<Vec<DirEntry>> {
    match fs::read_dir(folder) {
        Ok(entries) => entries.collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}
