//! A node's client without the node: the wire its HTTP API speaks and the client that speaks it.
pub mod carrier;
mod client;
mod hold;
pub mod pieces;
#[cfg(feature = "sim")]
pub mod sim;
pub mod wire;

use abi::{BlobId, Refusal, reason};

pub use client::{
    Asks, BlobsHeld, Client, Handed, Heights, Keepalive, Leaf, PinnedHead, Pooled, Section, Socket,
    Tcp, Upload, Way, heads_over, known,
};
pub use hold::{HoldSource, Holder, Holding, Wanted};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Ws(Box<tokio_tungstenite::tungstenite::Error>),
    #[error("the node's answer does not decode: {}", .0.sentence)]
    Decode(Refusal),
    #[error("refused: {}: {}", .0.reason, .0.sentence)]
    Refused(Refusal),
    #[error("the node failed ({status}): {sentence}")]
    Failed { status: u16, sentence: String },
    #[error("the node closed its change stream")]
    Closed,
    #[error("the follow ended: {0}")]
    Unfollowed(String),
    #[error("the node's answer ended before every blob it counted")]
    Short,
    #[error("no block carried the frame before its anchor aged out")]
    Unlanded,
    #[error("the node took none of the put's bytes from {held} on")]
    Unheld { held: u64 },
    #[error("the forward ended before the far side's bytes did")]
    Cut,
    #[error("{0}")]
    Setup(String),
    #[error("the node lacks {} of the blobs the read lists", .0.len())]
    Missing(Vec<BlobId>),
    #[error("the node answered bytes that are not the blob {0:?}")]
    Misnamed(BlobId),
}

impl Error {
    pub fn corrupt(sentence: impl Into<String>) -> Error {
        Error::Decode(Refusal::new(reason::PROTOCOL, sentence))
    }
}

impl From<tokio_tungstenite::tungstenite::Error> for Error {
    fn from(error: tokio_tungstenite::tungstenite::Error) -> Error {
        Error::Ws(Box::new(error))
    }
}

impl From<pieces::Short> for Error {
    fn from(_: pieces::Short) -> Error {
        Error::Short
    }
}

pub type Result<T> = std::result::Result<T, Error>;

mod trust;

pub use trust::{Unfollowed, followed, named, recorded};
