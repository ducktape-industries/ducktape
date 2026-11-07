//! A node's home folder without the node: its keys, settings, egress config, logs and page.
//! noded and halo-node open a home through it.

pub mod archive;
mod config;
mod cpus;
pub mod egress;
mod logs;
mod page;
mod signal;
mod sockets;
mod workspace;

use abi::Refusal;

pub use config::{
    ConsensusSettings, DEFAULT_HTTP, DEFAULT_LOG, LightSettings, LoadSettings, MachineEntry,
    MachineSettings, Settings, memory_quantity, permits,
};
pub use cpus::CpuList;
pub use logs::{Logs, RING};
pub use page::{Page, cors, place as place_page, served as page_served, service as page_service};
pub use signal::signalled;
pub use sockets::settle_sockets;
pub use workspace::{Descriptor, HaloNode, MACHINE_SECRET, RUNTIME, Stamp, Workspace};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("{} is refused: {reason}", .path.display())]
    Settings {
        path: std::path::PathBuf,
        reason: String,
    },
    #[error("{count} is past the {most} a tokio semaphore holds")]
    PastPermits {
        count: std::num::NonZeroUsize,
        most: usize,
    },
    #[error("not hex: {0}")]
    Hex(#[from] hex::FromHexError),
    #[error("{0}")]
    Address(String),
    #[error("the workspace is corrupt: {0}")]
    Corrupt(String),
    #[error("{0}")]
    NetworkName(String),
    #[error("refused: {}: {}", .0.reason, .0.sentence)]
    Refused(Refusal),
    #[error("egress: {0}")]
    Egress(#[from] egress::Refused),
    #[error("machine.key is this workspace's identity key: a machine signs with a key of its own")]
    MachineIsIdentity,
    #[error(
        "{} holds no key: a node signs with a key its deployment names with --node-keys or one \
         minted in its own workspace, and a copy of another node's home holds none; open a copy \
         as `ducktape fork new`",
        .0.display()
    )]
    NoKey(std::path::PathBuf),
    #[error("{} already holds a key; `ducktape identity` prints it", .0.display())]
    KeyExists(std::path::PathBuf),
    #[error(
        "a fork signs only with a key minted in its own workspace, never with one --node-keys \
         names at {}",
        .0.display()
    )]
    ForeignForkKeys(std::path::PathBuf),
    #[error("setup: {0}")]
    Setup(String),
}

pub type Result<T> = std::result::Result<T, Error>;
