//! A blob whose body no block reads, on a network that keeps such bodies in storages: members may
//! have let go of it, so what a block asks of it is answered from its roster and never from a node.
use crate::open::Open;
use crate::{BlobId, BorshDeserialize, BorshSchema, BorshSerialize, ProgramId};

crate::words! {
    /// Who a stowed blob is held for.
    pub enum HeldAs {
        /// Programs, none of whose blocks read it: a block is refused its body.
        Unread = 0,
        /// Programs, and blocks of one of them read it: every member has its body.
        Read = 1,
        /// No program, while an upload still names it: a block is refused its body.
        Uploaded = 2,
    }
}

/// What the network keeps of a stowed blob. `since` is the block its custody began: the same bytes
/// let go of by all and held again are another custody.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Stowed {
    pub kind: String,
    pub len: u64,
    pub since: u64,
    pub holding: HeldAs,
}

/// A blob the network is still to stow, with the kind and the length its body has.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Unstowed {
    pub id: BlobId,
    pub kind: String,
    pub len: u64,
}

/// The programs whose code, as it runs now, read in a block a body every holder of which says no
/// block of its reads: on a network that keeps such bodies in storages it is refused them.
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Readers {
    pub programs: Vec<ProgramId>,
}

/// Blobs, and the bytes of their bodies.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
)]
pub struct Amount {
    pub blobs: u64,
    pub bytes: u64,
}

/// How the node that answers is with the bodies no block reads: those on its disk (`here`), those
/// that are not (`gone`), let go of or still to come back, and what each storage told it. Another
/// node may be elsewhere with them.
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Stowage {
    pub here: Amount,
    pub gone: Amount,
    pub storages: Vec<Open<AtStorage>>,
}

/// What the storage of this label told a node it has, and why it did not answer when last asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct AtStorage {
    pub label: [u8; 32],
    pub has: Amount,
    pub unanswered: Option<String>,
}

impl Stowed {
    /// Whether a block is refused the body, so a member may let go of it.
    pub fn unread(&self) -> bool {
        self.holding != HeldAs::Read
    }
}

impl Stowage {
    pub fn at(&self, label: &[u8; 32]) -> Option<AtStorage> {
        let mut read = self.storages.iter().filter_map(Open::read);
        read.find(|at| at.label == *label)
    }
}
