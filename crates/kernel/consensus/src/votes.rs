//! Each validator's newest finalize vote this node's engine heard, as the height of the block it voted
//! for: a vote counts once this node applied the block it names. The engine reports its journal's votes
//! again as it starts, so this node's own count only past the first block this process judged.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

use arc_swap::ArcSwap;

use chain_frame::block::Digest;
use commonware_actor::Feedback;
use commonware_consensus::Reporter;
use commonware_consensus::simplex::Listening;
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::simplex::types::{Activity, Finalize};
use commonware_consensus::types::Round;
use commonware_cryptography::ed25519::PublicKey;
use commonware_utils::ordered::Set;
use commonware_utils::{Faults as _, N3f1};
use tokio::sync::watch;

use crate::Cadence;
use crate::engine::VIEW_RETENTION;

/// The applied blocks a late vote can still name. The engine admits votes
/// down to `VIEW_RETENTION` views below its finalized view, a view holds
/// one block at most, and this node applies only finalized blocks, so a
/// vote the engine admits names one of the last `VIEW_RETENTION + 1`
/// applied blocks or one not applied yet; the rest is margin.
const APPLIED: usize = 2 * VIEW_RETENTION as usize;

/// Votes kept waiting for their block, newest rounds kept: bounds what a
/// lagging node, or a validator voting for digests no block has, can make
/// this node hold.
const PENDING: usize = 256;

#[derive(Clone, Default)]
pub struct Votes {
    book: Arc<Mutex<Book>>,
    heights: Arc<ArcSwap<BTreeMap<Vec<u8>, u64>>>,
    judged: Arc<OnceLock<u64>>,
    listening: Listening<PublicKey>,
    changed: watch::Sender<()>,
}

#[derive(Default)]
struct Book {
    /// The keys of the validators this node's engine is seated with, none
    /// while it runs no engine: the only votes the book takes.
    seated: BTreeSet<Vec<u8>>,
    skip_timeout: Duration,
    /// The blocks this node applied last, oldest first.
    applied: VecDeque<(Digest, u64)>,
    /// Voters' keys, by the round and digest they voted for, while the
    /// block is not applied here.
    pending: BTreeMap<(Round, Digest), Vec<Vec<u8>>>,
    /// Each validator key's newest counted height.
    signed: BTreeMap<Vec<u8>, u64>,
}

impl Votes {
    /// Counts the votes waiting for the block at `height` this node just
    /// applied, and keeps it for the votes still to come.
    pub fn applied(&self, digest: Digest, height: u64) {
        let mut book = self.book();
        let Book {
            applied,
            pending,
            signed,
            ..
        } = &mut *book;
        if applied.len() == APPLIED {
            applied.pop_front();
        }
        applied.push_back((digest, height));
        pending.retain(|(_, voted), voters| {
            if *voted != digest {
                return true;
            }
            for key in voters.drain(..) {
                raise(signed, key, height);
            }
            false
        });
        self.publish(&book);
    }

    /// Each validator key's height: the newest block this node applied
    /// that the validator sent this node's engine a finalize vote for.
    pub fn heights(&self) -> Arc<BTreeMap<Vec<u8>, u64>> {
        self.heights.load_full()
    }

    pub fn changes(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    pub fn signs(&self, key: &[u8]) -> bool {
        let signed = self.heights().get(key).copied();
        let judged = self.judged.get().copied();
        signed
            .zip(judged)
            .is_some_and(|(signed, judged)| signed > judged)
    }

    /// Whether a quorum of the validators signed the block at `height`, or one past it, that this
    /// node applied.
    pub fn a_quorum_signed(&self, height: u64) -> bool {
        let book = self.book();
        let seated = book.seated.len();
        let signed = book.signed.values().filter(|signed| **signed >= height);
        seated > 0 && signed.count() >= N3f1::quorum(seated) as usize
    }

    pub fn knows_the_others(&self, now: SystemTime) -> bool {
        let (seated, skip_timeout) = {
            let book = self.book();
            (book.seated.len(), book.skip_timeout)
        };
        let Some(others) = seated.checked_sub(1) else {
            return false;
        };
        let others_of_a_quorum = (N3f1::quorum(seated) as usize).saturating_sub(1);
        self.listening
            .knows_all(others, now, skip_timeout, others_of_a_quorum)
    }

    pub(crate) fn listening(&self) -> Listening<PublicKey> {
        self.listening.clone()
    }

    pub(crate) fn judged(&self, height: u64) {
        let _ = self.judged.set(height);
    }

    /// Forgets every vote and takes none until the next [`Votes::seat`].
    pub(crate) fn clear(&self) {
        let mut book = self.book();
        *book = Book::default();
        self.publish(&book);
    }

    /// Seats the book for an engine seated with `validators`: it takes only
    /// their votes and forgets every other key's, so a validator seated again
    /// after a demotion shows no height until it votes again.
    pub(crate) fn seat(&self, validators: &Set<PublicKey>, cadence: Cadence) {
        let mut book = self.book();
        book.skip_timeout = cadence.skip_timeout();
        let Book {
            seated,
            pending,
            signed,
            ..
        } = &mut *book;
        *seated = validators.iter().map(|key| key.as_ref().to_vec()).collect();
        signed.retain(|key, _| seated.contains(key));
        pending.retain(|_, voters| {
            voters.retain(|key| seated.contains(key));
            !voters.is_empty()
        });
        self.publish(&book);
    }

    /// The reporter for an engine seated with `validators`: it hands every
    /// activity to `next` unchanged and books each finalize vote first.
    pub(crate) fn recorder<R>(&self, next: R, validators: Set<PublicKey>) -> Recorder<R> {
        Recorder {
            next,
            votes: self.clone(),
            validators: Arc::new(validators),
        }
    }

    /// Books `finalize` under its signer's key in `validators`, the set its
    /// engine was seated with (the one the signer index points into).
    fn heard(&self, validators: &Set<PublicKey>, finalize: &Finalize<Scheme, Digest>) {
        let Some(key) = validators.get(usize::from(finalize.attestation.signer)) else {
            return;
        };
        let key = key.as_ref().to_vec();
        let proposal = &finalize.proposal;
        let mut book = self.book();
        let Book {
            seated,
            applied,
            pending,
            signed,
            ..
        } = &mut *book;
        // a dropped engine can report once more after its seat moved on
        if !seated.contains(&key) {
            return;
        }
        if let Some(&(_, height)) = applied.iter().find(|(id, _)| *id == proposal.payload) {
            raise(signed, key, height);
            self.publish(&book);
            return;
        }
        pending
            .entry((proposal.round, proposal.payload))
            .or_default()
            .push(key);
        if pending.len() > PENDING {
            pending.pop_first();
        }
    }

    fn book(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, book: &Book) {
        self.heights.store(Arc::new(book.signed.clone()));
        self.changed.send_replace(());
    }
}

/// A replayed or reordered vote never lowers a height.
fn raise(signed: &mut BTreeMap<Vec<u8>, u64>, key: Vec<u8>, height: u64) {
    let newest = signed.entry(key).or_insert(height);
    *newest = (*newest).max(height);
}

/// An engine's reporter. The engine reports a network vote before its
/// signature is checked, and one past the quorum is never checked; the
/// mesh authenticates its sender and the batcher refuses a sender that is
/// not the vote's signer. That is enough for a status row: a validator can
/// misstate only its own.
#[derive(Clone)]
pub(crate) struct Recorder<R> {
    next: R,
    votes: Votes,
    validators: Arc<Set<PublicKey>>,
}

impl<R> Reporter for Recorder<R>
where
    R: Reporter<Activity = Activity<Scheme, Digest>>,
{
    type Activity = Activity<Scheme, Digest>;

    fn report(&mut self, activity: Self::Activity) -> Feedback {
        if let Activity::Finalize(finalize) = &activity {
            self.votes.heard(&self.validators, finalize);
        }
        self.next.report(activity)
    }
}

#[cfg(test)]
mod tests {
    use commonware_consensus::simplex::types::Proposal;
    use commonware_consensus::types::{Epoch, View};
    use commonware_cryptography::{Signer as _, ed25519, sha256};

    use super::*;
    use crate::Timeouts;

    const NAMESPACE: &[u8] = b"votes";

    fn cadence() -> Cadence {
        Cadence::new(Duration::from_secs(1), Timeouts::default()).unwrap()
    }

    struct Seated {
        keys: Vec<ed25519::PrivateKey>,
        validators: Set<PublicKey>,
    }

    impl Seated {
        fn new() -> Seated {
            let mut keys: Vec<_> = (1..=4).map(ed25519::PrivateKey::from_seed).collect();
            keys.sort_by_key(|key| key.public_key());
            let validators =
                Set::try_from(keys.iter().map(|key| key.public_key()).collect::<Vec<_>>()).unwrap();
            Seated { keys, validators }
        }

        /// A book seated with these validators.
        fn votes(&self) -> Votes {
            let votes = Votes::default();
            votes.seat(&self.validators, cadence());
            votes
        }

        fn vote(&self, votes: &Votes, voter: usize, view: u64, id: Digest) {
            let scheme =
                Scheme::signer(NAMESPACE, self.validators.clone(), self.keys[voter].clone())
                    .unwrap();
            let proposal = Proposal::new(
                Round::new(Epoch::new(0), View::new(view)),
                View::new(view - 1),
                id,
            );
            votes.heard(
                &self.validators,
                &Finalize::sign(&scheme, proposal).unwrap(),
            );
        }

        fn height(&self, votes: &Votes, voter: usize) -> Option<u64> {
            let key = self.keys[voter].public_key();
            votes.heights().get(key.as_ref()).copied()
        }
    }

    fn block(n: u8) -> Digest {
        sha256::Digest([n; 32])
    }

    #[test]
    fn a_vote_after_its_block_is_applied_counts() {
        let seated = Seated::new();
        let votes = seated.votes();
        votes.applied(block(5), 5);
        // the quorum finalized block 5 and this node applied it; the
        // fourth vote arrives late and still counts
        seated.vote(&votes, 3, 7, block(5));
        assert_eq!(seated.height(&votes, 3), Some(5));
        assert_eq!(seated.height(&votes, 0), None, "a validator not heard");
    }

    #[test]
    fn a_quorum_signed_the_block_once_enough_votes_for_it_or_a_later_one_count_here() {
        let seated = Seated::new();
        let votes = seated.votes();
        votes.applied(block(5), 5);
        seated.vote(&votes, 0, 7, block(5));
        seated.vote(&votes, 1, 7, block(5));
        assert!(!votes.a_quorum_signed(5), "two of four");
        seated.vote(&votes, 2, 8, block(6));
        assert!(!votes.a_quorum_signed(5), "block 6 is not applied here");
        votes.applied(block(6), 6);
        assert!(votes.a_quorum_signed(5));
        assert!(!votes.a_quorum_signed(6), "one of four");
        votes.clear();
        assert!(!votes.a_quorum_signed(0), "no engine, so no quorum");
    }

    #[test]
    fn a_vote_ahead_of_this_node_waits_for_its_block() {
        let seated = Seated::new();
        let votes = seated.votes();
        votes.applied(block(5), 5);
        seated.vote(&votes, 0, 7, block(5));
        seated.vote(&votes, 0, 8, block(6));
        assert_eq!(seated.height(&votes, 0), Some(5), "block 6 is not applied");
        votes.applied(block(6), 6);
        assert_eq!(seated.height(&votes, 0), Some(6));
        // a vote replayed for an older block never lowers it
        seated.vote(&votes, 0, 7, block(5));
        assert_eq!(seated.height(&votes, 0), Some(6));
    }

    #[test]
    fn a_vote_for_a_block_never_applied_never_counts() {
        let seated = Seated::new();
        let votes = seated.votes();
        seated.vote(&votes, 1, 7, block(99));
        seated.vote(&votes, 2, 6, block(3));
        for height in 1..=3 {
            votes.applied(block(height), u64::from(height));
        }
        assert_eq!(seated.height(&votes, 1), None, "block 99 never applied");
        assert_eq!(seated.height(&votes, 2), Some(3));
    }

    #[test]
    fn a_validator_signs_here_once_its_vote_past_the_first_block_it_judged_is_applied() {
        let seated = Seated::new();
        let votes = seated.votes();
        let me = seated.keys[0].public_key();
        seated.vote(&votes, 0, 5, block(5));
        votes.applied(block(5), 5);
        assert!(!votes.signs(me.as_ref()), "a vote the journal gave back");
        votes.judged(6);
        votes.judged(7);
        votes.applied(block(6), 6);
        seated.vote(&votes, 0, 6, block(6));
        assert!(
            !votes.signs(me.as_ref()),
            "its journal may name this block too"
        );
        let mut changes = votes.changes();
        seated.vote(&votes, 0, 7, block(7));
        assert!(!votes.signs(me.as_ref()), "block 7 is not final");
        assert!(!changes.has_changed().unwrap());
        votes.applied(block(7), 7);
        assert!(changes.has_changed().unwrap());
        assert!(votes.signs(me.as_ref()));
        changes.mark_unchanged();
        votes.seat(&seated.validators, cadence());
        assert!(votes.signs(me.as_ref()), "a new epoch keeps what it gave");
    }

    #[test]
    fn the_waiting_votes_are_bounded_oldest_round_first() {
        let seated = Seated::new();
        let votes = seated.votes();
        seated.vote(&votes, 2, 3, block(1));
        for view in 100..100 + PENDING as u64 {
            seated.vote(&votes, 1, view, sha256::Digest([0xee; 32]));
        }
        let book = votes.book();
        assert_eq!(book.pending.len(), PENDING);
        assert!(
            book.pending
                .keys()
                .all(|(round, _)| round.view().get() >= 100),
            "the oldest round went first"
        );
    }

    #[test]
    fn clearing_forgets_every_vote() {
        let seated = Seated::new();
        let votes = seated.votes();
        votes.applied(block(5), 5);
        seated.vote(&votes, 0, 7, block(5));
        seated.vote(&votes, 1, 8, block(6));
        votes.clear();
        votes.applied(block(6), 6);
        assert!(votes.heights().is_empty());
    }

    #[test]
    fn a_node_that_is_seated_nowhere_or_hears_nobody_yet_does_not_know_the_others() {
        let knows = |votes: &Votes| votes.knows_the_others(SystemTime::UNIX_EPOCH);
        assert!(!knows(&Votes::default()));
        assert!(!knows(&Seated::new().votes()));
    }

    #[test]
    fn a_cleared_book_takes_no_vote_until_it_is_seated_again() {
        let seated = Seated::new();
        let votes = seated.votes();
        votes.applied(block(5), 5);
        votes.clear();
        votes.applied(block(5), 5);
        // the dropped engine's batcher reports once more
        seated.vote(&votes, 0, 7, block(5));
        assert!(votes.heights().is_empty());
        votes.seat(&seated.validators, cadence());
        seated.vote(&votes, 0, 7, block(5));
        assert_eq!(seated.height(&votes, 0), Some(5));
    }

    #[test]
    fn a_validator_seated_again_starts_with_no_height() {
        let seated = Seated::new();
        let votes = seated.votes();
        votes.applied(block(5), 5);
        seated.vote(&votes, 0, 7, block(5));
        seated.vote(&votes, 3, 7, block(5));
        seated.vote(&votes, 3, 8, block(6));
        // validator 3 is demoted; its old engine reports it once more
        let three: Vec<_> = seated.validators.iter().take(3).cloned().collect();
        votes.seat(&Set::try_from(three).unwrap(), cadence());
        seated.vote(&votes, 3, 8, block(6));
        votes.applied(block(6), 6);
        assert_eq!(seated.height(&votes, 0), Some(5));
        assert_eq!(seated.height(&votes, 3), None);
        // and seated again: nothing from its old seat survives
        votes.seat(&seated.validators, cadence());
        assert_eq!(seated.height(&votes, 3), None);
    }
}
