//! Whom this node's halo dials when a coordinator introduces a key it keeps no link to: once
//! founded, a key an account holds or signed for, or a device a standing identity invite vouches
//! for; before founding, a device proven with the setup code this node printed.
use std::sync::Arc;

use abi::carrier::identity;
use commonware_cryptography::ed25519::PublicKey;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use node_seal::SetupCode;
use node_seal::reach::{Proof, VOUCHED};

use crate::turns::{Turns, account_of, answer_of};
use crate::view::Views;
use crate::{Context, Result};

pub(crate) struct Founded<E: Context> {
    pub(crate) views: Arc<Views<E>>,
    pub(crate) turns: Arc<Turns>,
    pub(crate) node: Vec<u8>,
}

impl<E: Context> halo::Admission for Founded<E> {
    fn admits(&self, key: PublicKey, proof: Option<Vec<u8>>) -> BoxFuture<'static, bool> {
        let (views, turns) = (self.views.clone(), self.turns.clone());
        let introduced = Introduced {
            node: self.node.clone(),
            device: key.as_ref().to_vec(),
            proof: proof.as_deref().and_then(Proof::read),
        };
        let admitting = admitted(views, turns, Arc::new(introduced));
        admitting.map(|admitted| admitted.unwrap_or(false)).boxed()
    }

    fn strangers(&self) -> bool {
        true
    }
}

/// A device a coordinator introduces to this node, and what it says lets it in.
struct Introduced {
    node: Vec<u8>,
    device: Vec<u8>,
    proof: Option<Proof>,
}

/// A device asks in the turns of whoever vouches for it, else in its own.
async fn admitted<E: Context>(
    views: Arc<Views<E>>,
    turns: Arc<Turns>,
    introduced: Arc<Introduced>,
) -> Result<bool> {
    let asked = turns.asked(0);
    if let Some(Proof::Account { scheme, key, .. }) = &introduced.proof {
        let (vouched, holder) = (introduced.clone(), key.clone());
        let check = move || vouched.vouched().then_some(()).ok_or(());
        if let Ok(((), asker)) = asked.proving(*scheme, key.clone(), check).await? {
            let holds = asker.offload(move || account_of(&views, holder).is_some());
            return holds.await;
        }
    }
    let asker = asked.of(introduced.device.clone());
    asker.offload(move || introduced.lets_in(&views)).await
}

impl Introduced {
    /// Whether the account key its proof names signed for this device, to this node.
    fn vouched(&self) -> bool {
        let Some(Proof::Account {
            scheme,
            key,
            signature,
        }) = &self.proof
        else {
            return false;
        };
        let message = Proof::vouched(&self.node, &self.device);
        keyscheme::KeyScheme::from_scheme(*scheme)
            .is_some_and(|scheme| scheme.verify(key, VOUCHED, &message, signature))
    }

    fn lets_in<E: Context>(&self, views: &Views<E>) -> bool {
        if account_of(views, self.device.clone()).is_some() {
            return true;
        }
        let proof = self.proof.as_ref();
        let Some(invite) = proof.and_then(|proof| proof.invite(&self.node, &self.device)) else {
            return false;
        };
        let stands = answer_of(views, identity::Read::Invite(invite.to_vec()));
        matches!(stands, Some(identity::Answer::Invited(Some(_))))
    }
}

pub(crate) struct Unfounded {
    pub(crate) code: SetupCode,
    pub(crate) node: Vec<u8>,
}

impl halo::Admission for Unfounded {
    fn admits(&self, key: PublicKey, proof: Option<Vec<u8>>) -> BoxFuture<'static, bool> {
        let proven = proof.as_deref().and_then(Proof::read);
        let admitted =
            proven.is_some_and(|proof| self.code.proves(&proof, &self.node, key.as_ref()));
        futures::future::ready(admitted).boxed()
    }

    fn strangers(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;
    use halo::Admission as _;

    use super::*;
    use crate::turns::Party;
    use crate::turns::tests::{Flood, known_at};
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
        assert!(unfounded.admits(device.clone(), Some(proven.clone())).await);
        assert!(!unfounded.strangers());
        let other = PrivateKey::from_seed(3).public_key();
        assert!(!unfounded.admits(other, Some(proven)).await);
        assert!(!unfounded.admits(device.clone(), None).await);
        let foreign = SetupCode::mint().prove(&node, device.as_ref()).write();
        assert!(!unfounded.admits(device, Some(foreign)).await);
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
    fn an_account_key_vouches_for_the_halo_key_it_signed_over_this_node_alone() {
        let account = PrivateKey::from_seed(4);
        let node = PrivateKey::from_seed(1).public_key();
        let device = PrivateKey::from_seed(2).public_key();
        let vouched = |proof: Proof, node: &PublicKey, device: &PublicKey| {
            let introduced = Introduced {
                node: node.as_ref().to_vec(),
                device: device.as_ref().to_vec(),
                proof: Some(proof),
            };
            introduced.vouched()
        };
        let proof = vouch(&account, &node, &device);
        assert!(vouched(proof.clone(), &node, &device));
        let elsewhere = PrivateKey::from_seed(3).public_key();
        assert!(!vouched(proof.clone(), &elsewhere, &device));
        assert!(!vouched(proof, &node, &elsewhere));
        let setup = SetupCode::mint().prove(node.as_ref(), device.as_ref());
        assert!(!vouched(setup, &node, &device));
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
            assert!(!unmet, "a key not met yet finds no room");
            flood.over().await;
            assert!(admission.admits(device.clone(), by(&person())).await);
            let mut flood = flooded();
            let known = admission.admits(device.clone(), by(&person())).await;
            assert!(known, "one that was waits behind nobody");
            flood.over().await;
            let nobody = PrivateKey::from_seed(9);
            assert!(!admission.admits(device.clone(), by(&nobody)).await);
            assert!(!admission.admits(device.clone(), None).await);
        });
    }
}
