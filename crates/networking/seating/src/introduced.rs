//! What identity is asked of a key a halo keeps no link to, by the key and the proof it gave, and
//! whether what it answered lets that key in. A node asks its own state and a halo node the node it
//! goes through; both ask this.
use abi::Scheme;
use abi::carrier::identity::{Answer, Read};
use commonware_cryptography::ed25519::PublicKey;
use halo::Verdict;
use keyscheme::KeyScheme;
use node_seal::reach::{Proof, VOUCHED};

/// A device that asks to learn where the computer of key `node` is.
pub struct Introduced {
    node: Vec<u8>,
    device: Vec<u8>,
    proof: Option<Proof>,
}

impl Introduced {
    pub fn new(node: &[u8], device: &PublicKey, proof: Option<&[u8]>) -> Introduced {
        Introduced {
            node: node.to_vec(),
            device: device.as_ref().to_vec(),
            proof: proof.and_then(Proof::read),
        }
    }

    pub fn device(&self) -> &[u8] {
        &self.device
    }

    /// The account key its proof names, whether or not that key signed for it.
    pub fn voucher(&self) -> Option<(Scheme, &[u8])> {
        match &self.proof {
            Some(Proof::Account { scheme, key, .. }) => Some((*scheme, key.as_slice())),
            _ => None,
        }
    }

    /// Whether the account key its proof names signed for this device, to this node.
    pub fn vouched(&self) -> bool {
        let Some(Proof::Account {
            scheme,
            key,
            signature,
        }) = &self.proof
        else {
            return false;
        };
        let message = Proof::vouched(&self.node, &self.device);
        KeyScheme::from_scheme(*scheme)
            .is_some_and(|scheme| scheme.verify(key, VOUCHED, &message, signature))
    }

    /// What identity is asked, in order, until one answer is no refusal: the account that vouched
    /// for it, the device's own, and the invite it holds. A word whose signer no account holds takes
    /// nothing from the device's own standing: a halo shows the word it joined by at every start,
    /// also once an account holds its key and the signer is gone.
    pub fn asked(&self, vouched: bool) -> Vec<Read> {
        let voucher = self.voucher().filter(|_| vouched);
        let invite = self
            .proof
            .as_ref()
            .and_then(|proof| proof.invite(&self.node, &self.device));
        let holder = voucher.map(|(_, key)| Read::Account(key.to_vec()));
        let invite = invite.map(|invite| Read::Invite(invite.to_vec()));
        let own = [
            Read::ReadsAs(self.device.clone()),
            Read::Account(self.device.clone()),
        ];
        holder.into_iter().chain(own).chain(invite).collect()
    }
}

/// What one answer of identity, or none, says of the key it was asked about. An identity from before
/// reader keys knows no [`Read::ReadsAs`], and says by the next what it knows.
pub fn verdict(asked: &Read, answer: Option<&Answer>) -> Verdict {
    match (asked, answer) {
        (_, Some(Answer::Account(Some(_)) | Answer::Invited(Some(_)))) => Verdict::Admitted,
        (_, Some(Answer::Account(None) | Answer::Invited(None))) => Verdict::Refused,
        (Read::ReadsAs(_), None) => Verdict::Refused,
        (_, None) => Verdict::Unread,
    }
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;

    use super::*;

    fn key(seed: u64) -> PrivateKey {
        PrivateKey::from_seed(seed)
    }

    fn vouch(account: &PrivateKey, node: &PublicKey, device: &PublicKey) -> Vec<u8> {
        let message = Proof::vouched(node.as_ref(), device.as_ref());
        let proof = Proof::Account {
            scheme: Scheme::Ed25519,
            key: account.public_key().as_ref().to_vec(),
            signature: account.sign(VOUCHED, &message).as_ref().to_vec(),
        };
        proof.write()
    }

    #[test]
    fn an_account_key_vouches_for_the_halo_key_it_signed_over_this_node_alone() {
        let account = key(4);
        let (node, device) = (key(1).public_key(), key(2).public_key());
        let vouched = |proof: &[u8], node: &PublicKey, device: &PublicKey| {
            Introduced::new(node.as_ref(), device, Some(proof)).vouched()
        };
        let proof = vouch(&account, &node, &device);
        assert!(vouched(&proof, &node, &device));
        let elsewhere = key(3).public_key();
        assert!(!vouched(&proof, &elsewhere, &device));
        assert!(!vouched(&proof, &node, &elsewhere));
        let setup = node_seal::SetupCode::mint().prove(node.as_ref(), device.as_ref());
        assert!(!vouched(&setup.write(), &node, &device));
    }

    #[test]
    fn identity_is_asked_of_whoever_vouched_then_of_the_device_then_of_its_invite() {
        let account = key(4);
        let (node, device) = (key(1).public_key(), key(2).public_key());
        let asked = |proof: Option<&[u8]>, vouched| {
            Introduced::new(node.as_ref(), &device, proof).asked(vouched)
        };
        let own = [
            Read::ReadsAs(device.as_ref().to_vec()),
            Read::Account(device.as_ref().to_vec()),
        ];
        let then = |more: Read| own.iter().cloned().chain([more]).collect::<Vec<_>>();
        assert_eq!(asked(None, false), own);
        let word = vouch(&account, &node, &device);
        let holder = Read::Account(account.public_key().as_ref().to_vec());
        let vouched = asked(Some(&word), true);
        assert_eq!((&vouched[0], &vouched[1..]), (&holder, own.as_slice()));
        assert_eq!(asked(Some(&word), false), own);
        let invite = key(5);
        let invited = Proof::invited(&invite, node.as_ref(), device.as_ref()).write();
        let held = Read::Invite(invite.public_key().as_ref().to_vec());
        assert_eq!(asked(Some(&invited), false), then(held));
        let elsewhere = Proof::invited(&invite, node.as_ref(), node.as_ref()).write();
        assert_eq!(asked(Some(&elsewhere), false), own);
    }

    #[test]
    fn a_key_that_only_reads_as_an_account_is_let_in_and_an_identity_without_reader_keys_is_no_fault()
     {
        let key = vec![7; 32];
        let (reads, acts) = (Read::ReadsAs(key.clone()), Read::Account(key));
        let someone = Answer::Account(Some(12));
        assert_eq!(verdict(&reads, Some(&someone)), Verdict::Admitted);
        assert_eq!(verdict(&reads, None), Verdict::Refused);
        assert_eq!(verdict(&acts, None), Verdict::Unread);
        assert_eq!(
            verdict(&acts, Some(&Answer::Account(None))),
            Verdict::Refused
        );
    }
}
