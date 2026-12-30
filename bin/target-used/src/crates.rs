//! The crates of registries that the run's toolchain holds unpacked, in the folder the toolchain's env names as
//! `CRATES`, laid as cargo lays registry/src. A cargo home that keeps its own copy of each is most of the files a
//! cache line has, and the compute halo carries every one into each run and removes it after. So a sweep leaves a
//! link to a crate the toolchain holds, and the crate's folder where it holds none. Before a cargo call each link
//! this toolchain doesn't answer leaves, since cargo takes a crate that is there or unpacks one that isn't, and
//! fails on a link that leads nowhere.
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Result, at};
use crate::sweep::{folders_in, names_in};

const SOURCES: &str = "registry/src";

/// One name under a cargo home's registry/src, and where a toolchain that holds the crate keeps it.
struct Place {
    here: PathBuf,
    held: Option<PathBuf>,
}

impl Place {
    fn is_a_folder(&self) -> bool {
        fs::symlink_metadata(&self.here).is_ok_and(|meta| meta.is_dir())
    }

    fn is_a_stale_link(&self) -> bool {
        fs::read_link(&self.here).is_ok_and(|to| self.held.as_ref() != Some(&to))
    }
}

fn places(cargo_home: &Path, crates: Option<&Path>) -> Result<Vec<Place>> {
    let sources = cargo_home.join(SOURCES);
    let mut places = Vec::new();
    for registry in folders_in(&sources)? {
        for name in names_in(&registry)? {
            let here = registry.join(name);
            let held = (crates.zip(here.strip_prefix(&sources).ok()))
                .map(|(crates, named)| crates.join(named))
                .filter(|held| held.is_dir());
            places.push(Place { here, held });
        }
    }
    Ok(places)
}

pub fn linked(cargo_home: &Path, crates: Option<&Path>) -> Result<()> {
    let own = (places(cargo_home, crates)?.into_iter()).filter(Place::is_a_folder);
    for Place { here, held } in own {
        let Some(held) = held else { continue };
        fs::remove_dir_all(&here).map_err(at(&here))?;
        std::os::unix::fs::symlink(&held, &here).map_err(at(&here))?;
    }
    Ok(())
}

pub fn stale_links_gone(cargo_home: &Path, crates: Option<&Path>) -> Result<()> {
    let stale = (places(cargo_home, crates)?.into_iter()).filter(Place::is_a_stale_link);
    for place in stale {
        let removed = fs::remove_file(&place.here);
        let still_there = place.is_a_stale_link();
        if still_there {
            removed.map_err(at(&place.here))?;
        }
    }
    Ok(())
}
