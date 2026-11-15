//! What a node serves beyond its contract, answered at `/v1/capabilities` as names:
//! a client uses a capability only when its node names it, and passes over a name it does not know.

pub const FLUSHED: &str = "flushed";
pub const READS: &str = "reads";
pub const FOUNDER_HALO: &str = "founder_halo";

pub const SERVED: &[&str] = &[FLUSHED, READS, FOUNDER_HALO];

pub fn served() -> Vec<String> {
    SERVED.iter().map(|name| name.to_string()).collect()
}
