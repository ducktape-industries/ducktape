//! What halo needs from the medium under it: authenticated byte streams, each telling when its far end
//! has gone, datagrams, whether a key links now, outlives a stream's link or is forgotten, and the
//! lane ids a linked key told. A `Medium` also keeps the links a halo asks for and tells as each comes
//! and goes.
//! Links (QUIC) is the real medium; the sim medium serves tests, which say what is linked.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use bytes::Bytes;
use commonware_cryptography::ed25519::PublicKey;
use connections::{Connections, Held};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;

use crate::LaneId;
use crate::plane::Refusal;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0} is not a member halo can reach")]
    Unreachable(PublicKey),
    #[error("the lane table serves no lane {0}")]
    NoLane(String),
    #[error("the path to {0} carries no datagrams")]
    NoDatagrams(PublicKey),
    #[error("the datagram is {0} bytes, past what the path carries")]
    Oversized(usize),
    #[error("the answer passed {0} bytes")]
    Overlong(u64),
    #[error("{member} refused the stream: {reason}")]
    Refused { member: PublicKey, reason: Refusal },
    #[error("{member} answered the stream's hello with {told}, which this build does not know")]
    Untold { member: PublicKey, told: u8 },
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// Ended once its far end lets it go before this end finishes it, or its link is lost.
pub trait Ends {
    fn ended(&self) -> impl Future<Output = ()> + Send + 'static;

    /// Whether an introducer carries its link: whoever is at the far end came by the network's link
    /// alone, whatever key it shows.
    fn introduced(&self) -> bool {
        false
    }

    /// The link it is one stream of, as this computer counts it.
    fn held(&self) -> &Held;

    /// Abandons the stream, so the peer reads a reset rather than a clean end.
    fn reset(self);
}

pub trait Transport: Send + Sync + 'static {
    type Stream: AsyncRead + AsyncWrite + Ends + Unpin + Send + 'static;

    fn connect(&self, to: &PublicKey) -> impl Future<Output = Result<Self::Stream, Error>> + Send;

    fn accept(&self) -> impl Future<Output = Option<(PublicKey, Self::Stream)>> + Send;

    fn send_datagram(
        &self,
        to: &PublicKey,
        frame: Bytes,
    ) -> impl Future<Output = Result<(), Error>> + Send;

    fn recv_datagram(&self) -> impl Future<Output = Option<(PublicKey, Bytes)>> + Send;

    fn served(&self, _lanes: Vec<(String, LaneId)>) {}

    fn on_forgotten(&self, _forget: impl Fn(&PublicKey) + Send + Sync + 'static) {}

    fn holds_link(&self, _to: &PublicKey) -> bool {
        false
    }

    /// Whether those who would hold a link to `key` say now that they hold none. A medium that cannot
    /// tell says no.
    fn away(&self, _key: &PublicKey) -> bool {
        false
    }

    fn outlived(
        &self,
        _to: &PublicKey,
        _stream: Self::Stream,
    ) -> impl Future<Output = bool> + Send {
        async { false }
    }

    fn lane_of(
        &self,
        to: &PublicKey,
        _name: &str,
    ) -> impl Future<Output = Result<LaneId, Error>> + Send {
        let unreachable = Error::Unreachable(to.clone());
        async move { Err(unreachable) }
    }
}

/// A transport that keeps a link to each key the halo's members name.
pub trait Medium: Transport {
    /// The seats of these keys changed.
    fn seated(&self, changed: Vec<PublicKey>);

    /// A holder peers these keys, or gives them another address.
    fn peered(&self, changed: Vec<PublicKey>);

    /// The last holder of each let go of it.
    fn unpeered(&self, gone: Vec<PublicKey>);

    fn linked(&self, key: &PublicKey) -> impl Future<Output = ()> + Send;

    fn unlinked(&self, key: &PublicKey) -> impl Future<Output = ()> + Send;

    fn link_changes(&self, key: &PublicKey) -> watch::Receiver<()>;

    fn told_lanes(&self, key: &PublicKey) -> watch::Receiver<Option<HashMap<String, LaneId>>>;

    /// Every connection to this computer, its links among them.
    fn connections(&self) -> &Arc<Connections>;
}
