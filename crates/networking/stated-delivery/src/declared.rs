//! The peers that declare they read stated frames. A link grants its peer credit once the peer is
//! declared, so no stated frame goes to a peer whose code cannot read it.
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Debug};
use std::sync::Arc;

use commonware_cryptography::PublicKey;
use commonware_utils::channel::oneshot;
use commonware_utils::sync::Mutex;
use futures::future::{FutureExt as _, Shared};

#[derive(Clone)]
pub struct Activation(Shared<oneshot::Receiver<()>>);

impl Activation {
    pub async fn wait(&self) -> bool {
        self.0.clone().await.is_ok()
    }
}

impl Debug for Activation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Activation").finish_non_exhaustive()
    }
}

pub struct Declared<P: PublicKey>(Arc<Mutex<Speakers<P>>>);

struct Speakers<P: PublicKey> {
    declared: HashSet<P>,
    waiting: HashMap<P, (oneshot::Sender<()>, Activation)>,
}

impl<P: PublicKey> Declared<P> {
    pub fn declare(&self, peers: impl IntoIterator<Item = P>) {
        let mut guard = self.0.lock();
        let speakers = &mut *guard;
        speakers.declared = peers.into_iter().collect();
        let Speakers { declared, waiting } = speakers;
        let named: Vec<P> = waiting
            .keys()
            .filter(|peer| declared.contains(*peer))
            .cloned()
            .collect();
        for peer in named {
            if let Some((sender, _)) = waiting.remove(&peer) {
                let _ = sender.send(());
            }
        }
    }

    pub fn withdraw(&self, peer: &P) {
        self.0.lock().declared.remove(peer);
    }

    pub fn activation(&self, peer: &P) -> Activation {
        let mut speakers = self.0.lock();
        if speakers.declared.contains(peer) {
            let (sender, receiver) = oneshot::channel();
            let _ = sender.send(());
            return Activation(receiver.shared());
        }
        let (_, activation) = speakers.waiting.entry(peer.clone()).or_insert_with(|| {
            let (sender, receiver) = oneshot::channel();
            (sender, Activation(receiver.shared()))
        });
        activation.clone()
    }
}

impl<P: PublicKey> Default for Declared<P> {
    fn default() -> Self {
        Declared(Arc::new(Mutex::new(Speakers {
            declared: HashSet::new(),
            waiting: HashMap::new(),
        })))
    }
}

impl<P: PublicKey> Clone for Declared<P> {
    fn clone(&self) -> Self {
        Declared(self.0.clone())
    }
}

impl<P: PublicKey> Debug for Declared<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Declared").finish_non_exhaustive()
    }
}
