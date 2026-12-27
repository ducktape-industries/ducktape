//! A channel whose sends are stated: the tokens its senders share, the link that carries it to each
//! peer now, and the stream its receiver hears their fates on.
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use commonware_cryptography::PublicKey;
use commonware_utils::channel::mpsc;
use commonware_utils::sync::Mutex;

use crate::{Channel, Fate, Link, Refusal, Token};

#[derive(Clone, Debug)]
pub struct Stated<P: PublicKey> {
    channel: Channel,
    burst: u64,
    tokens: Arc<AtomicU64>,
    fates: mpsc::UnboundedSender<Fate<P>>,
    opened: Arc<Mutex<HashMap<P, Link>>>,
}

impl<P: PublicKey> Stated<P> {
    pub(crate) fn new(channel: Channel, burst: u64) -> (Self, mpsc::UnboundedReceiver<Fate<P>>) {
        let (fates, told) = mpsc::unbounded_channel();
        let stated = Stated {
            channel,
            burst,
            tokens: Arc::default(),
            fates,
            opened: Arc::default(),
        };
        (stated, told)
    }

    pub fn states(&self, peer: &P) -> bool {
        self.opened.lock().contains_key(peer)
    }

    /// How many requests to `peer` may wait for their answers at once: half a burst, for the other half
    /// is the answers this side owes the peer. So neither waits for credit, whatever this side wants.
    /// None where the link does not state the channel.
    pub fn asks(&self, peer: &P) -> usize {
        match self.states(peer) {
            true => self.burst.div_ceil(2) as usize,
            false => 0,
        }
    }

    pub fn token(&self, peer: &P) -> Result<Token, Refusal> {
        match self.states(peer) {
            true => Ok(self.tokens.fetch_add(1, Ordering::Relaxed)),
            false => Err(Refusal::NotStated),
        }
    }

    pub(crate) fn tell(&self, fate: Fate<P>) {
        let _ = self.fates.send(fate);
    }

    pub(crate) fn burst(&self) -> (Channel, u64) {
        (self.channel, self.burst)
    }

    pub(crate) fn open(&self, peer: P, link: Link) {
        self.opened.lock().insert(peer, link);
    }

    pub(crate) fn close(&self, peer: &P, link: Link) {
        let mut opened = self.opened.lock();
        if opened.get(peer) == Some(&link) {
            opened.remove(peer);
        }
    }
}
