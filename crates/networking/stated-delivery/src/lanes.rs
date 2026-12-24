//! One network's stated channels, the peers declared to read their frames, and the lane each link
//! carries them on.
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use commonware_cryptography::PublicKey;
use commonware_utils::channel::mpsc;

use crate::{Channel, Declared, Fate, Handed, Hearing, Lane, Refusal, Stated};

#[derive(Clone, Debug)]
pub struct Lanes<P: PublicKey> {
    stated: BTreeMap<Channel, Stated<P>>,
    declared: Declared<P>,
    links: Arc<AtomicU64>,
}

impl<P: PublicKey> Lanes<P> {
    pub fn register(
        &mut self,
        channel: Channel,
        burst: u64,
    ) -> (Stated<P>, mpsc::UnboundedReceiver<Fate<P>>) {
        let (stated, fates) = Stated::new(channel, burst);
        self.stated.insert(channel, stated.clone());
        (stated, fates)
    }

    pub fn declared(&self) -> Declared<P> {
        self.declared.clone()
    }

    pub fn lane<M>(
        &self,
        peer: P,
        handed: mpsc::UnboundedReceiver<Handed<M>>,
    ) -> (Lane<P, M>, Hearing) {
        let link = self.links.fetch_add(1, Ordering::Relaxed);
        Lane::new(peer, link, self.declared(), self.stated.clone(), handed)
    }

    pub fn unlinked<M>(&self, peer: P, unsent: Handed<M>) {
        let Handed { channel, token, .. } = unsent;
        if let Some(stated) = self.stated.get(&channel) {
            stated.tell(Fate::Refused {
                peer,
                token,
                why: Refusal::NoLink,
            });
        }
    }
}

impl<P: PublicKey> Default for Lanes<P> {
    fn default() -> Self {
        Lanes {
            stated: BTreeMap::new(),
            declared: Declared::default(),
            links: Arc::default(),
        }
    }
}
