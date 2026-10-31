//! Confinement for a run: its command takes on rules (the folders it may read and write, the TCP
//! ports it may connect to, binding and listening only where `listen` says its network is its own,
//! no signal outside it) before it runs, by Landlock and seccomp at `FLOOR`, or Seatbelt on macOS.
#[cfg(not(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    target_os = "macos"
)))]
mod elsewhere;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod landlock;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "macos", test))]
mod seatbelt;

use std::fmt;
use std::path::PathBuf;

#[cfg(not(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    target_os = "macos"
)))]
pub use elsewhere::{Confined, backend};
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use landlock::{Confined, backend};
#[cfg(target_os = "macos")]
pub use macos::{Confined, backend};

pub const FLOOR: u32 = 6;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    pub connect: Vec<u16>,
    pub listen: bool,
}

/// What confines a run on this system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// Landlock at the ABI the kernel answers, with a seccomp filter.
    Landlock { abi: u32 },
    /// macOS Seatbelt, through `/usr/bin/sandbox-exec`.
    Seatbelt,
}

impl fmt::Display for Backend {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Backend::Landlock { abi } => write!(out, "Landlock ABI {abi} and seccomp"),
            Backend::Seatbelt => write!(out, "Seatbelt through /usr/bin/sandbox-exec"),
        }
    }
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
    #[error(
        "this macOS offers no /usr/bin/sandbox-exec ({0}), through which Seatbelt confines a run"
    )]
    NoSeatbelt(std::io::Error),
    #[error("{} cannot be opened for a rule: {error}", path.display())]
    Unopened {
        path: PathBuf,
        error: std::io::Error,
    },
    #[error("{} is no UTF-8 path, and a Seatbelt profile names paths as text", path.display())]
    NotUtf8 { path: PathBuf },
    #[error("Landlock refused {step}: {error}")]
    Syscall {
        step: &'static str,
        error: std::io::Error,
    },
    #[error(
        "a run is confined only on Linux (x86_64 or aarch64), by Landlock, or on macOS, by Seatbelt"
    )]
    Unsupported,
}
