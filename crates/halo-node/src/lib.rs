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
