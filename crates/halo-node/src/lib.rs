//! The halo node: a key with no node of its own that serves egress through any member's relay,
//! checking what the relay tells it against the chain, from the egress.toml its operator keeps.
mod attached;
pub mod egress;
mod light;
mod operated;
pub mod process;

pub use egress::accounts::SetupAccounts;
pub use egress::lane::{Upstream, serve_as_halo_node, serve_halo_node};
pub use light::{LightNode, Seek, Sought};
pub use tunnel::Tunnel;

mod tunnel;
pub use operated::run_halo_node;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Client(#[from] node_client::Error),
    #[error(transparent)]
    Home(#[from] node_home::Error),
    #[error(transparent)]
    Lane(#[from] halo::Taken),
    #[error("setup: {0}")]
    Setup(String),
    #[error("the node stopped")]
    Stopped,
    #[error("no relay node serves the egress lane: {0}")]
    Unrelayed(String),
    #[error("the egress relays told this halo node nothing for {0} blocks")]
    Silent(u64),
}

pub type Result<T> = std::result::Result<T, Error>;
