//! A channel whose sends are stated: the tokens its senders share, the link that carries it to each
//! peer now, and the stream its receiver hears their fates and each link on.
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use commonware_cryptography::PublicKey;
use commonware_utils::channel::mpsc;
use commonware_utils::sync::Mutex;

use crate::{Channel, Fate, Link, Refusal, Token};

/// How a request goes to a peer now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// The network says nothing of its links, so a plain request may reach the peer or nobody.
    Unsaid,
    /// Nobody would take it. [`Fate::Linked`] tells the peer's next link.
    NoLink,
    /// This link carries it plain, and loses it if it ends before the answer.
    Plain(Link),
    /// The link states it, and as many as `asks` may wait for their answers at once.
    Stated { asks: usize },
}

#[derive(Clone, Copy, Debug)]
struct Carrier {
    link: Link,
    states: bool,
}

#[derive(Clone, Debug)]
pub struct Stated<P: PublicKey> {
    channel: Channel,
    burst: u64,
    tokens: Arc<AtomicU64>,
    fates: mpsc::UnboundedSender<Fate<P>>,
    carriers: Arc<Mutex<HashMap<P, Carrier>>>,
}

impl<P: PublicKey> Stated<P> {
    pub(crate) fn new(channel: Channel, burst: u64) -> (Self, mpsc::UnboundedReceiver<Fate<P>>) {
        let (fates, told) = mpsc::unbounded_channel();
        let stated = Stated {
            channel,
            burst,
            tokens: Arc::default(),
            fates,
            carriers: Arc::default(),
        };
        (stated, told)
    }

    pub fn states(&self, peer: &P) -> bool {
        matches!(self.way(peer), Way::Stated { .. })
    }

    pub fn way(&self, peer: &P) -> Way {
        match self.carriers.lock().get(peer) {
            None => Way::NoLink,
            Some(Carrier { states: true, .. }) => Way::Stated {
                asks: self.half_a_burst_so_the_other_is_for_answers(),
            },
            Some(Carrier { link, .. }) => Way::Plain(*link),
        }
    }

    const fn half_a_burst_so_the_other_is_for_answers(&self) -> usize {
        self.burst.div_ceil(2) as usize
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

    pub(crate) fn linked(&self, peer: P, link: Link) {
        let carrier = Carrier {
            link,
            states: false,
        };
        self.carriers.lock().insert(peer.clone(), carrier);
        self.tell(Fate::Linked { peer, link });
    }

    pub(crate) fn open(&self, peer: &P, link: Link) {
        let mut carriers = self.carriers.lock();
        let carrier = carriers.get_mut(peer);
        if let Some(carrier) = carrier.filter(|carrier| carrier.link == link) {
            carrier.states = true;
        }
    }

    pub(crate) fn close(&self, peer: &P, link: Link) {
        let mut carriers = self.carriers.lock();
        let carrier = carriers.get(peer);
        if carrier.is_some_and(|carrier| carrier.link == link) {
            carriers.remove(peer);
        }
    }
}
