// Each epoch's seats as consensus signs and verifies with them. The newest epoch asked for and the
// one before it are kept, the two a running node signs and verifies in; any other is read from the
// state's record each time, so what is kept does not grow with the epochs a network has lived.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::types::Epoch;
use commonware_cryptography::certificate::{Provider, Scheme as _, Scoped};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_utils::ordered::Set;

use crate::membership::Standing;

const KEPT: usize = 2;

type Recorded = Arc<dyn Fn(u64) -> Option<Set<PublicKey>> + Send + Sync>;

#[derive(Clone)]
pub struct Roster {
    namespace: Vec<u8>,
    me: Option<PrivateKey>,
    epochs: Arc<RwLock<BTreeMap<u64, Set<PublicKey>>>>,
    recorded: Recorded,
}

impl Roster {
    pub fn new(
        namespace: Vec<u8>,
        me: Option<PrivateKey>,
        recorded: impl Fn(u64) -> Option<Set<PublicKey>> + Send + Sync + 'static,
    ) -> Roster {
        Roster {
            namespace,
            me,
            epochs: Arc::default(),
            recorded: Arc::new(recorded),
        }
    }

    pub fn seat(&self, epoch: u64, validators: Set<PublicKey>) {
        let mut epochs = self
            .epochs
            .write()
            .expect("the roster lock is never poisoned");
        epochs.insert(epoch, validators);
        while epochs.len() > KEPT {
            epochs.pop_first();
        }
    }

    pub fn seated(&self, epoch: u64) -> Option<Set<PublicKey>> {
        let kept = self
            .epochs
            .read()
            .expect("the roster lock is never poisoned")
            .get(&epoch)
            .cloned();
        if kept.is_some() {
            return kept;
        }
        let recorded = (self.recorded)(epoch)?;
        self.seat(epoch, recorded.clone());
        Some(recorded)
    }

    /// Whether an epoch kept here seats `member`.
    pub(crate) fn seats(&self, member: &PublicKey) -> bool {
        let epochs = self
            .epochs
            .read()
            .expect("the roster lock is never poisoned");
        epochs
            .values()
            .any(|seats| seats.position(member).is_some())
    }

    pub fn scheme(&self, epoch: u64) -> Option<Scheme> {
        let validators = self.seated(epoch)?;
        let me = self.me.as_ref()?;
        Scheme::signer(&self.namespace, validators, me.clone())
    }

    pub fn verifier(&self, epoch: u64) -> Option<Scheme> {
        let validators = self.seated(epoch)?;
        Some(Scheme::verifier(&self.namespace, validators))
    }

    pub fn standing(&self, epoch: u64) -> Option<(Scheme, Standing)> {
        if let Some(signer) = self.scheme(epoch) {
            return Some((signer, Standing::Validator));
        }
        let verifier = self.verifier(epoch)?;
        let seats_someone = !verifier.participants().is_empty();
        seats_someone.then_some((verifier, Standing::Follower))
    }
}

impl Provider for Roster {
    type Scope = Epoch;
    type Scheme = Scheme;

    fn scoped(&self, epoch: Epoch) -> Option<Scoped<Scheme>> {
        let scheme = match self.scheme(epoch.get()) {
            Some(scheme) => Scoped::scheme(Arc::new(scheme)),
            None => Scoped::verifier(Arc::new(self.verifier(epoch.get())?)),
        };
        Some(scheme)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use commonware_cryptography::Signer as _;

    use super::*;

    fn key(seed: u64) -> PrivateKey {
        PrivateKey::from_seed(seed)
    }

    fn seats(seeds: &[u64]) -> Set<PublicKey> {
        let keys: Vec<PublicKey> = seeds.iter().map(|seed| key(*seed).public_key()).collect();
        Set::try_from(keys).unwrap()
    }

    fn standing_of(roster: &Roster, epoch: u64) -> Option<Standing> {
        roster.standing(epoch).map(|(_, standing)| standing)
    }

    #[test]
    fn a_seated_key_validates_an_unseated_one_follows_and_an_empty_epoch_seats_none() {
        let mine = Roster::new(b"ns".to_vec(), Some(key(1)), |_| None);
        mine.seat(3, seats(&[1, 2]));
        assert_eq!(standing_of(&mine, 3), Some(Standing::Validator));
        mine.seat(4, seats(&[2, 5]));
        mine.seat(5, seats(&[]));
        assert_eq!(standing_of(&mine, 4), Some(Standing::Follower));
        assert_eq!(standing_of(&mine, 5), None, "an epoch that seats no one");
        assert_eq!(standing_of(&mine, 6), None, "an epoch it never seated");
        let keyless = Roster::new(b"ns".to_vec(), None, |_| None);
        keyless.seat(3, seats(&[1, 2]));
        assert_eq!(standing_of(&keyless, 3), Some(Standing::Follower));
    }

    #[test]
    fn a_member_has_a_seat_while_one_of_the_two_newest_epochs_seats_it() {
        let roster = Roster::new(b"ns".to_vec(), None, |_| None);
        let has_a_seat = |seed| roster.seats(&key(seed).public_key());
        assert!(!has_a_seat(1));
        roster.seat(3, seats(&[1]));
        roster.seat(4, seats(&[2]));
        assert!(has_a_seat(1) && has_a_seat(2));
        roster.seat(5, seats(&[2]));
        assert!(!has_a_seat(1) && has_a_seat(2));
    }

    #[test]
    fn an_epoch_is_read_from_its_record_once_when_first_asked_and_an_unrecorded_one_each_time() {
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = reads.clone();
        let roster = Roster::new(b"ns".to_vec(), Some(key(1)), move |epoch| {
            counted.fetch_add(1, Ordering::SeqCst);
            (epoch == 7).then(|| seats(&[1, 2]))
        });
        assert_eq!(
            reads.load(Ordering::SeqCst),
            0,
            "a new roster reads no epoch"
        );
        assert_eq!(standing_of(&roster, 7), Some(Standing::Validator));
        assert_eq!(standing_of(&roster, 7), Some(Standing::Validator));
        assert_eq!(
            reads.load(Ordering::SeqCst),
            1,
            "a recorded epoch is read once and kept"
        );
        assert_eq!(standing_of(&roster, 8), None);
        assert_eq!(standing_of(&roster, 8), None);
        assert_eq!(
            reads.load(Ordering::SeqCst),
            5,
            "an unrecorded epoch is read each time it is asked, never kept as absent"
        );
        roster.seat(9, seats(&[2, 5]));
        assert_eq!(standing_of(&roster, 9), Some(Standing::Follower));
        assert_eq!(
            reads.load(Ordering::SeqCst),
            5,
            "a seated epoch reads no record"
        );
    }

    #[test]
    fn a_hundred_crossed_epochs_leave_the_newest_two_and_an_earlier_one_is_read_from_its_record() {
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = reads.clone();
        let roster = Roster::new(b"ns".to_vec(), Some(key(1)), move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Some(seats(&[1, 2]))
        });
        for epoch in 0..100 {
            roster.seat(epoch, seats(&[2, 5]));
        }
        let kept: Vec<u64> = roster.epochs.read().unwrap().keys().copied().collect();
        assert_eq!(kept, [98, 99]);
        for epoch in [98, 99] {
            assert_eq!(standing_of(&roster, epoch), Some(Standing::Follower));
        }
        assert_eq!(
            reads.load(Ordering::SeqCst),
            0,
            "a kept epoch reads no record"
        );
        assert_eq!(standing_of(&roster, 3), Some(Standing::Validator));
        assert_eq!(standing_of(&roster, 3), Some(Standing::Validator));
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        let kept: Vec<u64> = roster.epochs.read().unwrap().keys().copied().collect();
        assert_eq!(kept, [98, 99], "an old epoch asked for displaces neither");
    }
}
