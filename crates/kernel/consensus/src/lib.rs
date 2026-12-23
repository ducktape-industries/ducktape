mod anchor;
mod cadence;
mod catchup;
mod chain;
mod elector;
mod engine;
mod lanes;
mod lent;
mod marshal;
mod membership;
mod pace;
mod roster;
mod votes;

use commonware_runtime::{Clock, Metrics, Spawner, Storage};
use node::Dates;

pub use anchor::Anchor;
pub use cadence::{Cadence, CadenceError, Timeouts};
pub use chain::{App, Chain, Opening, unapplied};
pub use commonware_consensus::marshal::ancestry::Ancestry;
pub use engine::proposer;
pub use lanes::{EngineChannels, EngineMux, MarshalLanes, channel};
pub use marshal::{
    Certificate, Finalized, Marshal, MarshalError, MarshalMailbox, Stores, Transport, Vouched,
};
pub use membership::{Error as MembershipError, Membership, Standing};
pub use pace::Pace;
pub use roster::{Roster, validators_of};
pub use votes::Votes;

#[cfg(feature = "sim")]
pub use lanes::SimMesh;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub epoch_length: u64,
}

impl Network {
    pub fn epoch_after(&self, height: u64) -> u64 {
        (height + 1) / self.epoch_length
    }

    pub fn first(&self, epoch: u64) -> u64 {
        epoch * self.epoch_length
    }

    pub fn anchor(&self, epoch: u64) -> u64 {
        (epoch * self.epoch_length).saturating_sub(1)
    }

    pub fn closes_an_epoch(&self, height: u64) -> bool {
        (height + 1).is_multiple_of(self.epoch_length)
    }

    pub fn opens_an_epoch(&self, height: u64) -> bool {
        height > 0 && height.is_multiple_of(self.epoch_length)
    }

    pub fn anchors_anew(&self, applied: u64, tip: u64) -> bool {
        self.opens_an_epoch(applied) && applied == tip
    }
}

pub trait Context:
    Spawner + Clock + Dates + Storage + Metrics + rand_core::CryptoRng + Send + Sync + 'static
{
}

impl<E> Context for E where
    E: Spawner + Clock + Dates + Storage + Metrics + rand_core::CryptoRng + Send + Sync + 'static
{
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_is_anchored_anew_at_the_first_block_of_each_epoch_it_reaches() {
        let network = Network { epoch_length: 4 };
        let reached = (0..10).filter(|height| network.anchors_anew(*height, *height));
        assert_eq!(reached.collect::<Vec<_>>(), [4, 8]);
        assert!(!network.anchors_anew(4, 9), "a block it applied before");
    }
}
