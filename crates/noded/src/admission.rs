//! Whom this node's halo dials when a coordinator introduces a key it keeps no link to: once
//! founded, a key an account holds or signed for, or a device a standing identity invite vouches
//! for; before founding, a device proven with the setup code this node printed.
use std::sync::Arc;

use abi::carrier::{self, identity};
use commonware_cryptography::ed25519::PublicKey;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use node_seal::SetupCode;
use node_seal::reach::{Proof, VOUCHED};

use crate::Context;
use crate::view::Current;

pub(crate) struct Founded<E: Context> {
    pub(crate) context: E,
    pub(crate) current: Arc<Current<E>>,
    pub(crate) node: Vec<u8>,
}

impl<E: Context> halo::Admission for Founded<E> {
    fn admits(&self, key: PublicKey, proof: Option<Vec<u8>>) -> BoxFuture<'static, bool> {
        let time = crate::millis(&self.context);
        let (current, node) = (self.current.clone(), self.node.clone());
        async move {
            let device = key.as_ref().to_vec();
            let proven = proof.as_deref().and_then(Proof::read);
            let holder = proven
                .as_ref()
                .and_then(|proof| vouching(proof, &node, &device))
                .unwrap_or_else(|| device.clone());
            let held = identity::Read::Account(holder);
            let holds = crate::query::carried(&current, carrier::Read::Identity(held), time).await;
            if let Some(carrier::Answer::Identity(identity::Answer::Account(Some(_)))) = holds {
                return true;
            }
            let Some(invite) = proven.and_then(|proof| proof.invite(&node, &device)) else {
                return false;
            };
            let asked = carrier::Read::Identity(identity::Read::Invite(invite.to_vec()));
            let stands = crate::query::carried(&current, asked, time).await;
            matches!(
                stands,
                Some(carrier::Answer::Identity(identity::Answer::Invited(Some(
                    _
                ))))
            )
        }
        .boxed()
    }

    fn strangers(&self) -> bool {
        true
    }
}

fn vouching(proof: &Proof, node: &[u8], device: &[u8]) -> Option<Vec<u8>> {
    let Proof::Account {
        scheme,
        key,
        signature,
    } = proof
    else {
        return None;
    };
    let scheme = keyscheme::KeyScheme::from_scheme(*scheme)?;
    let message = Proof::vouched(node, device);
    scheme
        .verify(key, VOUCHED, &message, signature)
        .then(|| key.clone())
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

    #[test]
    fn an_account_key_vouches_for_the_halo_key_it_signed_over_this_node_alone() {
        let account = PrivateKey::from_seed(4);
        let node = PrivateKey::from_seed(1).public_key().as_ref().to_vec();
        let device = PrivateKey::from_seed(2).public_key().as_ref().to_vec();
        let signature = account.sign(VOUCHED, &Proof::vouched(&node, &device));
        let proof = Proof::Account {
            scheme: abi::Scheme::Ed25519,
            key: account.public_key().as_ref().to_vec(),
            signature: signature.as_ref().to_vec(),
        };
        let vouched = vouching(&proof, &node, &device);
        assert_eq!(vouched.as_deref(), Some(account.public_key().as_ref()));
        let elsewhere = PrivateKey::from_seed(3).public_key().as_ref().to_vec();
        assert_eq!(vouching(&proof, &elsewhere, &device), None);
        assert_eq!(vouching(&proof, &node, &elsewhere), None);
        let setup = SetupCode::mint().prove(&node, &device);
        assert_eq!(vouching(&setup, &node, &device), None);
    }
}
