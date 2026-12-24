//! The storages of the blobs program: the rows it keeps of the places that have the bodies no block
//! reads, and what a node asks such a place on its lane. Which place has which body is no row: each
//! node asks the places itself, and lets go of a body once as many as `COPIES` say have it.

use abi::open::Open;
use abi::stowed::{Stowed, Unstowed};
use abi::{BlobId, HashKind};
use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};

use crate::{Collision, id_of};

/// A storage of the network, by its name.
pub const STORAGES: &[u8] = b"s/";
/// How each storage does, by its label.
pub const STANDINGS: &[u8] = b"t/";
/// How many storages have a body before a node lets go of it, 0 for never.
pub const COPIES: &[u8] = b"copies";
/// How far the blobs programs held before the network's first storage are stowed: a [`Stowing`].
/// While this row is here, blocks are refused the bodies their holders say no block reads.
pub const STOWING: &[u8] = b"stowing";
/// The [`Page::id`] of the page each validator said last, by its key.
pub const SAID: &[u8] = b"said/";

/// The most blobs a [`Page`] names, and one `Ask::Have` or `Ask::Drop`.
pub const PAGE: usize = 64;

/// The most bytes of a reason a storage gives: why it stopped, and why a blob is not as asked. Who
/// keeps one refuses more, and who asks for one reads no more.
pub const REASON: usize = 1 << 10;

/// What a storage wrote into its own place when it was made, so the place is known wherever it runs.
pub type Label = [u8; 32];

/// A place that has bodies for the network, listed by the validators' vote: `program` runs it on
/// the halo node `node`, where it answers `Ask` on `lane`.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Storage {
    pub name: String,
    pub label: Label,
    pub program: String,
    pub node: Vec<u8>,
    pub lane: String,
}

/// How a listed storage does, as the program that runs it says: `said` is the block it last spoke
/// at, and `stopped` why it takes and gives no body, or none while it works.
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Standing {
    pub said: u64,
    pub stopped: Option<String>,
}

/// The storages of a network, each with how it does if it said, and the copies a body needs
/// before a node lets go of it.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Storages {
    pub copies: u32,
    pub stowing: Option<Open<Stowing>>,
    pub storages: Vec<(Open<Storage>, Option<Open<Standing>>)>,
}

impl Storages {
    pub fn pass(&self) -> Option<Stowing> {
        self.stowing.as_ref().and_then(Open::read)
    }

    pub fn listed(&self) -> Vec<(Storage, Option<Standing>)> {
        let said = |standing: &Option<Open<Standing>>| standing.as_ref().and_then(Open::read);
        let rows = self.storages.iter();
        rows.filter_map(|(storage, standing)| Some((storage.read()?, said(standing))))
            .collect()
    }
}

/// A program that runs storages, and what a person calls that kind.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Offered {
    pub program: String,
    pub title: String,
}

/// A pass over every blob. It covers the `kinds` that programs had said no block of theirs reads as
/// it began, so a kind said since asks for another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
#[borsh(use_discriminant = true)]
#[repr(u8)]
pub enum Stowing {
    /// The blobs past `after` are still to look at, all of them for none.
    Past {
        after: Option<BlobId>,
        kinds: u64,
    } = 0,
    Done {
        kinds: u64,
    } = 1,
}

/// The next page of a pass as a validator's node found it: every blob past `after` up to `last`, or
/// to the end for none, of a kind one of its holders says no block reads, where that holder's entry
/// does not say so yet. `kinds` is how many kinds the pass covers.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Page {
    pub after: Option<BlobId>,
    pub last: Option<BlobId>,
    pub kinds: u64,
    pub blobs: Vec<Unstowed>,
}

impl Page {
    /// What two validators that found the same say alike.
    pub fn id(&self) -> BlobId {
        id_of(HashKind::Sha256, &abi::encode(self)).unwrap_or_else(|Collision(id)| id)
    }
}

/// One custody of a blob, which began at the block `since`: the same bytes let go of by all and
/// held again are another.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    BorshSerialize,
    BorshDeserialize,
    BorshSchema,
)]
pub struct Kept {
    pub id: BlobId,
    pub since: u64,
}

impl Kept {
    /// Whether what the network keeps of the blob is this custody of it.
    pub fn stands(&self, stowed: Option<&Stowed>) -> bool {
        stowed.is_some_and(|stowed| stowed.since == self.since)
    }
}

/// What a node asks a storage on its lane, whole in the stream's body. A storage believes the
/// network's state alone: it takes and deletes a body by what a block at `seen` or later says. Both
/// ends read with `abi::open::read`, so either may gain a field at the end of what it says.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
#[borsh(use_discriminant = true)]
#[repr(u8)]
pub enum Ask {
    /// The framed body. Answers `Body`, or `Lacks`.
    Get(Kept) = 0,
    /// Whether it has these bodies, once it took those it had not. Answers `Each`.
    Have { seen: u64, blobs: Vec<Kept> } = 1,
    /// Deletes the bodies of these custodies, which are over. Answers `Each`.
    Drop { seen: u64, blobs: Vec<Kept> } = 2,
}

/// What a storage answers, whole; a node checks a body against the id it asked for.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
#[borsh(use_discriminant = true)]
#[repr(u8)]
pub enum Answer {
    Body(Vec<u8>) = 0,
    Lacks = 1,
    /// Why the place does nothing now.
    Stopped(String) = 2,
    /// For each blob asked of, in order, none where it is as asked, else why it is not.
    Each(Vec<Option<String>>) = 3,
}

/// A reason as a storage gives it, cut to `REASON` bytes.
pub fn reason(mut why: String) -> String {
    why.truncate(why.floor_char_boundary(REASON));
    why
}

pub fn storage_key(name: &str) -> Vec<u8> {
    [STORAGES, name.as_bytes()].concat()
}

pub fn standing_key(label: &Label) -> Vec<u8> {
    [STANDINGS, label].concat()
}

pub fn said_key(validator: &[u8]) -> Vec<u8> {
    [SAID, validator].concat()
}
