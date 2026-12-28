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

use link::Room;

pub use asked::{Asked, Lost};
pub use channel::{Stated, Way};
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
    Linked { peer: P, link: Link },
    Queued { peer: P, token: Token, link: Link },
    Refused { peer: P, token: Token, why: Refusal },
    Ended { peer: P, link: Link },
    Credited { peer: P, link: Link, amount: u64 },
}

impl<P> Fate<P> {
    pub fn peer(&self) -> &P {
        match self {
            Fate::Linked { peer, .. }
            | Fate::Queued { peer, .. }
            | Fate::Refused { peer, .. }
            | Fate::Ended { peer, .. }
            | Fate::Credited { peer, .. } => peer,
        }
    }
}

/// A message's way back to its sender. The room it takes here is its sender's again once its reader
/// lets go of this, so a reader that keeps it until its work is done has each member wait for its own.
pub struct Delivery {
    refuse: Option<Box<dyn FnOnce() + Send>>,
    room: Option<Room>,
}

impl Delivery {
    pub const fn none() -> Self {
        Delivery {
            refuse: None,
            room: None,
        }
    }

    pub fn new(refuse: impl FnOnce() + Send + 'static) -> Self {
        Delivery {
            refuse: Some(Box::new(refuse)),
            room: None,
        }
    }

    pub(crate) fn holding(room: Room, refuse: impl FnOnce() + Send + 'static) -> Self {
        Delivery {
            room: Some(room),
            ..Delivery::new(refuse)
        }
    }

    /// Whether the message came stated, so that its sender hears what becomes of it.
    pub fn is_stated(&self) -> bool {
        self.room.is_some()
    }

    pub fn refuse(mut self) {
        if let Some(refuse) = self.refuse.take() {
            refuse();
        }
    }
}

impl Debug for Delivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Delivery")
            .field(&self.refuse.is_some())
            .finish()
    }
}
