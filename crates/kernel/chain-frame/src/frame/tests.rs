use abi::Scheme;
use abi::chain::{FRAME_ENVELOPE, Tip};
use bytes::Bytes;
use commonware_cryptography::{Hasher as _, Sha256, Signer as _, ed25519};

use super::{Frame, Signing as _, check, unproven, verify};

const NETWORK: &[u8] = b"net";
const ANCHOR: Tip = Tip {
    height: 0,
    id: [0; 32],
};

fn key() -> ed25519::PrivateKey {
    ed25519::PrivateKey::from_seed(1)
}

fn signed(payload: Vec<u8>) -> Frame {
    Frame::sign(&key(), NETWORK, ANCHOR, Some(3), "probe", payload)
}

#[test]
fn a_checked_frame_carries_the_submission_its_signer_signed() {
    let frame = signed(vec![5; 300]);
    let carried = verify(&frame.encode(), NETWORK).unwrap();
    assert_eq!(carried, frame.body.submission());
    assert_eq!(carried.signer, key().public_key().as_ref());
}

#[test]
fn a_frame_whose_signed_bytes_changed_is_refused() {
    let bytes = signed(vec![5; 300]).encode();
    let middle = bytes.len() / 2;
    let mut payload_changed = bytes.clone();
    payload_changed[middle] ^= 1;
    assert!(verify(&payload_changed, NETWORK).is_err());
    let mut proof_changed = bytes;
    let last = proof_changed.len() - 1;
    proof_changed[last] ^= 1;
    assert!(verify(&proof_changed, NETWORK).is_err());
}

#[test]
fn a_block_leaves_out_a_scheme_that_began_after_its_version() {
    use super::{reason, verify_at};

    let mut frame = signed(vec![5; 300]);
    frame.body.scheme = abi::Scheme::SlhDsaSha2_192s;
    let began = frame.body.scheme.began();
    let older = verify_at(&frame.encode(), NETWORK, began - 1).unwrap_err();
    assert_eq!(older.reason, reason::UNSUPPORTED);
    let newer = verify_at(&frame.encode(), NETWORK, began).unwrap_err();
    assert_eq!(newer.reason, reason::INVALID_INPUT, "its proof is read");
    let checked = unproven(frame.body, NETWORK).unwrap();
    assert_eq!(checked.began(), began);
    assert_eq!(checked.begun(began - 1), Err(older));
    assert_eq!(checked.begun(began), Ok(()));
}

#[test]
fn a_checked_frame_holds_the_bytes_it_was_given() {
    let bytes = Bytes::from(signed(vec![5; 300]).encode());
    let checked = check(bytes.clone(), NETWORK).unwrap();
    assert_eq!(checked.shared().as_ptr(), bytes.as_ptr());
}

#[test]
fn a_submission_id_is_the_hash_of_its_encoding() {
    let submission = signed(vec![5; 300]).body.into_submission();
    let encoded = abi::encode(&submission);
    assert_eq!(submission.id(), Sha256::hash(&[&encoded]).0);
}

#[test]
fn a_checked_frame_is_known_by_the_id_of_its_submission() {
    let frame = signed(vec![5; 300]);
    let id = frame.body.id();
    assert_eq!(check(frame.encode().into(), NETWORK).unwrap().id(), id);
    assert_eq!(unproven(frame.body, NETWORK).unwrap().id(), id);
}

#[test]
fn a_frame_weighs_what_abi_counts_for_it() {
    let frame = Frame::sign(&key(), NETWORK, ANCHOR, None, "probe", vec![5; 300]);
    let named = frame.body.network.len() + frame.body.target.len();
    assert_eq!(frame.encode().len(), FRAME_ENVELOPE + named + 300);
}

#[test]
fn a_frame_naming_the_validators_scheme_is_refused() {
    let mut frame = signed(vec![5; 300]);
    frame.body.scheme = Scheme::Bls12381;
    assert!(verify(&frame.encode(), NETWORK).is_err());
}
