//! What an introducer is asked over a stream of a link to it, one ask after another, and what it
//! answers to each. A card stands while the stream it was registered over does. After `Carrying` the
//! stream carries packets of the asker's own link to that computer, and nothing more is asked over it.
//! A browser that meets a computer sends that computer no packet through the introducer: over the
//! stream of `Offered`, after the answer, the introducer says where it sees the browser and nothing else.
use std::net::SocketAddr;

use borsh::{BorshDeserialize, BorshSerialize};
use light::{Header, SetDigest};

use crate::browser::{Met, Offered};
use crate::card::Signed;
use crate::goes_by::Found;

/// The longest ask and the longest answer, in bytes: a step holds a whole block.
pub const MOST_ASKED: usize = 8 << 20;

/// A network as a link names it.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Named {
    /// Its name and the first bytes of its first block's digest.
    Id { label: String, salt: Vec<u8> },
    /// The whole digest of its first block.
    Whole([u8; 32]),
}

/// 0 was a computer registering a network that had not chosen to be found, which no introducer takes.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
#[borsh(use_discriminant = true)]
#[repr(u8)]
pub enum Ask {
    /// From anyone: the card of a network, and how its computers changed since the set whose digest
    /// is given.
    Find {
        network: Named,
        since: Option<SetDigest>,
    } = 1,
    /// From anyone: a way to a computer of a network that is connected here.
    Carry {
        network: [u8; 32],
        computer: Vec<u8>,
    } = 2,
    /// From the introducer to that computer: what follows is a link somebody asked it to carry.
    Carried = 3,
    /// From a computer of a network that chose to be found through this introducer: its card, and the
    /// headers of the changes since the set the introducer holds.
    Register { card: Signed, steps: Vec<Header> } = 4,
    /// From a computer of a network that chose so no more: nothing of the network is to be kept. The
    /// steps are a registration's.
    Forget {
        network: [u8; 32],
        steps: Vec<Header>,
    } = 5,
    /// From anyone: what a browser offers a computer of a network that is connected here.
    Meet {
        network: [u8; 32],
        computer: Vec<u8>,
        offered: Offered,
    } = 6,
    /// From the introducer to that computer, which answers `Met` or `Not`. The stream stays open until
    /// the computer needs to hear no more of that browser.
    Offered(Offered) = 7,
    /// From the introducer to that computer, over the stream of `Offered` after `Met`: an address the
    /// browser sent the introducer a check from.
    Seen { at: SocketAddr } = 8,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Answer {
    Registered,
    /// The introducer holds an earlier set, by its digest: it wants the changes since.
    Behind {
        set: SetDigest,
    },
    Found(Found),
    Carrying,
    Not(Turned),
    /// Nothing is kept of the network, now or before.
    Forgotten,
    Met(Met),
}

/// Why an introducer did not do what it was asked.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, thiserror::Error)]
pub enum Turned {
    #[error("no network is registered by this id")]
    Unknown,
    #[error("none of the network's computers is connected")]
    Away,
    #[error("the introducer carries no links, or none any more today")]
    Uncarried,
    #[error("the network's first block names no computers, so the introducer's operator enters it")]
    Unentered,
    #[error("the card does not follow on from the computers held of this network")]
    Unfollowed,
    #[error("the card is unfit: {0}")]
    Unfit(String),
    #[error("the introducer could not keep the network")]
    Unkept,
    #[error("the introducer is older than this ask")]
    Unread,
    #[error("the introducer keeps no networks")]
    KeepsNone,
    #[error("the network's computer does not meet this browser: {0}")]
    Unmet(String),
    #[error("the key that signed the offer opens nothing on this network now")]
    Unopened,
    /// It ended the stream of `Offered` and said nothing.
    #[error("the network's computer runs a core from before browsers came through an introducer")]
    Unheard,
    #[error("the network has a web address, and what its links open is read there")]
    Addressed,
}

#[cfg(test)]
mod tests;
