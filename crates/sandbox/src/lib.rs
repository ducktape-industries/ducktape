//! Confinement for a run: between fork and exec a child takes on Landlock rules (the folders it
//! may read and write, the TCP ports it may connect to, no signal or abstract socket outside it)
//! and a seccomp filter (no socket but stream TCP, no listen, no io_uring), on a kernel at Landlock `FLOOR`.
#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
mod elsewhere;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod landlock;

use std::path::PathBuf;

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
pub use elsewhere::{Confined, abi};
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use landlock::{Confined, abi};

pub const FLOOR: u32 = 6;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    pub connect: Vec<u16>,
}

#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("this kernel offers no Landlock ({0})")]
    Absent(std::io::Error),
    #[error(
        "this kernel's Landlock is ABI {found}, below ABI {FLOOR} (Linux 6.12), the first that keeps a run from signalling processes outside it"
    )]
    BelowFloor { found: u32 },
    #[error("this kernel offers no seccomp filter ({0}), which keeps a run to stream TCP sockets")]
    NoSeccomp(std::io::Error),
    #[error("{} cannot be opened for a Landlock rule: {error}", path.display())]
    Unopened {
        path: PathBuf,
        error: std::io::Error,
    },
    #[error("Landlock refused {step}: {error}")]
    Syscall {
        step: &'static str,
        error: std::io::Error,
    },
    #[error("a run is confined only on Linux, on x86_64 or aarch64")]
    Unsupported,
}
