//! The lanes table as the peer book keeps it, in types of its own: a halo of a later release
//! reads it, whatever the halo role's lane has grown by then.
use abi::role::halo::Class;
use borsh::{BorshDeserialize, BorshSerialize};
use halo::Lane;
use stored::Stored;

#[derive(BorshSerialize, BorshDeserialize)]
pub(super) struct KeptLanes(Vec<KeptLane>);

#[derive(BorshSerialize, BorshDeserialize)]
struct KeptLane {
    name: String,
    id: u8,
    cap: KeptClass,
    enabled: bool,
    pinned: bool,
    since: u64,
}

#[derive(BorshSerialize, BorshDeserialize)]
enum KeptClass {
    Critical,
    Member,
    Client,
}

impl Stored for KeptLanes {
    const RECORD: &'static str = "the lanes table kept in the peer book";
}

impl From<&[Lane]> for KeptLanes {
    fn from(lanes: &[Lane]) -> KeptLanes {
        KeptLanes(lanes.iter().cloned().map(KeptLane::from).collect())
    }
}

impl From<KeptLanes> for Vec<Lane> {
    fn from(KeptLanes(kept): KeptLanes) -> Vec<Lane> {
        kept.into_iter().map(Lane::from).collect()
    }
}

impl From<Lane> for KeptLane {
    fn from(lane: Lane) -> KeptLane {
        let Lane {
            name,
            id,
            cap,
            enabled,
            pinned,
            since,
        } = lane;
        let cap = match cap {
            Class::Critical => KeptClass::Critical,
            Class::Member => KeptClass::Member,
            Class::Client => KeptClass::Client,
        };
        KeptLane {
            name,
            id,
            cap,
            enabled,
            pinned,
            since,
        }
    }
}

impl From<KeptLane> for Lane {
    fn from(kept: KeptLane) -> Lane {
        let cap = match kept.cap {
            KeptClass::Critical => Class::Critical,
            KeptClass::Member => Class::Member,
            KeptClass::Client => Class::Client,
        };
        Lane {
            name: kept.name,
            id: kept.id,
            cap,
            enabled: kept.enabled,
            pinned: kept.pinned,
            since: kept.since,
        }
    }
}
