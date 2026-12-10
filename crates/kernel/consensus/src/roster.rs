use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use commonware_codec::DecodeExt as _;
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::types::Epoch;
use commonware_cryptography::Signer as _;
use commonware_cryptography::certificate::{Provider, Scheme as _, Scoped};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_utils::ordered::Set;

use crate::membership::Standing;

#[derive(Clone)]
pub struct Roster {
    namespace: Vec<u8>,
    me: Option<PrivateKey>,
    epochs: Arc<RwLock<BTreeMap<u64, Set<PublicKey>>>>,
}

impl Roster {
    pub fn new(namespace: Vec<u8>, me: Option<PrivateKey>) -> Roster {
        Roster {
            namespace,
            me,
            epochs: Arc::default(),
        }
    }

    pub fn seat(&self, epoch: u64, validators: Set<PublicKey>) {
        self.epochs
            .write()
            .expect("the roster lock is never poisoned")
            .insert(epoch, validators);
    }

    pub fn seated(&self, epoch: u64) -> Option<Set<PublicKey>> {
        self.epochs
            .read()
            .expect("the roster lock is never poisoned")
            .get(&epoch)
            .cloned()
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

    pub fn participates(&self, epoch: u64) -> bool {
        let Some(me) = &self.me else {
            return false;
        };
        self.seated(epoch)
            .is_some_and(|validators| validators.position(&me.public_key()).is_some())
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

/// The seat set of an epoch from the keys its validators program answers
/// `Validators` with; never from its `Members`, which hold residents too.
pub fn validators_of(keys: &[Vec<u8>]) -> Option<Set<PublicKey>> {
    let keys: Vec<PublicKey> = keys
        .iter()
        .map(|key| PublicKey::decode(key.as_slice()))
        .collect::<Result<_, _>>()
        .ok()?;
    Set::try_from(keys).ok()
}

#[cfg(test)]
mod tests {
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
        let mine = Roster::new(b"ns".to_vec(), Some(key(1)));
        mine.seat(3, seats(&[1, 2]));
        mine.seat(4, seats(&[2, 5]));
        mine.seat(5, seats(&[]));
        assert_eq!(standing_of(&mine, 3), Some(Standing::Validator));
        assert_eq!(standing_of(&mine, 4), Some(Standing::Follower));
        assert_eq!(standing_of(&mine, 5), None, "an epoch that seats no one");
        assert_eq!(standing_of(&mine, 6), None, "an epoch it never seated");
        let keyless = Roster::new(b"ns".to_vec(), None);
        keyless.seat(3, seats(&[1, 2]));
        assert_eq!(standing_of(&keyless, 3), Some(Standing::Follower));
    }
}
