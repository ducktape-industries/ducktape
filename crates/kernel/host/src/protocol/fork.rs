//! A stopped parent authorizes a solo branch at exactly its tip. No later parent signature
//! can speak for that branch.
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_cryptography::{Hasher as _, Sha256};

use super::{Activation, Error, Recovery, Result, Schedule, Start, Verified};
use crate::{Tip, namespace};

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Fork {
    pub parent: Vec<u8>,
    pub tip: Tip,
    pub root: [u8; 32],
    pub child: String,
    pub latest: Activation,
    pub frozen: Option<u64>,
    pub hash: [u8; 32],
}

impl Fork {
    fn digest(&self, proof: &Verified) -> [u8; 32] {
        let facts = abi::encode(&(
            &self.parent,
            self.tip,
            self.root,
            &self.child,
            self.latest,
            self.frozen,
            proof.start(),
            proof.settlement(),
        ));
        Sha256::hash(&[&facts]).0
    }

    pub(super) fn check(&self, proof: &Verified) -> Result<()> {
        if self.hash != self.digest(proof) || self.parent == self.child.as_bytes() {
            return Err(Error::ProtocolHistory);
        }
        Ok(())
    }
}

impl Recovery {
    pub(crate) fn branch(
        mut self,
        parent: Vec<u8>,
        tip: Tip,
        root: [u8; 32],
        child: String,
        schedule: Schedule,
    ) -> Result<Self> {
        let proof = self.authority.verify(&self.bundle)?;
        let frozen = self
            .fork
            .as_ref()
            .and_then(|previous| previous.frozen)
            .or_else(|| match proof.start() {
                Start::Imported { at, .. } if tip.height < *at => Some(tip.height),
                _ => None,
            });
        let mut fork = Fork {
            parent,
            tip,
            root,
            child,
            latest: schedule.next,
            frozen,
            hash: [0; 32],
        };
        fork.hash = fork.digest(&proof);
        self.fork = Some(fork);
        Ok(self)
    }
}

impl namespace::Activations {
    pub(super) fn frozen(history: &super::History, height: u64) -> Self {
        let mut history = history.clone();
        for at in [
            &mut history.layout,
            &mut history.reads,
            &mut history.measured_depth,
            &mut history.counted_depth,
            &mut history.renamed,
            &mut history.carrier,
            &mut history.kernel,
            &mut history.follows,
            &mut history.calls_follow,
        ] {
            *at = at.filter(|from| *from <= height);
        }
        history.preparation_responder = history
            .preparation_responder
            .filter(|pin| pin.from <= height);
        history.read_responder = history.read_responder.filter(|pin| pin.from <= height);
        Self::until(&history, u64::MAX)
    }
}
