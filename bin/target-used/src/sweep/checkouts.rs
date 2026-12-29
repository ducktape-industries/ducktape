//! The checkouts of git dependencies in a cargo home that no kept call built a package of. cargo checks
//! each commit a lock names out whole and leaves it for a month, so a cache line whose pins move a few
//! times a day would carry some eighty, each as large as its repository. One a later build names again
//! is checked out from cargo's own clone of the repository, which stays.
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::{Kept, folders_in};
use crate::error::Result;

const CHECKOUTS: &str = "git/checkouts";

fn holding(kept: &[Kept]) -> BTreeSet<PathBuf> {
    let manifests = kept.iter().filter_map(|message| match message {
        Kept::CompilerArtifact { manifest_path, .. } => fs::canonicalize(manifest_path).ok(),
        Kept::BuildScriptExecuted { .. } => None,
    });
    manifests
        .flat_map(|manifest| {
            (manifest.ancestors())
                .map(Path::to_path_buf)
                .collect::<Vec<_>>()
        })
        .collect()
}

pub(super) fn unused(cargo_home: &Path, kept: &[Kept]) -> Result<Vec<PathBuf>> {
    let used = holding(kept);
    let mut unused = Vec::new();
    for repository in folders_in(&cargo_home.join(CHECKOUTS))? {
        for checkout in folders_in(&repository)? {
            let stays = fs::canonicalize(&checkout).is_ok_and(|at| used.contains(&at));
            if !stays {
                unused.push(checkout);
            }
        }
    }
    Ok(unused)
}
