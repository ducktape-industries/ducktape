//! What a device goes by as it opens a network: the digest of the network's first block and of a set
//! of its computers the device has reason to trust. A card opens the network only where it names that
//! set, or each change since was signed by the computers before it.
use borsh::{BorshDeserialize, BorshSerialize};
use ducklink::{ChainId, NetworkLink};
use light::{Header, Refused, SetDigest, Trust};

use crate::asks::{Ask, Named};
use crate::card::{Card, Signed, Unfit};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, BorshSerialize, BorshDeserialize)]
pub struct GoesBy {
    pub genesis: [u8; 32],
    pub set: SetDigest,
}

/// What a device finds a network by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sought {
    /// Its link alone: the device takes the computers the introducer names.
    Id(ChainId),
    Known(GoesBy),
}

/// A network as an introducer answers it: the card one of its computers handed in, an earlier set of
/// its computers and the header of each change since.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Found {
    pub card: Signed,
    pub since: Trust,
    pub steps: Vec<Header>,
}

/// A network a card opens: the card and the computers it is known by from now on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Known {
    pub card: Card,
    pub seated: Trust,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Strange {
    #[error("the card is of another network")]
    Another,
    #[error("the card is another computer's than the one that gave it")]
    PassedOn,
    #[error("the card's computers do not follow on from the ones this device goes by")]
    Unfollowed,
    #[error("the card is unfit: {0}")]
    Unfit(#[from] Unfit),
    #[error("the card's computers did not sign its newest block: {0}")]
    Unfinalized(#[from] Refused),
}

impl From<&NetworkLink> for Sought {
    fn from(link: &NetworkLink) -> Sought {
        match &link.brings {
            None => Sought::Id(link.network.clone()),
            Some(brings) => Sought::Known(GoesBy {
                genesis: brings.genesis,
                set: brings.set,
            }),
        }
    }
}

impl Sought {
    pub fn ask(&self) -> Ask {
        match self {
            Sought::Id(id) => Ask::Find {
                network: Named::Id {
                    label: id.label.clone(),
                    salt: id.salt.clone(),
                },
                since: None,
            },
            Sought::Known(goes_by) => Ask::Find {
                network: Named::Whole(goes_by.genesis),
                since: Some(goes_by.set),
            },
        }
    }

    pub fn opened(&self, found: &Found) -> Result<Known, Strange> {
        match self {
            Sought::Id(id) => found.taken_on_its_word(id),
            Sought::Known(goes_by) => found.known_by(goes_by),
        }
    }

    /// The same where a `computer` this device linked with by itself gave it. Anybody can pass a card on, so only one of
    /// its own shows that the computer runs the network.
    pub fn opened_by(&self, found: &Found, computer: &[u8]) -> Result<Known, Strange> {
        let known = self.opened(found)?;
        match known.card.computer == computer {
            true => Ok(known),
            false => Err(Strange::PassedOn),
        }
    }
}

impl Known {
    pub fn goes_by(&self) -> GoesBy {
        GoesBy {
            genesis: self.card.founding.genesis(),
            set: self.seated.set(),
        }
    }
}

impl Found {
    fn known_by(&self, goes_by: &GoesBy) -> Result<Known, Strange> {
        let card = self.card.read()?;
        if card.founding.genesis() != goes_by.genesis {
            return Err(Strange::Another);
        }
        let seated = self.followed_from(goes_by.set).ok_or(Strange::Unfollowed)?;
        if seated.set() != card.seated.set() {
            return Err(Strange::Unfollowed);
        }
        card.stood(&seated)?;
        Ok(Known { card, seated })
    }

    /// The network as the introducer names it, for a device that holds nothing but its id.
    fn taken_on_its_word(&self, id: &ChainId) -> Result<Known, Strange> {
        let card = self.card.read()?;
        let named = card.founding.network == id.label;
        let begun = card.founding.genesis().starts_with(&id.salt);
        let is_the_one_asked_for = named && begun;
        if !is_the_one_asked_for {
            return Err(Strange::Another);
        }
        let seated = card.seated.clone();
        Ok(Known { card, seated })
    }

    fn followed_from(&self, set: SetDigest) -> Option<Trust> {
        let mut seated = self.since.clone();
        let mut trusted = seated.set() == set;
        for step in &self.steps {
            seated = match seated.accept(step) {
                Ok((next, _)) => next,
                Err(Refused::Earlier { .. }) => seated,
                Err(_) => return None,
            };
            trusted |= seated.set() == set;
        }
        trusted.then_some(seated)
    }
}

#[cfg(test)]
mod tests;
