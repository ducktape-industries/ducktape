//! Whom this node's halo tells where it is and dials, of the keys it keeps no link to, as one is
//! introduced by a coordinator or links in: once founded, a key an account holds, reads by or signed for, or a
//! device a standing identity invite vouches for (`seating::introduced`); before founding, a device
//! proven with the setup code this node printed, over the key that code is met by. A key is refused only on what the chain answered.
use std::sync::Arc;

use abi::carrier::identity;
use commonware_cryptography::ed25519::PublicKey;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use halo::Verdict;
use node_seal::SetupCode;
use node_seal::reach::Proof;
use seating::introduced::{Introduced, verdict};

use crate::turns::{Turns, answer_of};
use crate::view::Views;
use crate::{Context, Result};

pub(crate) struct Founded<E: Context> {
    pub(crate) views: Arc<Views<E>>,
    pub(crate) turns: Arc<Turns>,
    pub(crate) node: Vec<u8>,
}

impl<E: Context> halo::Admission for Founded<E> {
    fn admits(&self, key: PublicKey, proof: Option<Vec<u8>>) -> BoxFuture<'static, Verdict> {
        let (views, turns) = (self.views.clone(), self.turns.clone());
        let introduced = Introduced::new(&self.node, &key, proof.as_deref());
        let judging = judged(views, turns, Arc::new(introduced));
        let unread = |_| Verdict::Unread;
        judging
            .map(move |judged| judged.unwrap_or_else(unread))
            .boxed()
    }

    fn strangers(&self) -> bool {
        true
    }
}

/// A device asks in the turns of whoever vouches for it, else in its own.
async fn judged<E: Context>(
    views: Arc<Views<E>>,
    turns: Arc<Turns>,
    introduced: Arc<Introduced>,
) -> Result<Verdict> {
    let asked = turns.asked(0);
    if let Some((scheme, key)) = introduced.voucher() {
        let vouched = introduced.clone();
        let check = move || vouched.vouched().then_some(()).ok_or(());
        if let Ok(((), asker)) = asked.proving(scheme, key.to_vec(), check).await? {
            let standing = move || answered(&views, introduced.asked(true));
            return asker.offload(standing).await;
        }
    }
    let asker = asked.of(introduced.device().to_vec());
    let standing = move || answered(&views, introduced.asked(false));
    asker.offload(standing).await
}

fn answered<E: Context>(views: &Views<E>, asked: Vec<identity::Read>) -> Verdict {
    let mut verdicts = asked
        .into_iter()
        .map(|read| verdict(&read, answer_of(views, read.clone()).as_ref()));
    let settled = verdicts.find(|verdict| *verdict != Verdict::Refused);
    settled.unwrap_or(Verdict::Refused)
}

pub(crate) struct Unfounded {
    pub(crate) code: SetupCode,
    /// The key this node links by until it is founded (`SetupCode::met_by`).
    pub(crate) node: Vec<u8>,
}

impl halo::Admission for Unfounded {
    fn admits(&self, key: PublicKey, proof: Option<Vec<u8>>) -> BoxFuture<'static, Verdict> {
        let proven = proof.as_deref().and_then(Proof::read);
        let admitted =
            proven.is_some_and(|proof| self.code.proves(&proof, &self.node, key.as_ref()));
        let verdict = match admitted {
            true => Verdict::Admitted,
            false => Verdict::Refused,
        };
        futures::future::ready(verdict).boxed()
    }

    fn strangers(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;
    use commonware_runtime::Supervisor as _;
    use halo::Admission as _;
    use node_seal::reach::VOUCHED;

    use super::*;
    use crate::turns::Party;
    use crate::turns::tests::{Flood, known_at};
    use crate::view::Current;
    use crate::view::tests::{founded, person};

    #[tokio::test]
    async fn before_founding_only_a_device_proven_with_this_nodes_code_is_admitted() {
        let code = SetupCode::mint();
        let node = PrivateKey::from_seed(1).public_key().as_ref().to_vec();
        let device = PrivateKey::from_seed(2).public_key();
        let unfounded = Unfounded {
            code: code.clone(),
            node: node.clone(),
        };
        let proven = code.prove(&node, device.as_ref()).write();
        let admitted = unfounded.admits(device.clone(), Some(proven.clone()));
        assert_eq!(admitted.await, Verdict::Admitted);
        assert!(!unfounded.strangers());
        let other = PrivateKey::from_seed(3).public_key();
        let foreign = SetupCode::mint().prove(&node, device.as_ref()).write();
        for (key, proof) in [
            (other, Some(proven)),
            (device.clone(), None),
            (device, Some(foreign)),
        ] {
            assert_eq!(unfounded.admits(key, proof).await, Verdict::Refused);
        }
    }

    #[test]
    fn a_founded_node_refuses_a_key_only_on_what_its_chain_answered() {
        founded(|founded| async move {
            let (views, turns) = known_at(&founded);
            let node = founded.key.public_key();
            let device = PrivateKey::from_seed(2).public_key();
            let admission = |views| Founded {
                views,
                turns: turns.clone(),
                node: node.as_ref().to_vec(),
            };
            let context = founded.context.child("unpublished");
            let unpublished = Views::new(Arc::new(Current::new()), context);
            let stopping = admission(Arc::new(unpublished));
            let unread = stopping.admits(device.clone(), None).await;
            assert_eq!(unread, Verdict::Unread, "no view is published");
            let running = admission(views);
            let unheld = running.admits(device.clone(), None).await;
            assert_eq!(unheld, Verdict::Refused, "no account holds the key");
            let invite = PrivateKey::from_seed(5);
            let invited = Proof::invited(&invite, node.as_ref(), device.as_ref()).write();
            let unasked = running.admits(device, Some(invited)).await;
            assert_eq!(unasked, Verdict::Unread, "its identity answers no invite");
        });
    }

    /// What `account` gives `device` to be let in with by `node`.
    fn vouch(account: &PrivateKey, node: &PublicKey, device: &PublicKey) -> Proof {
        let message = Proof::vouched(node.as_ref(), device.as_ref());
        Proof::Account {
            scheme: abi::Scheme::Ed25519,
            key: account.public_key().as_ref().to_vec(),
            signature: account.sign(VOUCHED, &message).as_ref().to_vec(),
        }
    }

    #[test]
    fn a_device_is_let_in_by_the_turns_of_the_account_that_vouches_for_it() {
        founded(|founded| async move {
            let (views, turns) = known_at(&founded);
            let node = founded.key.public_key();
            let admission = Founded {
                views,
                turns: turns.clone(),
                node: node.as_ref().to_vec(),
            };
            let device = PrivateKey::from_seed(2).public_key();
            let by = |account: &PrivateKey| Some(vouch(account, &node, &device).write());
            let flooded = || {
                let mut flood = Flood::of(&turns);
                flood.fills(&Party::Strangers);
                flood.fills(&Party::Unmet);
                flood
            };

            let mut flood = flooded();
            let unmet = admission.admits(device.clone(), by(&person())).await;
            assert_eq!(unmet, Verdict::Unread, "a key not met yet finds no room");
            flood.over().await;
            let met = admission.admits(device.clone(), by(&person())).await;
            assert_eq!(met, Verdict::Admitted);
            let mut flood = flooded();
            let known = admission.admits(device.clone(), by(&person())).await;
            assert_eq!(known, Verdict::Admitted, "one that was waits behind nobody");
            flood.over().await;
            let nobody = PrivateKey::from_seed(9);
            for proof in [by(&nobody), None] {
                let unheld = admission.admits(device.clone(), proof).await;
                assert_eq!(unheld, Verdict::Refused);
            }
            let held = person().public_key();
            let word = Some(vouch(&nobody, &node, &held).write());
            let own_standing = admission.admits(held, word).await;
            assert_eq!(own_standing, Verdict::Admitted, "a key an account holds");
        });
    }
}
