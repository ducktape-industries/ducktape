//! The crates of registries that the run's toolchain holds unpacked, in the folder the toolchain's env names as
//! `CRATES`, laid as cargo lays registry/src. A cargo home that keeps its own copy of each is most of the files a
//! cache line has, and the compute halo carries every one into each run and removes it after. So before a cargo
//! call the cargo home gets a link to each crate the toolchain holds: cargo takes a crate that is there and
//! unpacks one that isn't.
//!
//! What is compiled may remember the real folder its crate was in, and cargo never compiles it again because that
//! folder is another now: in a debug build rust-embed writes it into the library, which then gives out no file that
//! really lies elsewhere. So a crate stays where it was compiled. A copy gives way to a link only in a cargo home
//! nothing was built from yet, where a plain cargo call unpacked it, and where a link this toolchain doesn't answer
//! leaves, the units built from its crate leave first, in every target dir built from this cargo home, which names
//! them in a file of its own.
//!
//! It takes cargo's own locks on its home, as cargo does: the one a cargo unpacks crates under for whatever it reads
//! or adds, and before it the one each cargo shares while it builds where something leaves.
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use crate::error::{Result, at};
use crate::sweep::{folders_in, forgotten, holds_units, names_in};

const SOURCES: &str = "registry/src";
const TARGET_DIRS: &str = "target-dirs";
const LOCKED_TO_UNPACK: &str = ".package-cache";
const SHARED_TO_BUILD: &str = ".package-cache-mutate";

/// A cargo home as a call finds it.
struct Home<'a> {
    sources: PathBuf,
    crates: Option<&'a Path>,
    /// The target dirs built from it, the call's among them.
    targets: BTreeSet<PathBuf>,
    /// The links that lead anywhere but to where the run's toolchain holds the crate.
    stale: Vec<PathBuf>,
    /// The copies of crates the toolchain holds, where nothing was built from them.
    needless: Vec<PathBuf>,
}

fn locked(cargo_home: &Path, lock: &str) -> Result<File> {
    let path = cargo_home.join(lock);
    let file = (File::options().append(true).create(true))
        .open(&path)
        .map_err(at(&path))?;
    file.lock().map_err(at(&path))?;
    Ok(file)
}

fn built_from(cargo_home: &Path) -> Result<BTreeSet<PathBuf>> {
    let path = cargo_home.join(TARGET_DIRS);
    let named = fs::read_to_string(&path);
    let names_none = (named.as_ref()).is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
    if names_none {
        return Ok(BTreeSet::new());
    }
    Ok((named.map_err(at(&path))?.lines().map(PathBuf::from))
        .filter(|target| target.is_dir())
        .collect())
}

/// Names these target dirs, each made first, since one that isn't there counts as gone.
fn name(cargo_home: &Path, targets: &BTreeSet<PathBuf>) -> Result<()> {
    for target in targets {
        fs::create_dir_all(target).map_err(at(target))?;
    }
    let path = cargo_home.join(TARGET_DIRS);
    let lines: String = (targets.iter())
        .map(|target| format!("{}\n", target.display()))
        .collect();
    fs::write(&path, lines).map_err(at(&path))
}

fn read<'a>(cargo_home: &Path, target: &Path, crates: Option<&'a Path>) -> Result<Home<'a>> {
    let mut targets = built_from(cargo_home)?;
    let nothing_is_built = targets.is_empty() && !holds_units(target)?;
    targets.insert(target.to_path_buf());
    let sources = cargo_home.join(SOURCES);
    let mut stale = Vec::new();
    let mut needless = Vec::new();
    for registry in folders_in(&sources)? {
        for crate_name in names_in(&registry)? {
            let here = registry.join(crate_name);
            let held = (crates.zip(here.strip_prefix(&sources).ok()))
                .map(|(crates, named)| crates.join(named))
                .filter(|held| held.is_dir());
            match fs::read_link(&here) {
                Ok(to) if held.as_ref() != Some(&to) => stale.push(here),
                Err(_) if held.is_some() && nothing_is_built => needless.push(here),
                Ok(_) | Err(_) => {}
            }
        }
    }
    Ok(Home {
        sources,
        crates,
        targets,
        stale,
        needless,
    })
}

fn links_laid(sources: &Path, crates: &Path) -> Result<()> {
    for registry in folders_in(crates)? {
        let Ok(named) = registry.strip_prefix(crates) else {
            continue;
        };
        let own = sources.join(named);
        fs::create_dir_all(&own).map_err(at(&own))?;
        for crate_name in names_in(&registry)? {
            let here = own.join(&crate_name);
            let is_there = fs::symlink_metadata(&here).is_ok();
            if !is_there {
                std::os::unix::fs::symlink(registry.join(&crate_name), &here).map_err(at(&here))?;
            }
        }
    }
    Ok(())
}

fn settle(cargo_home: &Path, home: &Home<'_>) -> Result<()> {
    for target in &home.targets {
        forgotten(target, &home.stale)?;
    }
    for link in &home.stale {
        fs::remove_file(link).map_err(at(link))?;
    }
    for copy in &home.needless {
        fs::remove_dir_all(copy).map_err(at(copy))?;
    }
    (home.crates).map_or(Ok(()), |crates| links_laid(&home.sources, crates))?;
    name(cargo_home, &home.targets)
}

pub fn before_a_call(cargo_home: &Path, target: &Path, crates: Option<&Path>) -> Result<()> {
    fs::create_dir_all(cargo_home).map_err(at(cargo_home))?;
    let nobody_unpacks = locked(cargo_home, LOCKED_TO_UNPACK)?;
    let home = read(cargo_home, target, crates)?;
    let nothing_leaves = home.stale.is_empty() && home.needless.is_empty();
    if nothing_leaves {
        return settle(cargo_home, &home);
    }
    drop(nobody_unpacks);
    let _nobody_builds = locked(cargo_home, SHARED_TO_BUILD)?;
    let _nobody_unpacks = locked(cargo_home, LOCKED_TO_UNPACK)?;
    settle(cargo_home, &read(cargo_home, target, crates)?)
}
