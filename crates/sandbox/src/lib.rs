//! Confinement for a run: its command takes on rules (the folders it may read and write, its
//! network as `Net` says, Unix sockets of its own alone, no signal outside it) before it runs, by
//! Landlock and seccomp from `FLOOR`, below `SCOPES_FROM` beside namespaces of its own, or Seatbelt.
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
#[cfg(target_os = "macos")]
mod marked;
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
#[cfg(target_os = "macos")]
pub use marked::end_marked;

pub const FLOOR: u32 = 4;
pub const DEVICES_FROM: u32 = 5;
pub const SCOPES_FROM: u32 = 6;
pub const UNIX_FROM: u32 = 9;
pub const UDP_FROM: u32 = 10;

#[cfg(target_os = "linux")]
const SYSTEM_READ: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/etc",
    "/opt",
    "/proc",
    "/run/systemd/resolve",
    "/dev/random",
    "/dev/urandom",
];
#[cfg(target_os = "macos")]
const SYSTEM_READ: &[&str] = &seatbelt::SYSTEM_FOLDERS;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const SYSTEM_READ: &[&str] = &[];
const SYSTEM_WRITE: &[&str] = &["/dev/null", "/dev/zero", "/dev/full"];

/// What a command that opens terminals of its own writes. On Linux it is the folder of every terminal its
/// `/dev` holds, so it is given where that `/dev` is its own. On macOS it is the device that makes them,
/// by which a profile opens the ones made inside it and no other.
#[cfg(target_os = "linux")]
pub const TERMINALS: &str = "/dev/pts";
#[cfg(target_os = "macos")]
pub const TERMINALS: &str = seatbelt::TERMINAL_MAKER;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub const TERMINALS: &str = "/dev/ptmx";

pub fn system() -> Rules {
    Rules {
        read: existing(SYSTEM_READ),
        write: existing(SYSTEM_WRITE),
        net: Net::default(),
    }
}

fn existing(paths: &[&str]) -> Vec<PathBuf> {
    paths
        .iter()
        .map(PathBuf::from)
        .filter(|path| path.exists())
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    pub net: Net,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Net {
    /// TCP to `connect`, TCP and UDP to `peers`; `listen`: on Linux its own network, which keeps its
    /// UDP, and on macOS the computer's loopback, where it is reached and reaches `connect` alone.
    Ports {
        connect: Vec<u16>,
        peers: Vec<u16>,
        listen: bool,
    },
    /// The run's network is its own: any TCP or UDP socket, bound or connecting anywhere.
    /// Only Linux has one; Seatbelt refuses it.
    Own,
    Host,
}

impl Default for Net {
    fn default() -> Self {
        Net::Ports {
            connect: Vec::new(),
            peers: Vec::new(),
            listen: false,
        }
    }
}

/// Whose process ids a confined command can name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pids {
    /// The computer's: only Landlock's scope keeps its signals off the other processes.
    Shared,
    /// Those of a PID namespace of its own.
    Own,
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

impl Backend {
    pub fn unix(self) -> bool {
        match self {
            Backend::Landlock { abi } => abi >= UNIX_FROM,
            Backend::Seatbelt => false,
        }
    }

    pub fn scoped(self) -> Result<(), Refused> {
        match self {
            Backend::Landlock { abi } if abi < SCOPES_FROM => Err(Refused::Unscoped { found: abi }),
            Backend::Landlock { .. } | Backend::Seatbelt => Ok(()),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("this kernel offers no Landlock ({0})")]
    Absent(std::io::Error),
    #[error(
        "this kernel's Landlock is ABI {found}, below ABI {FLOOR} (Linux 6.7), the first that keeps a run to the TCP ports it is given"
    )]
    BelowFloor { found: u32 },
    #[error(
        "this kernel's Landlock is ABI {found}, below ABI {SCOPES_FROM} (Linux 6.12), the first that keeps a command with no namespaces of its own from signalling the computer's other processes"
    )]
    Unscoped { found: u32 },
    #[error(
        "this kernel offers no seccomp filter ({0}), which keeps a run to the sockets its network allows"
    )]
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
    #[error("Seatbelt gives a run no network of its own, so it confines none to one")]
    NoOwnNetwork,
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
