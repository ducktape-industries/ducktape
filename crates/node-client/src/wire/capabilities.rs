//! What a node serves beyond its contract, answered at `/v1/capabilities` as names:
//! a client uses a capability only when its node names it, and passes over a name it does not know.

pub const FLUSHED: &str = "flushed";
pub const READS: &str = "reads";
pub const LANE_CALL: &str = "lane_call";
pub const FOLLOW: &str = "follow";
pub const SESSION: &str = "session";

pub const SERVED: &[&str] = &[FLUSHED, READS, LANE_CALL, FOLLOW, SESSION];
pub const SERVED_ON_THE_LANE: &[&str] = &[FLUSHED, READS, FOLLOW, SESSION];

pub fn served() -> Vec<String> {
    named(SERVED)
}

pub fn served_on_the_lane() -> Vec<String> {
    named(SERVED_ON_THE_LANE)
}

fn named(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}
