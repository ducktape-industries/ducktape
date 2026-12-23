//! What a node knows of its network as `known-network` keeps it, in types of its own, so that a
//! lane gains a field without touching a file already on a disk.
use abi::role::halo::{Class, LaneId};
use borsh::{BorshDeserialize, BorshSerialize};
use halo::Lane;
use light::Trust;
use stored::Stored;

use super::{Member, Network};

#[derive(BorshSerialize, BorshDeserialize)]
pub(super) struct KeptNetwork {
    trust: Trust,
    members: Vec<Member>,
    lanes: Vec<KeptLane>,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct KeptLane {
    name: String,
    id: LaneId,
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

impl Stored for KeptNetwork {
    const RECORD: &'static str = "what the node knows of its network";
}

impl From<Network> for KeptNetwork {
    fn from(network: Network) -> KeptNetwork {
        let Network {
            trust,
            members,
            lanes,
        } = network;
        KeptNetwork {
            trust,
            members,
            lanes: lanes.into_iter().map(KeptLane::from).collect(),
        }
    }
}

impl From<KeptNetwork> for Network {
    fn from(kept: KeptNetwork) -> Network {
        Network {
            trust: kept.trust,
            members: kept.members,
            lanes: kept.lanes.into_iter().map(Lane::from).collect(),
        }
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
        KeptLane {
            name,
            id,
            cap: match cap {
                Class::Critical => KeptClass::Critical,
                Class::Member => KeptClass::Member,
                Class::Client => KeptClass::Client,
            },
            enabled,
            pinned,
            since,
        }
    }
}

impl From<KeptLane> for Lane {
    fn from(kept: KeptLane) -> Lane {
        Lane {
            name: kept.name,
            id: kept.id,
            cap: match kept.cap {
                KeptClass::Critical => Class::Critical,
                KeptClass::Member => Class::Member,
                KeptClass::Client => Class::Client,
            },
            enabled: kept.enabled,
            pinned: kept.pinned,
            since: kept.since,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lane(name: &str, id: LaneId, cap: Class) -> Lane {
        Lane {
            name: name.into(),
            id,
            cap,
            enabled: true,
            pinned: false,
            since: 464494,
        }
    }

    fn known() -> Network {
        Network {
            trust: Trust {
                network: "pond".into(),
                epoch_length: 600,
                epoch: 7,
                validators: vec![vec![0x11; 32], vec![0x22; 32]],
            },
            members: vec![Member {
                key: vec![0x11; 32],
                halo: Some("198.51.100.1:9100".into()),
                https: None,
                validator: true,
            }],
            lanes: vec![
                lane("ducktape/votes", 1, Class::Critical),
                lane("ducktape/blobs", 2, Class::Member),
                lane("ducktape/page", 3, Class::Client),
            ],
        }
    }

    #[test]
    fn the_first_layout_reads_and_is_what_this_release_writes() {
        let kept = hex::decode(include_str!("layout_1/network.hex").trim()).unwrap();
        let read = stored::decode::<KeptNetwork>(&kept).unwrap();
        assert_eq!(Network::from(read), known());
        assert_eq!(stored::encode(&KeptNetwork::from(known())), kept);
    }
}
