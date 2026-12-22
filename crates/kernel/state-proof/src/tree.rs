//! The form a commitment's root takes: SHA-256 over the number of leaves, the number of inactive
//! peaks where there are any, and the folded peaks. Every node, linked network and client checks
//! roots of this form, so it stays as it is whatever the library that holds the tree does.
use commonware_cryptography::sha256::Digest;
use commonware_cryptography::{Hasher as _, Sha256};
use commonware_storage::merkle::hasher::{Hasher, Standard};
use commonware_storage::merkle::{Bagging, Location, Position, mmr};

#[derive(Clone)]
pub struct Tree(Standard<Sha256>);

impl Tree {
    pub const fn new() -> Tree {
        Tree(Standard::new(Bagging::BackwardFold))
    }
}

impl Default for Tree {
    fn default() -> Tree {
        Tree::new()
    }
}

impl Hasher<mmr::Family> for Tree {
    type Digest = Digest;

    fn hash(&self, parts: &[&[u8]]) -> Digest {
        Sha256::hash(parts)
    }

    fn root_bagging(&self) -> Bagging {
        self.0.root_bagging()
    }

    fn node_digest_pair(
        &self,
        nodes: [(Position<mmr::Family>, &Digest, &Digest); 2],
    ) -> (Digest, Digest) {
        self.0.node_digest_pair(nodes)
    }

    fn root_with_folded_peaks<'a, I>(
        &self,
        leaves: Location<mmr::Family>,
        inactive_peaks_to_fold: usize,
        committed_inactive_peaks: usize,
        peak_digests: I,
    ) -> Option<Digest>
    where
        I: IntoIterator<Item = &'a Digest>,
        I::IntoIter: DoubleEndedIterator,
    {
        let leaves = leaves.as_u64().to_be_bytes();
        let mut peaks = peak_digests.into_iter();
        let Some(first) = peaks.next() else {
            let empty = inactive_peaks_to_fold == 0 && committed_inactive_peaks == 0;
            return empty.then(|| Sha256::hash(&[&leaves]));
        };
        let mut inactive = *first;
        for _ in 1..inactive_peaks_to_fold {
            inactive = Sha256::hash(&[&inactive, peaks.next()?]);
        }
        let folded = peaks
            .rev()
            .copied()
            .reduce(|folded, peak| Sha256::hash(&[&peak, &folded]))
            .map_or(inactive, |active| Sha256::hash(&[&inactive, &active]));
        if committed_inactive_peaks == 0 {
            return Some(Sha256::hash(&[&leaves, &folded]));
        }
        let committed = (committed_inactive_peaks as u64).to_be_bytes();
        Some(Sha256::hash(&[&leaves, &committed, &folded]))
    }
}
