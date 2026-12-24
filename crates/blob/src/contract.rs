// The blobs program's contract: its ops, queries and replies, the bundle it records, and the
// keys it records them under. The blobs program, the host's Held check and the node's watcher read it.

use abi::AccountNumber;
use abi::BlobId;
use abi::open::Open;
use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};

use crate::{Collision, id_of, parse};

pub mod storage;

/// The halo lane a node gathers and serves blobs on, as the halo role's table names it.
pub const LANE: &str = "ducktape/blobs";
pub const BUNDLES: &[u8] = b"b/";
pub const INDEX: &[u8] = b"i/";
pub const NEXT: &[u8] = b"next";

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Entry {
    pub id: BlobId,
    pub len: u64,
    pub kind: String,
}

impl Entry {
    pub fn of(framed: &[u8]) -> Option<Entry> {
        let (header, _) = parse(framed)?;
        Some(Entry {
            id: id_of(abi::HashKind::Sha256, framed).ok()?,
            len: framed.len() as u64,
            kind: header.kind,
        })
    }

    pub fn names(&self, framed: &[u8]) -> Result<bool, Collision> {
        let Some((header, _)) = parse(framed) else {
            return Ok(false);
        };
        let sized = framed.len() as u64 == self.len;
        let kinded = header.kind == self.kind;
        let hashed = id_of(self.id.kind(), framed)? == self.id;
        Ok(sized && kinded && hashed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Op {
    Put {
        blobs: Vec<Entry>,
    },
    Receipt {
        bundle: u64,
    },
    /// Ends the sender's own bundles' custody of every listed blob that stays readable without it.
    /// Those bundles name it no more.
    Taken {
        blobs: Vec<BlobId>,
    },
    /// Ends the sender's own bundles' custody, over the bundles recorded from `from` up to `to`, of every blob of
    /// `kind` they name, a bounded page of them a frame; it answers [`Released`]. Those bundles name it no more.
    Release {
        from: u64,
        to: u64,
        kind: String,
    },
    /// Indexes by putter, `limit` a frame, the bundles recorded before blobs indexed each one as
    /// it was put; it answers whether the walk reached the last bundle.
    Index {
        limit: u64,
    },
    /// Lists a storage, or changes what the one of this name is. The validators' vote alone.
    List {
        storage: storage::Storage,
    },
    /// Takes a storage off the list; what it has stays in its place. The validators' vote alone.
    Unlist {
        name: String,
    },
    /// How many storages have a body before a node lets go of it, 0 for never. The validators'
    /// vote alone.
    Copies {
        copies: u32,
    },
    /// Says the next page of the pass over what programs held before the network's first storage,
    /// with the header each body has. Its blobs are stowed once a quorum of the validators said the
    /// same page, so no block reads a body for it. Said by a validator's key.
    Stow {
        page: storage::Page,
    },
    /// Why a listed storage stopped, or none as it starts working, said by the program that runs it.
    Stand {
        label: storage::Label,
        stopped: Option<String>,
    },
    /// Says the sender is a program that runs storages, under this title; no title takes it back.
    Offer {
        title: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Query {
    Held {
        blob: BlobId,
    },
    Bundle {
        n: u64,
    },
    /// The storages, and how each does.
    Storages,
    /// What the network keeps of each of these blobs, or none for one that is not stowed.
    Stowed {
        blobs: Vec<BlobId>,
    },
    /// The programs that run storages, each with its title.
    Offers,
    /// How the node that answers is with the bodies no block reads.
    Stowage,
    /// The programs whose blocks read bodies that the network's first storage would refuse them.
    Readers,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Custody {
    Receipted(Vec<Vec<u8>>),
    Held { since: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Bundle {
    pub putter: AccountNumber,
    pub height: u64,
    pub blobs: Vec<Entry>,
    pub custody: Custody,
}

impl Bundle {
    pub fn held(&self) -> bool {
        matches!(self.custody, Custody::Held { .. })
    }

    pub fn held_since(&self) -> Option<u64> {
        match self.custody {
            Custody::Held { since } => Some(since),
            Custody::Receipted(_) => None,
        }
    }

    pub fn receipted_by(&self, key: &[u8]) -> bool {
        match &self.custody {
            Custody::Receipted(keys) => keys.iter().any(|held| held == key),
            Custody::Held { .. } => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Holding {
    pub bundle: u64,
    pub len: u64,
    pub kind: String,
    pub since: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Released {
    pub released: u64,
    pub next: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Reply {
    Held(Option<Holding>),
    Bundle(Option<Bundle>),
    Storages(Open<storage::Storages>),
    /// What the network keeps of each blob asked of, in order.
    Stowed(Vec<Option<Open<abi::stowed::Stowed>>>),
    Offers(Vec<Open<storage::Offered>>),
    Stowage(Open<abi::stowed::Stowage>),
    Readers(Open<abi::stowed::Readers>),
}

pub fn held_since(stored: Option<&[u8]>) -> Option<u64> {
    let bundle: Bundle = abi::decode(stored?).ok()?;
    bundle.held_since()
}

pub fn bundle_key(n: u64) -> Vec<u8> {
    [BUNDLES, &n.to_be_bytes()].concat()
}

pub fn bundle_of(key: &[u8]) -> Option<u64> {
    let number = key.strip_prefix(BUNDLES)?;
    Some(u64::from_be_bytes(number.try_into().ok()?))
}

pub fn index_prefix(id: &BlobId) -> Vec<u8> {
    [INDEX, &abi::encode(id)].concat()
}

pub fn index_key(id: &BlobId, n: u64) -> Vec<u8> {
    [index_prefix(id), n.to_be_bytes().to_vec()].concat()
}

pub fn index_blob(key: &[u8]) -> Option<BlobId> {
    let named = key.strip_prefix(INDEX)?;
    let id = named.get(..named.len().checked_sub(size_of::<u64>())?)?;
    abi::decode(id).ok()
}

pub fn indexed_bundle(key: &[u8], id: &BlobId) -> Option<u64> {
    let number = key.strip_prefix(index_prefix(id).as_slice())?;
    Some(u64::from_be_bytes(number.try_into().ok()?))
}

pub fn quorum(validators: usize) -> usize {
    validators - validators.saturating_sub(1) / 3
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame;

    #[test]
    fn an_entry_names_only_the_bytes_it_was_made_of() {
        let framed = frame("pack", b"PACK").unwrap();
        let entry = Entry::of(&framed).unwrap();
        assert_eq!(entry.kind, "pack");
        assert_eq!(entry.len, framed.len() as u64);
        assert_eq!(entry.names(&framed), Ok(true));
        let other = frame("blob", b"PACK").unwrap();
        assert_eq!(entry.names(&other), Ok(false));
        let mislabelled = Entry {
            kind: "blob".into(),
            ..entry.clone()
        };
        assert_eq!(mislabelled.names(&framed), Ok(false));
        assert!(Entry::of(b"not framed").is_none());
    }

    #[test]
    fn a_bundle_key_reads_back_its_number_and_an_index_key_its_bundle_and_blob() {
        assert_eq!(bundle_of(&bundle_key(7)), Some(7));
        assert_eq!(bundle_of(b"b/short"), None);
        assert_eq!(bundle_of(NEXT), None);
        let id = BlobId::Sha256([3; 32]);
        let other = BlobId::Sha256([4; 32]);
        assert_eq!(indexed_bundle(&index_key(&id, 9), &id), Some(9));
        assert_eq!(indexed_bundle(&index_key(&other, 9), &id), None);
        assert_eq!(index_blob(&index_key(&id, 9)), Some(id));
        assert_eq!(index_blob(&bundle_key(9)), None);
        assert_eq!(index_blob(INDEX), None);
    }

    fn bundle(custody: Custody) -> Bundle {
        Bundle {
            putter: 1,
            height: 4,
            blobs: Vec::new(),
            custody,
        }
    }

    #[test]
    fn a_stored_bundle_is_held_since_its_height_only_once_held() {
        let held = abi::encode(&bundle(Custody::Held { since: 11 }));
        let receipted = abi::encode(&bundle(Custody::Receipted(vec![vec![1]])));
        assert_eq!(held_since(Some(&held)), Some(11));
        assert_eq!(held_since(Some(&receipted)), None);
        assert_eq!(held_since(None), None);
        assert_eq!(held_since(Some(b"not a bundle")), None);
    }

    #[test]
    fn a_quorum_is_all_but_the_faults_a_set_tolerates() {
        assert_eq!(quorum(1), 1);
        assert_eq!(quorum(3), 3);
        assert_eq!(quorum(4), 3);
        assert_eq!(quorum(7), 5);
        assert_eq!(quorum(0), 0);
    }
}
