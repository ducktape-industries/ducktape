use std::collections::BTreeMap;

use commonware_consensus::types::Height;
use commonware_cryptography::ed25519::PublicKey;
use commonware_utils::vec::NonEmptyVec;
use futures::{Stream, StreamExt as _};
use tokio::sync::watch;

use crate::Network;
use crate::marshal::MarshalMailbox;

pub(crate) enum Signal {
    Seated(u64),
    Heard { epoch: u64, peer: PublicKey },
}

pub(crate) struct Hint {
    pub height: u64,
    pub peer: PublicKey,
}

pub(crate) struct CatchUp {
    network: Network,
    seated: Option<u64>,
    /// The newest epoch each member was heard in, past the whole of the one after this node's.
    far_ahead: BTreeMap<PublicKey, u64>,
}

impl CatchUp {
    pub(crate) fn new(network: Network) -> CatchUp {
        CatchUp {
            network,
            seated: None,
            far_ahead: BTreeMap::new(),
        }
    }

    pub(crate) fn step(&mut self, signal: Signal) -> Option<Hint> {
        match signal {
            Signal::Seated(epoch) => self.on_seated(epoch),
            Signal::Heard { epoch, peer } => self.on_heard(epoch, peer),
        }
    }

    /// Whether `peer` was not heard this far on yet, and is so far that the network is past the whole of
    /// the next epoch, which a node that hears its blocks as they are finalized is never told. Each
    /// member's epochs count for themselves, or one that names an epoch nobody reached would have the
    /// others unheard from then on.
    fn is_left_behind(&mut self, epoch: u64, peer: &PublicKey) -> bool {
        let is_far_ahead = self.seated.is_some_and(|seated| epoch > seated + 1);
        let is_newer = self.far_ahead.get(peer).is_none_or(|heard| epoch > *heard);
        let is_news = is_far_ahead && is_newer;
        if is_news {
            self.far_ahead.insert(peer.clone(), epoch);
        }
        is_news
    }

    fn on_seated(&mut self, epoch: u64) -> Option<Hint> {
        self.seated = Some(epoch);
        None
    }

    fn on_heard(&self, epoch: u64, peer: PublicKey) -> Option<Hint> {
        let seated = self.seated?;
        let network_is_ahead = epoch > seated;
        network_is_ahead.then(|| Hint {
            height: self.network.anchor(seated + 1),
            peer,
        })
    }
}

pub(crate) async fn run(
    network: Network,
    marshal: MarshalMailbox,
    mut signals: impl Stream<Item = Signal> + Unpin,
    ahead: watch::Sender<Option<u64>>,
) {
    let mut catch_up = CatchUp::new(network);
    while let Some(signal) = signals.next().await {
        if let Signal::Heard { epoch, peer } = &signal
            && catch_up.is_left_behind(*epoch, peer)
        {
            ahead.send_if_modified(|heard| heard.replace(*epoch) != Some(*epoch));
        }
        let Some(hint) = catch_up.step(signal) else {
            continue;
        };
        marshal.hint_finalized(Height::new(hint.height), NonEmptyVec::new(hint.peer));
    }
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;

    use super::*;

    #[test]
    fn a_member_past_the_next_epoch_says_once_for_each_that_the_node_was_left_behind() {
        let [first, second] = [1, 2].map(|seed| PrivateKey::from_seed(seed).public_key());
        let mut catch_up = CatchUp::new(Network { epoch_length: 4 });
        assert!(!catch_up.is_left_behind(9, &first), "seated nowhere yet");
        catch_up.step(Signal::Seated(3));
        let mut left_behind = |epoch, peer| catch_up.is_left_behind(epoch, peer);
        let by_the_first = [3, 4, 5, 5, 6].map(|epoch| left_behind(epoch, &first));
        assert_eq!(by_the_first, [false, false, true, false, true]);
        assert!(left_behind(u64::MAX, &second));
        assert!(left_behind(7, &first), "nobody's word silences another's");
    }
}
