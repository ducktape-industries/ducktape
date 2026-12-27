//! The newest blocks each member sent, whole or as a list: as many of one member as of another, so none
//! pushes out what another sent. A block several sent is held once.
use std::collections::{BTreeMap, VecDeque};

use chain_frame::block::{Block, Digest};
use commonware_consensus::types::Round;
use commonware_cryptography::ed25519::PublicKey;
use commonware_cryptography::{Digested, Digestible as _};
use commonware_utils::ordered::Set;

struct Cached {
    block: Digested<Block>,
    /// How many members' newest it is among.
    held: usize,
}

struct Sent {
    id: Digest,
    /// The round its sender listed it in, where it was no whole block.
    listed: Option<Round>,
}

pub(super) struct Cache {
    /// How many blocks are held of each member.
    room: usize,
    members: Set<PublicKey>,
    blocks: BTreeMap<Digest, Cached>,
    of: BTreeMap<PublicKey, VecDeque<Sent>>,
}

impl Cache {
    pub(super) fn new(room: usize) -> Cache {
        Cache {
            room,
            members: Set::default(),
            blocks: BTreeMap::new(),
            of: BTreeMap::new(),
        }
    }

    pub(super) fn members(&self) -> &Set<PublicKey> {
        &self.members
    }

    pub(super) fn get(&self, id: &Digest) -> Option<&Digested<Block>> {
        self.blocks.get(id).map(|cached| &cached.block)
    }

    /// The block with this id that `from` listed, and the round it listed it in.
    pub(super) fn listed(
        &self,
        from: &PublicKey,
        id: &Digest,
    ) -> Option<(Round, &Digested<Block>)> {
        let sent = self.of.get(from)?.iter().find(|sent| sent.id == *id)?;
        Some((sent.listed?, self.get(id)?))
    }

    pub(super) fn insert(
        &mut self,
        from: &PublicKey,
        block: &Digested<Block>,
        listed: Option<Round>,
    ) {
        if self.members.position(from).is_none() {
            return;
        }
        let id = block.digest();
        let newest = self.of.entry(from.clone()).or_default();
        let known = newest.iter().position(|sent| sent.id == id);
        if let Some(sent) = known.and_then(|known| newest.remove(known)) {
            let listed = listed.or(sent.listed);
            newest.push_front(Sent { id, listed });
            return;
        }
        newest.push_front(Sent { id, listed });
        let oldest = (newest.len() > self.room)
            .then(|| newest.pop_back())
            .flatten();
        let cached = self.blocks.entry(id).or_insert_with(|| Cached {
            block: block.clone(),
            held: 0,
        });
        cached.held += 1;
        if let Some(oldest) = oldest {
            self.let_go(&oldest.id);
        }
    }

    pub(super) fn track(&mut self, members: Set<PublicKey>) {
        let left = self
            .of
            .extract_if(.., |member, _| members.position(member).is_none());
        let theirs: Vec<Sent> = left.flat_map(|(_, sent)| sent).collect();
        for sent in theirs {
            self.let_go(&sent.id);
        }
        self.members = members;
    }

    fn let_go(&mut self, id: &Digest) {
        let Some(cached) = self.blocks.get_mut(id) else {
            return;
        };
        cached.held -= 1;
        if cached.held == 0 {
            self.blocks.remove(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use commonware_consensus::types::{Epoch, View};
    use commonware_cryptography::{Signer as _, ed25519};

    use super::*;

    fn member(seed: u64) -> PublicKey {
        ed25519::PrivateKey::from_seed(seed).public_key()
    }

    fn block(time: u64) -> Digested<Block> {
        let block = Block::genesis(b"cache", time);
        let id = block.digest();
        Digested::precomputed(block, id)
    }

    #[test]
    fn a_members_blocks_push_out_only_its_own_and_go_when_it_leaves() {
        let mut cache = Cache::new(2);
        let held = |cache: &Cache, time| cache.get(&block(time).digest()).is_some();
        cache.insert(&member(1), &block(0), None);
        assert!(!held(&cache, 0), "nobody is tracked yet");
        cache.track(Set::from_iter_dedup([member(1), member(2)]));
        cache.insert(&member(2), &block(1), None);
        for time in [1, 2, 3] {
            cache.insert(&member(1), &block(time), None);
        }
        assert!(held(&cache, 1), "the other member sent it too");
        cache.insert(&member(1), &block(2), None);
        cache.insert(&member(1), &block(4), None);
        assert!(!held(&cache, 3), "it is older than the one sent again");
        cache.track(Set::from_iter_dedup([member(1)]));
        assert!(!held(&cache, 1));
        assert!(held(&cache, 2) && held(&cache, 4));
    }

    #[test]
    fn a_block_is_listed_by_who_listed_it_in_the_round_it_last_said() {
        let mut cache = Cache::new(2);
        cache.track(Set::from_iter_dedup([member(1), member(2)]));
        let (block, id) = (block(1), block(1).digest());
        let round = |view| Round::new(Epoch::new(0), View::new(view));
        cache.insert(&member(1), &block, None);
        assert!(cache.listed(&member(1), &id).is_none());
        for view in [5, 9] {
            cache.insert(&member(1), &block, Some(round(view)));
            cache.insert(&member(1), &block, None);
            let (listed_in, held) = cache.listed(&member(1), &id).unwrap();
            assert_eq!((listed_in, held.inner()), (round(view), block.inner()));
        }
        cache.insert(&member(2), &block, None);
        assert!(cache.listed(&member(2), &id).is_none());
    }
}
