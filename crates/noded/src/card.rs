//! The card this node signs of its network, by which whoever holds the network's link finds it: what
//! `/v1/card` answers, and what `registering` hands each coordinator that is to find the network.
pub(crate) mod registering;
#[cfg(test)]
mod tests;
pub(crate) mod whom;

use abi::protocol::{Beginning, START, Start};
use abi::role::halo::{Coordinator, Coordinators, OPENS_BY_LINK};
use abi::{Refusal, reason, role};
use commonware_cryptography::ed25519::PublicKey;
use finding::{Card, Founding, Genesis, Signed};
use host::Layer;
use light::{CertificateKind, Header, SetDigest};
use node::Node;

use crate::{Context, Daemon, Descriptor, Error, Result};

const MOST_IN_ONE_ASK: usize = finding::MOST_ASKED / 2;

/// How the network began, told again from what its state keeps. None on a fork, which nobody finds.
pub(crate) fn began<E: Context>(
    node: &Node<E>,
    descriptor: &Descriptor,
) -> Result<Option<Founding>> {
    let unnamed = Founding {
        network: descriptor.network.clone(),
        time: descriptor.time,
        beginning: None,
    };
    let named = beginning(node)?.map(|beginning| Founding {
        beginning: Some(beginning),
        ..unnamed.clone()
    });
    let genesis = node.host().genesis();
    let mut told = [Some(unnamed), named].into_iter().flatten();
    Ok(told.find(|founding| founding.genesis() == genesis))
}

fn beginning<E: Context>(node: &Node<E>) -> Result<Option<Beginning>> {
    let validators = node.host().role(role::VALIDATORS)?;
    let state = node.view(Layer::Confirmed);
    let kept = state
        .get(validators, START.as_bytes())
        .map_err(host::Error::from)?;
    let start = kept.and_then(|kept| abi::decode::<Start>(&kept).ok());
    let (Some(Start::Created(founding)), Some(validators)) = (start, node.epoch_validators(0)?)
    else {
        return Ok(None);
    };
    Ok(Some(Beginning {
        version: founding.version,
        epoch_length: founding.epoch_length,
        validators,
    }))
}

/// Those of the `listed` coordinators that the network has find it by its link.
pub(crate) fn finds<E: Context>(node: &Node<E>, listed: &Coordinators) -> Result<Coordinators> {
    let halo = node.host().role(role::HALO)?;
    let state = node.view(Layer::Confirmed);
    let kept = state
        .get(halo, OPENS_BY_LINK.as_bytes())
        .map_err(host::Error::from)?;
    let chosen = match kept {
        Some(kept) => abi::decode::<Vec<Vec<u8>>>(&kept).map_err(Error::Refused)?,
        None => Vec::new(),
    };
    let is_chosen = |coordinator: &&Coordinator| chosen.contains(&coordinator.key);
    Ok(Coordinators {
        sequence: listed.sequence,
        list: listed.list.iter().filter(is_chosen).cloned().collect(),
    })
}

fn uncarded(sentence: &str) -> Refusal {
    Refusal::new(reason::NOT_FOUND, sentence)
}

impl<E: Context> Daemon<E> {
    pub(crate) fn card(&self) -> std::result::Result<Card, Refusal> {
        let Some(founding) = self.founded.clone() else {
            return Err(uncarded(
                "a fork of a network has no card: nobody looks it up",
            ));
        };
        let Some((closed, opened)) = self.crosspond.newest_opened() else {
            return Err(uncarded(
                "this node holds no block it can prove yet, and a card carries the newest one's certificate",
            ));
        };
        if !closed.validators.contains(&self.identity) {
            return Err(uncarded(
                "this computer does not run the network: ask one that does for its card",
            ));
        }
        Ok(Card {
            founding,
            seated: self.trust(closed.epoch, &closed.validators),
            kind: CertificateKind::Ed25519SimplexFinalize,
            certificate: opened.certificate.clone(),
            anyone_joins: *self.anyone_joins.borrow(),
            coordinators: self.introducers.listed().borrow().clone(),
            computer: self.identity.clone(),
        })
    }

    fn trust(&self, epoch: u64, validators: &[Vec<u8>]) -> light::Trust {
        crate::run::trust_of(&self.descriptor, &self.network, epoch, validators)
    }

    /// The header of each change since the set of computers of that digest, the earliest first and as
    /// many as go in one ask: all that are kept where no change led to that set.
    async fn changes_since(&self, set: SetDigest) -> Result<Vec<Header>> {
        let mut steps = Vec::new();
        let mut after = None;
        loop {
            let asked = self
                .history
                .changes(host::NETWORK.into(), after, crate::wire::MOST_LISTED);
            let page = asked
                .await?
                .map_err(|unbuilt| Error::Corrupt(unbuilt.to_string()))?;
            for change in page.changes {
                let reached = self.trust(change.epoch, &change.header.validators).set();
                steps.push(change.header);
                if reached == set {
                    steps.clear();
                }
            }
            match page.next {
                Some(last) => after = Some(last),
                None => return Ok(in_one_ask(steps)),
            }
        }
    }
}

fn in_one_ask(steps: Vec<Header>) -> Vec<Header> {
    let mut bytes = 0;
    let fits = |(nth, step): &(usize, Header)| {
        bytes += abi::encode(step).len();
        *nth == 0 || bytes <= MOST_IN_ONE_ASK
    };
    let told = steps.into_iter().enumerate().take_while(fits);
    told.map(|(_, step)| step).collect()
}

impl<E: Context> registering::Tells for Daemon<E> {
    fn genesis(&self) -> Option<Genesis> {
        self.founded.as_ref().map(Founding::genesis)
    }

    fn went_on(&self, past: u64) -> bool {
        self.votes.a_quorum_signed(past + 1)
    }

    fn told(&self) -> Coordinators {
        self.introducers.told()
    }

    fn tells(&self, introducer: &PublicKey) -> bool {
        self.introducers.tells(introducer)
    }

    fn forgotten_by(&self, introducer: &PublicKey) {
        self.introducers.forgotten_by(introducer);
    }

    fn card(&self) -> Option<Card> {
        Daemon::card(self).ok()
    }

    fn sign(&self, card: &Card) -> Signed {
        card.sign(&self.key)
    }

    fn found(&self, by_its_link: bool) {
        let says = Some(by_its_link);
        self.found
            .send_if_modified(|found| std::mem::replace(found, says) != says);
    }

    async fn steps_since(&self, set: SetDigest) -> Vec<Header> {
        self.changes_since(set).await.unwrap_or_else(|error| {
            tracing::warn!(
                target: "ducktape::card",
                event = "steps_unread",
                %error,
                "how this network's computers changed does not read, so no introducer follows them"
            );
            Vec::new()
        })
    }
}
