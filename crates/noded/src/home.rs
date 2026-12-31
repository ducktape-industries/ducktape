//! What a node's home holds beside node-home's layout: the stores it is counted by, the runtime
//! its commitments' logs are kept in, and the chain a network descriptor names.

use std::num::NonZeroU64;
use std::time::Duration;

use commonware_runtime::tokio::Config;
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
    Config::new()
        .with_storage_directory(workspace.runtime_dir())
        .with_on_thread_start(disk::cpus::storing_thread)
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
    fn block_time(&self, in_force: Option<NonZeroU64>) -> Duration;
}

impl DescriptorChain for Descriptor {
    fn genesis_block(&self) -> Block {
        Block::genesis(self.network.as_bytes(), self.time)
    }

    fn block_time(&self, in_force: Option<NonZeroU64>) -> Duration {
        Duration::from_millis(in_force.map_or(self.block_time_ms, NonZeroU64::get))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The crates a home is not opened through name these themselves.
    #[test]
    fn what_a_node_stores_goes_with_it_as_it_is_taken_off_its_computer() {
        let elsewhere = [
            host::IMAGES_DIR,
            host::protocol::Recovery::FILE,
            program_client::SCHEMAS,
        ];
        for name in STORE_DIRS.into_iter().chain(elsewhere) {
            assert!(node_home::removal::is_a_nodes(name), "{name}");
        }
    }
}
