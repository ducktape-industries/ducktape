//! The current member set halo seats and dials: each member's key, the halo address it
//! registered on the chain if it has one, the HTTPS address it serves if any, and whether it votes;
//! the peers, members of linked networks halo dials for lanes; the coordinators the network meets
//! at and those a holder keeps for its peers; the keys that linked in; and the holders that welcome
//! strangers.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

use commonware_cryptography::ed25519::PublicKey;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seat {
    pub key: PublicKey,
    pub halo: Option<String>,
    pub https: Option<String>,
    pub validator: bool,
}

/// The addresses a kept key is reached at: the ones its seat says, and those it was given beside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Addresses {
    pub(crate) halo: Vec<String>,
    pub(crate) https: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seated {
    pub key: PublicKey,
    pub validator: bool,
}

#[derive(Default)]
pub struct Members {
    seats: RwLock<HashMap<PublicKey, Seat>>,
    coordinators: RwLock<HashMap<PublicKey, Seat>>,
    peers: RwLock<HashMap<PublicKey, Peered>>,
    held_coordinators: RwLock<HashMap<PublicKey, Peered>>,
    linked: RwLock<HashSet<PublicKey>>,
    welcoming: RwLock<BTreeSet<u64>>,
    holders: AtomicU64,
}

struct Peered {
    seat: Seat,
    /// Where its key is besides what the seat says, which a change of the seat leaves as it is.
    given: Vec<String>,
    holders: BTreeSet<u64>,
}

fn replace(
    table: &RwLock<HashMap<PublicKey, Seat>>,
    seats: impl IntoIterator<Item = Seat>,
) -> Vec<PublicKey> {
    let seated: HashMap<PublicKey, Seat> = seats
        .into_iter()
        .map(|seat| (seat.key.clone(), seat))
        .collect();
    let mut held = table.write().expect("the seats lock is never poisoned");
    let removed = held.keys().filter(|key| !seated.contains_key(*key));
    let moved = seated
        .iter()
        .filter(|(key, seat)| held.get(*key) != Some(*seat))
        .map(|(key, _)| key);
    let changed = removed.chain(moved).cloned().collect();
    *held = seated;
    changed
}

fn add_held(held: &mut HashMap<PublicKey, Peered>, holder: u64, seat: Seat) -> Option<PublicKey> {
    let key = seat.key.clone();
    let peered = held.entry(key.clone()).or_insert_with(|| Peered {
        seat: seat.clone(),
        given: Vec::new(),
        holders: BTreeSet::new(),
    });
    let moved = peered.holders.is_empty() || peered.seat != seat;
    peered.seat = seat;
    peered.holders.insert(holder);
    moved.then_some(key)
}

fn release_held(
    held: &mut HashMap<PublicKey, Peered>,
    holder: u64,
    still_named: impl Fn(&PublicKey) -> bool,
) -> Vec<PublicKey> {
    let mut gone = Vec::new();
    held.retain(|key, peered| {
        if still_named(key) {
            return true;
        }
        peered.holders.remove(&holder);
        let still_held = !peered.holders.is_empty();
        if !still_held {
            gone.push(key.clone());
        }
        still_held
    });
    gone
}

fn hold_in(
    table: &RwLock<HashMap<PublicKey, Peered>>,
    holder: u64,
    seats: impl IntoIterator<Item = Seat>,
) -> Vec<PublicKey> {
    let seats: Vec<Seat> = seats.into_iter().collect();
    let named: HashSet<PublicKey> = seats.iter().map(|seat| seat.key.clone()).collect();
    let mut held = table.write().expect("the seats lock is never poisoned");
    let mut changed = release_held(&mut held, holder, |key| named.contains(key));
    changed.extend(
        seats
            .into_iter()
            .filter_map(|seat| add_held(&mut held, holder, seat)),
    );
    changed
}

impl Members {
    pub fn seat(&self, seats: impl IntoIterator<Item = Seat>) -> Vec<PublicKey> {
        replace(&self.seats, seats)
    }

    pub fn coordinate(&self, coordinators: impl IntoIterator<Item = Seat>) -> Vec<PublicKey> {
        replace(&self.coordinators, coordinators)
    }

    pub(crate) fn listed_coordinators(&self) -> Vec<PublicKey> {
        let listed = self
            .coordinators
            .read()
            .expect("the seats lock is never poisoned");
        listed.keys().cloned().collect()
    }

    pub(crate) fn coordinator_keys(&self) -> Vec<PublicKey> {
        let listed = self
            .coordinators
            .read()
            .expect("the seats lock is never poisoned");
        let held = self
            .held_coordinators
            .read()
            .expect("the seats lock is never poisoned");
        let keys: BTreeSet<PublicKey> = listed.keys().chain(held.keys()).cloned().collect();
        keys.into_iter().collect()
    }

    pub fn coordinating(&self, key: &PublicKey) -> bool {
        let listed = self
            .coordinators
            .read()
            .expect("the seats lock is never poisoned")
            .contains_key(key);
        listed
            || self
                .held_coordinators
                .read()
                .expect("the seats lock is never poisoned")
                .contains_key(key)
    }

    pub fn holder(&self) -> u64 {
        self.holders.fetch_add(1, Ordering::Relaxed)
    }

    pub fn peer(&self, holder: u64, peers: impl IntoIterator<Item = Seat>) -> Vec<PublicKey> {
        let mut held = self
            .peers
            .write()
            .expect("the seats lock is never poisoned");
        peers
            .into_iter()
            .filter_map(|seat| add_held(&mut held, holder, seat))
            .collect()
    }

    /// Peers `key` at each of the addresses `at` too, in place of those it was given before.
    pub fn peer_at(&self, holder: u64, key: &PublicKey, at: Vec<String>) -> Option<PublicKey> {
        let mut held = self
            .peers
            .write()
            .expect("the seats lock is never poisoned");
        let peered = held.entry(key.clone()).or_insert_with(|| Peered {
            seat: Seat {
                key: key.clone(),
                halo: None,
                https: None,
                validator: false,
            },
            given: Vec::new(),
            holders: BTreeSet::new(),
        });
        let moved = peered.holders.is_empty() || peered.given != at;
        peered.given = at;
        peered.holders.insert(holder);
        moved.then(|| key.clone())
    }

    pub fn hold(
        &self,
        holder: u64,
        peers: impl IntoIterator<Item = Seat>,
        coordinators: impl IntoIterator<Item = Seat>,
    ) -> Vec<PublicKey> {
        let mut changed = hold_in(&self.peers, holder, peers);
        changed.extend(hold_in(&self.held_coordinators, holder, coordinators));
        changed
    }

    fn welcoming(&self) -> std::sync::RwLockWriteGuard<'_, BTreeSet<u64>> {
        self.welcoming
            .write()
            .expect("the seats lock is never poisoned")
    }

    pub fn welcome_strangers(&self, holder: u64) {
        self.welcoming().insert(holder);
    }

    pub fn welcomes_strangers(&self) -> bool {
        !self.welcoming().is_empty()
    }

    pub fn let_go(&self, holder: u64) -> Vec<PublicKey> {
        self.welcoming().remove(&holder);
        let mut gone = release_held(
            &mut self
                .peers
                .write()
                .expect("the seats lock is never poisoned"),
            holder,
            |_| false,
        );
        gone.extend(release_held(
            &mut self
                .held_coordinators
                .write()
                .expect("the seats lock is never poisoned"),
            holder,
            |_| false,
        ));
        gone
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, HashMap<PublicKey, Seat>> {
        self.seats.read().expect("the seats lock is never poisoned")
    }

    fn peers(&self) -> std::sync::RwLockReadGuard<'_, HashMap<PublicKey, Peered>> {
        self.peers.read().expect("the seats lock is never poisoned")
    }

    pub fn seated(&self, key: &PublicKey) -> bool {
        self.read().contains_key(key)
    }

    pub fn peered(&self, key: &PublicKey) -> bool {
        self.peers().contains_key(key)
    }

    fn linked(&self) -> std::sync::RwLockWriteGuard<'_, HashSet<PublicKey>> {
        self.linked
            .write()
            .expect("the seats lock is never poisoned")
    }

    pub fn kept(&self, key: &PublicKey) -> bool {
        self.seated(key) || self.peered(key) || self.coordinating(key)
    }

    pub(crate) fn kept_keys(&self) -> BTreeSet<PublicKey> {
        let mut keys: BTreeSet<PublicKey> = self.read().keys().cloned().collect();
        keys.extend(self.peers().keys().cloned());
        keys.extend(self.coordinator_keys());
        keys
    }

    pub fn link(&self, key: &PublicKey) -> bool {
        !self.kept(key) && self.linked().insert(key.clone())
    }

    pub fn unlink(&self, key: &PublicKey) -> bool {
        self.linked().remove(key)
    }

    pub fn dialable(&self, key: &PublicKey) -> bool {
        self.kept(key) || self.linked().contains(key)
    }

    pub fn validator(&self, key: &PublicKey) -> bool {
        self.read().get(key).is_some_and(|seat| seat.validator)
    }

    pub fn validators(&self) -> Vec<PublicKey> {
        (self.read().iter())
            .filter(|(_, seat)| seat.validator)
            .map(|(key, _)| key.clone())
            .collect()
    }

    pub(crate) fn addresses_if_kept(&self, key: &PublicKey) -> Option<Addresses> {
        let seat = self.seat_if_kept(key)?;
        let mut halo: Vec<String> = seat.halo.into_iter().collect();
        if let Some(peered) = self.peers().get(key) {
            let beside = peered.given.iter().filter(|at| !halo.contains(at));
            let beside: Vec<String> = beside.cloned().collect();
            halo.extend(beside);
        }
        Some(Addresses {
            halo,
            https: seat.https,
        })
    }

    fn seat_if_kept(&self, key: &PublicKey) -> Option<Seat> {
        if let Some(seat) = self.read().get(key) {
            return Some(seat.clone());
        }
        if let Some(peered) = self.peers().get(key) {
            return Some(peered.seat.clone());
        }
        if let Some(listed) = self
            .coordinators
            .read()
            .expect("the seats lock is never poisoned")
            .get(key)
        {
            return Some(listed.clone());
        }
        self.held_coordinators
            .read()
            .expect("the seats lock is never poisoned")
            .get(key)
            .map(|held| held.seat.clone())
    }

    pub fn halo(&self, key: &PublicKey) -> Option<String> {
        self.seat_if_kept(key)?.halo
    }

    pub fn https(&self, key: &PublicKey) -> Option<String> {
        self.seat_if_kept(key)?.https
    }

    pub fn https_asked(&self, me: &PublicKey) -> Vec<String> {
        let seats = self.read();
        let mine = seats.get(me).and_then(|seat| seat.https.clone());
        let mut others: Vec<(&PublicKey, &String)> = seats
            .values()
            .filter(|seat| seat.key != *me)
            .filter_map(|seat| Some((&seat.key, seat.https.as_ref()?)))
            .collect();
        others.sort();
        mine.into_iter()
            .chain(others.into_iter().map(|(_, https)| https.clone()))
            .collect()
    }

    pub fn others(&self, me: &PublicKey) -> Vec<Seated> {
        let mut others: Vec<Seated> = self
            .read()
            .values()
            .filter(|seat| seat.key != *me)
            .map(|seat| Seated {
                key: seat.key.clone(),
                validator: seat.validator,
            })
            .collect();
        others.sort_by(|one, other| one.key.cmp(&other.key));
        others
    }
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::{Signer as _, ed25519::PrivateKey};

    use super::*;

    fn key(seed: u64) -> PublicKey {
        PrivateKey::from_seed(seed).public_key()
    }

    fn seat(seed: u64, validator: bool) -> Seat {
        Seat {
            key: key(seed),
            halo: Some(format!("localhost:{seed}")),
            https: None,
            validator,
        }
    }

    #[test]
    fn a_reseat_names_the_members_it_adds_removes_or_moves() {
        let members = Members::default();
        let mut first = members.seat([seat(0, true), seat(1, true), seat(2, false)]);
        first.sort();
        let mut all = vec![key(0), key(1), key(2)];
        all.sort();
        assert_eq!(first, all);
        let moved = Seat {
            halo: Some("elsewhere.example.org:9".into()),
            ..seat(1, true)
        };
        let mut changed = members.seat([seat(0, true), moved, seat(2, true), seat(3, false)]);
        changed.sort();
        let mut expected = vec![key(1), key(2), key(3)];
        expected.sort();
        assert_eq!(changed, expected);
        assert_eq!(
            members.halo(&key(1)).as_deref(),
            Some("elsewhere.example.org:9")
        );
        let removed = members.seat([seat(0, true)]);
        assert_eq!(removed.len(), 3);
        assert!(members.seat([seat(0, true)]).is_empty());
    }

    #[test]
    fn the_others_are_every_seated_member_but_oneself_each_with_whether_it_votes() {
        let members = Members::default();
        members.seat([seat(0, true), seat(1, true), seat(2, false)]);
        members.peer(members.holder(), [seat(7, false)]);
        let mut expected = vec![(key(0), true), (key(2), false)];
        expected.sort();
        let others: Vec<(PublicKey, bool)> = members
            .others(&key(1))
            .into_iter()
            .map(|other| (other.key, other.validator))
            .collect();
        assert_eq!(others, expected);
        assert_eq!(members.others(&key(9)).len(), 3);
    }

    #[test]
    fn a_member_asks_its_own_https_first_then_the_others_in_key_order() {
        let members = Members::default();
        let served = |seed: u64| Seat {
            https: Some(format!("wss://member-{seed}.example")),
            ..seat(seed, true)
        };
        members.seat([served(1), served(2), seat(3, false), served(4)]);
        let mut others = vec![(key(1), 1), (key(4), 4)];
        others.sort();
        let expected: Vec<String> = std::iter::once(2)
            .chain(others.into_iter().map(|(_, seed)| seed))
            .map(|seed| format!("wss://member-{seed}.example"))
            .collect();
        assert_eq!(members.https_asked(&key(2)), expected);
        let unserved: Vec<String> = members.https_asked(&key(3));
        assert_eq!(unserved.len(), 3);
    }

    #[test]
    fn a_member_seated_with_no_halo_address_is_admitted_and_names_none() {
        let members = Members::default();
        let unaddressed = Seat {
            halo: None,
            ..seat(1, true)
        };
        members.seat([seat(0, true), unaddressed]);
        assert!(members.seated(&key(1)));
        assert_eq!(members.halo(&key(1)), None);
        assert_eq!(members.halo(&key(0)).as_deref(), Some("localhost:0"));
    }

    #[test]
    fn a_peer_is_dialed_at_its_addresses_but_is_no_member() {
        let members = Members::default();
        members.seat([seat(0, true), seat(1, false)]);
        let changed = members.peer(
            members.holder(),
            [Seat {
                https: Some("wss://peer.example".into()),
                ..seat(7, false)
            }],
        );
        assert_eq!(changed, vec![key(7)]);
        assert!(members.peered(&key(7)) && members.dialable(&key(7)));
        assert!(!members.seated(&key(7)) && !members.validator(&key(7)));
        assert_eq!(members.halo(&key(7)).as_deref(), Some("localhost:7"));
        assert_eq!(
            members.https(&key(7)).as_deref(),
            Some("wss://peer.example")
        );
        assert!(
            members
                .others(&key(0))
                .iter()
                .all(|other| other.key != key(7))
        );
        assert!(!members.peered(&key(1)) && members.dialable(&key(1)));
    }

    #[test]
    fn a_key_that_links_in_is_dialable_until_its_link_ends_and_is_never_kept() {
        let members = Members::default();
        members.seat([seat(0, true)]);
        assert!(members.link(&key(7)));
        assert!(members.dialable(&key(7)) && !members.kept(&key(7)));
        assert!(
            !members.link(&key(0)),
            "a seated key is kept, not linked in"
        );
        assert!(members.unlink(&key(7)));
        assert!(!members.dialable(&key(7)));
    }

    #[test]
    fn a_holders_keep_replaces_its_peers_and_coordinators_and_a_held_coordinator_coordinates() {
        let members = Members::default();
        let (one, two) = (members.holder(), members.holder());
        let unaddressed = Seat {
            halo: None,
            ..seat(7, false)
        };
        let mut changed = members.hold(one, [unaddressed, seat(8, false)], [seat(9, false)]);
        changed.sort();
        let mut expected = vec![key(7), key(8), key(9)];
        expected.sort();
        assert_eq!(changed, expected);
        assert!(members.coordinating(&key(9)) && members.kept(&key(9)));
        assert!(!members.seated(&key(9)) && !members.peered(&key(9)));
        assert_eq!(members.halo(&key(9)).as_deref(), Some("localhost:9"));
        assert!(members.peered(&key(7)) && members.halo(&key(7)).is_none());
        assert_eq!(members.coordinator_keys(), vec![key(9)]);
        assert!(members.peer(two, [seat(8, false)]).is_empty());
        assert!(
            members
                .hold(one, [seat(8, false)], [seat(9, false)])
                .contains(&key(7))
        );
        let mut released = members.hold(one, Vec::<Seat>::new(), Vec::<Seat>::new());
        released.sort();
        assert_eq!(released, vec![key(9)]);
        assert!(members.peered(&key(8)) && !members.coordinating(&key(9)));
        assert_eq!(members.let_go(two), vec![key(8)]);
        assert!(members.let_go(one).is_empty());
    }

    #[test]
    fn the_addresses_a_key_is_given_stand_beside_its_seat_until_others_are_or_its_holder_goes() {
        let members = Members::default();
        let holder = members.holder();
        let given = |at: &[&str]| at.iter().map(|at| (*at).to_owned()).collect::<Vec<_>>();
        let halo = |seed| members.addresses_if_kept(&key(seed)).unwrap().halo;
        let first = given(&["192.168.0.7:9100", "100.64.0.7:9100"]);
        assert_eq!(
            members.peer_at(holder, &key(7), first.clone()),
            Some(key(7))
        );
        assert!(members.peered(&key(7)));
        assert_eq!(members.halo(&key(7)), None);
        assert_eq!(halo(7), first);
        assert_eq!(members.peer_at(holder, &key(7), first.clone()), None);
        let unaddressed = Seat {
            halo: None,
            ..seat(7, false)
        };
        assert!(members.peer(holder, [unaddressed]).is_empty());
        assert_eq!(halo(7), first);
        members.seat([seat(7, false)]);
        assert_eq!(
            halo(7),
            ["localhost:7", "192.168.0.7:9100", "100.64.0.7:9100"]
        );
        let moved = given(&["192.168.0.9:9100", "localhost:7"]);
        assert_eq!(members.peer_at(holder, &key(7), moved), Some(key(7)));
        assert_eq!(halo(7), ["localhost:7", "192.168.0.9:9100"]);
        members.seat(Vec::new());
        assert_eq!(members.let_go(holder), vec![key(7)]);
        assert_eq!(members.addresses_if_kept(&key(7)), None);
    }

    #[test]
    fn a_key_stays_peered_while_any_holder_holds_it_and_goes_with_its_last() {
        let members = Members::default();
        let (one, two) = (members.holder(), members.holder());
        assert_eq!(members.peer(one, [seat(7, false)]), vec![key(7)]);
        assert_eq!(members.peer(one, [seat(8, false)]), vec![key(8)]);
        assert!(members.peered(&key(7)) && members.peered(&key(8)));
        assert!(members.peer(two, [seat(7, false)]).is_empty());
        let moved = Seat {
            https: Some("wss://moved.example".into()),
            ..seat(7, false)
        };
        assert_eq!(members.peer(two, [moved]), vec![key(7)]);
        assert_eq!(
            members.https(&key(7)).as_deref(),
            Some("wss://moved.example")
        );
        assert_eq!(members.let_go(one), vec![key(8)]);
        assert!(members.peered(&key(7)) && !members.dialable(&key(8)));
        assert_eq!(members.let_go(two), vec![key(7)]);
        assert!(!members.dialable(&key(7)));
        assert!(members.let_go(two).is_empty());
    }
}
