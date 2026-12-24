//! Stated delivery: a message to one peer whose sender is told its fate, so that nothing is asked
//! again on a timer (docs/mesh-frames.md). The frames, a link's credit and a requester's book are
//! here; the vendored p2p and resolver crates keep only the places that call them.
mod asked;
mod channel;
mod declared;
pub mod frame;
mod lanes;
mod ledger;
mod link;

use std::fmt::{self, Debug};

pub use asked::{Asked, Lost};
pub use channel::Stated;
pub use declared::{Activation, Declared};
pub use frame::Frame;
pub use lanes::Lanes;
pub use ledger::Written;
pub use link::{Broken, Ending, Handed, Hearing, Lane, Received, Ticket};

pub type Channel = u64;
pub type Token = u64;
pub type Link = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    NoLink,
    NotStated,
    NoSubchannel,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fate<P> {
    Queued { peer: P, token: Token, link: Link },
    Refused { peer: P, token: Token, why: Refusal },
    Ended { peer: P, link: Link },
    Credited { peer: P, link: Link, amount: u64 },
}

impl<P> Fate<P> {
    pub fn peer(&self) -> &P {
        match self {
            Fate::Queued { peer, .. }
            | Fate::Refused { peer, .. }
            | Fate::Ended { peer, .. }
            | Fate::Credited { peer, .. } => peer,
        }
    }
}

pub struct Delivery(Option<Box<dyn FnOnce() + Send>>);

impl Delivery {
    pub const fn none() -> Self {
        Delivery(None)
    }

    pub fn new(refuse: impl FnOnce() + Send + 'static) -> Self {
        Delivery(Some(Box::new(refuse)))
    }

    pub fn refuse(self) {
        if let Some(refuse) = self.0 {
            refuse();
        }
    }
}

impl Debug for Delivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Delivery").field(&self.0.is_some()).finish()
    }
}
