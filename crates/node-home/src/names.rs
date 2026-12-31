//! The name of each file and folder a node, or a halo, writes in its workspace. Whoever writes one there takes its name
//! from here, so that whoever takes a node off its computer (`removal.rs`) knows them all. The web apps a node unpacks
//! beside them are named by their contents (`web.rs`).
macro_rules! names {
    ($($name:ident = $file:literal,)*) => {
        $(pub const $name: &str = $file;)*

        pub(crate) const ALL: &[&str] = &[$($name),*];
    };
}

names! {
    ACTIVITY = "activity",
    ANCHOR = "anchor",
    APPS = "apps",
    BLOBS = "blobs",
    BLOBS_READ = "blobs-read",
    CARRIED = "carried-of-a-day",
    CHECKS = "checks",
    COMMAND_CHECK = "command-check",
    COORDINATORS = "coordinators.toml",
    COORDINATORS_LISTED = "coordinators",
    COORDINATORS_TOLD = "coordinators-told",
    CORE = "core",
    CORE_CHECK = "core-check",
    DESCRIPTOR = "network",
    FOUNDING = "open-founding",
    HALO = "halo",
    HALO_ATTACHED = "halo-attached.sock",
    HALO_CARRYING = "halo-carrying.sock",
    HALO_MEMBER = "halo-member.sock",
    HALO_NODE = "halo-node.toml",
    HALO_PEERS = "halo-peers.json",
    HALO_SOURCE = "halo-source.sock",
    HISTORY = "history",
    HOLD = "hold",
    HOLD_RECORD = "hold.toml",
    HTTP = "http",
    IDENTITY = "identity.key",
    IMAGES = "images",
    INTRODUCED = "introduced",
    JOINING = "joining",
    KNOWN_NETWORK = "known-network",
    LIGHT_TRUST = "light.trust",
    MEMBERS = "members.sock",
    NODE = "node.toml",
    OLDER_WAYS = "older-ways",
    OWNER = "owner",
    PLACED = "placed",
    PROCESS_LOGS = "process-logs",
    PROGRAMS = "bin",
    PROGRAM_LOGS = "program-logs",
    PROTOCOL = "protocol",
    REMEMBERED = "remembered",
    RUNTIME = "runtime",
    SCHEMAS = "schemas",
    SERVICE_LOG = "service.log",
    SESSIONS = "sessions",
    SETUP_CODE = "setup-code",
    SNAPSHOTS = "snapshots",
    SOURCE = "source",
    STARTS_AGAIN = "starts-again",
    STATE = "state",
    STOOD = "stood",
    STOPPED = "stopped-in-app",
    TOOLS = "tools",
    TURN = "turn",
    UNLISTED = "unlisted",
    UPDATES = "updates.json",
}

/// The folders the computer's owner set programs' files apart in. They are the owner's own, so they stay as a node is
/// taken off the computer.
pub const OUTSIDE: &str = "outside";
