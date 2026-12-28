//! What a node serves beyond its contract, answered at `/v1/capabilities` as names:
//! a client uses a capability only when its node names it, and passes over a name it does not know.

pub const FLUSHED: &str = "flushed";
pub const READS: &str = "reads";
pub const LANE_CALL: &str = "lane_call";
pub const FOLLOW: &str = "follow";
pub const SESSION: &str = "session";
pub const SESSION_FOLLOWS: &str = "session_follows";
pub const SESSION_LANES: &str = "session_lanes";
pub const READ_PROTOCOL: &str = "read_protocol";
pub const TX_FIND: &str = "tx_find";
pub const BLOBS_RANGES_ZSTD: &str = "blobs_ranges_zstd";
pub const BLOBS_SIZES: &str = "blobs_sizes";
pub const TELLS: &str = "tells";

pub const SERVED: &[&str] = &[
    FLUSHED,
    READS,
    LANE_CALL,
    FOLLOW,
    SESSION,
    SESSION_FOLLOWS,
    SESSION_LANES,
    READ_PROTOCOL,
    TX_FIND,
    BLOBS_RANGES_ZSTD,
    BLOBS_SIZES,
    TELLS,
];

pub fn served() -> Vec<String> {
    named(SERVED)
}

fn named(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}
