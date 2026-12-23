//! What a node's home holds beside node-home's layout: the stores a roll sets aside, the runtime
//! its commitments' logs are kept in, and the chain a network descriptor names.

use std::path::PathBuf;
use std::time::Duration;

use commonware_runtime::tokio::Config;
use consensus::{Cadence, CadenceError, Timeouts};
use node::Block;

use crate::{Descriptor, Result, Workspace};

pub(crate) const STORE_DIRS: [&str; 6] = [
    crate::activity::DIR,
    host::BLOBS_DIR,
    crate::history::DIR,
    node_home::RUNTIME,
    crate::snapshot::DIR,
    host::STATE_DIR,
];

pub fn runtime_config(workspace: &Workspace) -> Config {
    Config::new().with_storage_directory(workspace.runtime_dir())
}

pub(crate) fn set_aside(workspace: &Workspace, name: &str) -> Result<PathBuf> {
    let journals = consensus::journals(&workspace.descriptor()?.network);
    Ok(workspace.set_aside(name, &STORE_DIRS, &journals)?)
}

pub(crate) fn clear_unfounded(workspace: &Workspace, kept: &[&str]) -> Result<()> {
    let left: Vec<&str> = STORE_DIRS
        .into_iter()
        .chain([host::protocol::Recovery::FILE])
        .filter(|name| !kept.contains(name))
        .collect();
    Ok(workspace.clear_unfounded(&left)?)
}

pub trait DescriptorChain {
    fn genesis_block(&self) -> Block;
    fn cadence(&self, timeouts: Timeouts) -> std::result::Result<Cadence, CadenceError>;
}

impl DescriptorChain for Descriptor {
    fn genesis_block(&self) -> Block {
        Block::genesis(self.network.as_bytes(), self.time)
    }

    fn cadence(&self, timeouts: Timeouts) -> std::result::Result<Cadence, CadenceError> {
        Cadence::new(Duration::from_millis(self.block_time_ms), timeouts)
    }
}

#[cfg(test)]
mod tests {
    use super::set_aside;
    use crate::{Descriptor, Stamp, Workspace};

    #[test]
    fn setting_a_workspace_aside_leaves_its_vote_journals_in_its_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let descriptor = Descriptor {
            network: "n".into(),
            time: 0,
            block_time_ms: 1000,
        };
        let stamp = Stamp {
            contract: 9,
            from: 1,
        };
        workspace
            .mark_founded(&descriptor, &stamp, None::<&statesync::Anchor>)
            .unwrap();
        let journals = ["n-simplex-6", "n-simplex-7"];
        let others = ["n-blocks-z", "commitment-harness-log", "m-simplex-7"];
        for partition in journals.into_iter().chain(others) {
            let at = workspace.runtime_dir().join(partition);
            std::fs::create_dir_all(&at).unwrap();
            std::fs::write(at.join("0000"), partition).unwrap();
        }
        std::fs::create_dir_all(dir.path().join("state")).unwrap();
        let aside = set_aside(&workspace, "pre-roll-9").unwrap();
        for journal in journals {
            let kept = workspace.runtime_dir().join(journal).join("0000");
            assert_eq!(
                std::fs::read(&kept).ok(),
                Some(journal.as_bytes().to_vec()),
                "{journal}"
            );
            assert!(!aside.join("runtime").join(journal).exists(), "{journal}");
        }
        for other in others {
            let moved = aside.join("runtime").join(other).join("0000");
            assert_eq!(
                std::fs::read(&moved).ok(),
                Some(other.as_bytes().to_vec()),
                "{other}"
            );
            assert!(!workspace.runtime_dir().join(other).exists(), "{other}");
        }
        assert!(aside.join("state").exists());
        assert!(!dir.path().join("state").exists());
    }
}
