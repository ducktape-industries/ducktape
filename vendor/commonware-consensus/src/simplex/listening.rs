//! Whom a node has listened to without hearing.

use commonware_cryptography::PublicKey;
use commonware_utils::sync::Mutex;
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, SystemTime},
};

/// Which peers a node hears, and since when it has listened to each of the others in vain.
///
/// This is a fact of the node and not of one engine. An engine that starts has heard nobody yet,
/// which says nothing of its peers, so a caller that runs an engine for each epoch hands every one
/// of them the same record (see [`Engine::listening`](super::Engine::listening)).
#[derive(Clone)]
pub struct Listening<P: PublicKey> {
    peers: Arc<Mutex<BTreeMap<P, Peer>>>,
}

struct Peer {
    /// When it was last heard, if ever.
    heard: Option<SystemTime>,

    /// Since when the node has listened to it without hearing it, while it heard a quorum.
    quiet_since: SystemTime,
}

impl<P: PublicKey> Default for Listening<P> {
    fn default() -> Self {
        Self {
            peers: Arc::default(),
        }
    }
}

impl<P: PublicKey> Listening<P> {
    /// Listens to `peers` alone, and from `now` to each of them it did not listen to before.
    pub(crate) fn listen_to(&self, peers: impl Iterator<Item = P>, now: SystemTime) {
        let mut before = std::mem::take(&mut *self.peers.lock());
        let listened = peers.map(|key| {
            let peer = before.remove(&key).unwrap_or(Peer {
                heard: None,
                quiet_since: now,
            });
            (key, peer)
        });
        let listened = listened.collect();
        *self.peers.lock() = listened;
    }

    /// Records that `peer` was heard.
    ///
    /// Until `required` peers have been heard within `timeout`, the quiet of the others may be
    /// the node's own, so it has yet to begin listening to them.
    pub(crate) fn hear(&self, peer: &P, now: SystemTime, timeout: Duration, required: usize) {
        let mut peers = self.peers.lock();
        if !peers.contains_key(peer) {
            return;
        }
        if heard(&peers, now, timeout) < required {
            peers.values_mut().for_each(|other| other.quiet_since = now);
        }
        let peer = peers.get_mut(peer).expect("the peer is listened to");
        peer.heard = Some(now);
        peer.quiet_since = now;
    }

    /// Returns true if the node listened to `peer` for `timeout` without hearing it, while it heard
    /// `required` others.
    pub(crate) fn silent(
        &self,
        peer: &P,
        now: SystemTime,
        timeout: Duration,
        required: usize,
    ) -> bool {
        let peers = self.peers.lock();
        let Some(peer) = peers.get(peer) else {
            return false;
        };
        !recent(peer.quiet_since, now, timeout) && heard(&peers, now, timeout) >= required
    }

    /// Returns true once the node listens to `others` peers and heard each, save those it takes for
    /// silent.
    ///
    /// A node that just started may hear a quorum before it is linked to the rest.
    pub fn knows_all(
        &self,
        others: usize,
        now: SystemTime,
        timeout: Duration,
        required: usize,
    ) -> bool {
        let peers = self.peers.lock();
        if peers.len() != others {
            return false;
        }
        let hears_a_quorum = heard(&peers, now, timeout) >= required;
        peers.values().all(|peer| {
            let is_silent = hears_a_quorum && !recent(peer.quiet_since, now, timeout);
            peer.heard.is_some() || is_silent
        })
    }
}

fn recent(at: SystemTime, now: SystemTime, timeout: Duration) -> bool {
    now.duration_since(at).unwrap_or_default() <= timeout
}

fn heard<P>(peers: &BTreeMap<P, Peer>, now: SystemTime, timeout: Duration) -> usize {
    let heard = peers.values().filter_map(|peer| peer.heard);
    heard.filter(|at| recent(*at, now, timeout)).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use commonware_cryptography::{Signer as _, ed25519};

    const TIMEOUT: Duration = Duration::from_secs(31);
    const REQUIRED: usize = 2;

    type Key = ed25519::PublicKey;

    fn at(second: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(second)
    }

    fn peers(count: u64) -> Vec<Key> {
        (0..count)
            .map(|seed| ed25519::PrivateKey::from_seed(seed).public_key())
            .collect()
    }

    fn hear(listening: &Listening<Key>, peers: &[Key], seconds: std::ops::Range<u64>) {
        for second in seconds {
            for peer in peers {
                listening.hear(peer, at(second), TIMEOUT, REQUIRED);
            }
        }
    }

    fn silent(listening: &Listening<Key>, peer: &Key, second: u64) -> bool {
        listening.silent(peer, at(second), TIMEOUT, REQUIRED)
    }

    #[test]
    fn a_peer_not_heard_yet_is_silent_only_once_listened_to_for_the_timeout() {
        let peers = peers(3);
        let listening = Listening::default();
        listening.listen_to(peers.iter().cloned(), at(0));
        hear(&listening, &peers[1..], 1..40);
        assert!(!silent(&listening, &peers[0], 1));
        assert!(!silent(&listening, &peers[0], 32));
        assert!(silent(&listening, &peers[0], 33));
        listening.hear(&peers[0], at(39), TIMEOUT, REQUIRED);
        assert!(!silent(&listening, &peers[0], 39));
    }

    #[test]
    fn a_node_knows_every_peer_once_it_heard_each_or_takes_it_for_silent() {
        let peers = peers(3);
        let knows = |listening: &Listening<Key>, second| {
            listening.knows_all(3, at(second), TIMEOUT, REQUIRED)
        };
        let linked = Listening::default();
        linked.listen_to(peers.iter().cloned(), at(0));
        hear(&linked, &peers[1..], 1..4);
        assert!(!knows(&linked, 3), "it hears a quorum, not the third");
        linked.hear(&peers[0], at(4), TIMEOUT, REQUIRED);
        assert!(knows(&linked, 4));
        let one_off = Listening::default();
        one_off.listen_to(peers.iter().cloned(), at(0));
        hear(&one_off, &peers[1..], 1..40);
        assert!(!knows(&one_off, 32));
        assert!(knows(&one_off, 33));
        let alone = Listening::<Key>::default();
        assert!(!knows(&alone, 0), "no engine listens yet");
        assert!(alone.knows_all(0, at(0), TIMEOUT, 0));
    }

    #[test]
    fn a_record_handed_on_keeps_who_is_silent_and_listens_to_a_new_peer_from_then() {
        let peers = peers(4);
        let listening = Listening::default();
        listening.listen_to(peers[..3].iter().cloned(), at(0));
        hear(&listening, &peers[1..3], 1..40);
        listening.listen_to(peers.iter().cloned(), at(40));
        hear(&listening, &peers[1..3], 40..42);
        assert!(silent(&listening, &peers[0], 41));
        assert!(!silent(&listening, &peers[3], 41));
        listening.listen_to(peers[1..].iter().cloned(), at(42));
        assert!(!silent(&listening, &peers[0], 42));
    }

    #[test]
    fn a_node_cut_off_from_a_quorum_takes_no_peer_for_silent_when_it_hears_one_again() {
        let peers = peers(3);
        for healed in 41..120 {
            let listening = Listening::default();
            listening.listen_to(peers.iter().cloned(), at(0));
            hear(&listening, &peers, 1..10);
            hear(&listening, &peers[1..2], 10..healed);
            assert!(!silent(&listening, &peers[0], healed));
            hear(&listening, &peers[1..], healed..healed + 33);
            assert!(!silent(&listening, &peers[0], healed + 1), "{healed}");
            assert!(!silent(&listening, &peers[0], healed + 31), "{healed}");
            assert!(silent(&listening, &peers[0], healed + 32), "{healed}");
        }
    }

    #[test]
    fn a_node_that_starts_before_a_quorum_listens_from_when_it_hears_one() {
        let peers = peers(3);
        for joined in 1..120 {
            let listening = Listening::default();
            listening.listen_to(peers.iter().cloned(), at(0));
            hear(&listening, &peers[1..2], 1..joined);
            hear(&listening, &peers[1..], joined..joined + 33);
            assert!(!silent(&listening, &peers[0], joined + 1), "{joined}");
            assert!(silent(&listening, &peers[0], joined + 32), "{joined}");
        }
    }
}
