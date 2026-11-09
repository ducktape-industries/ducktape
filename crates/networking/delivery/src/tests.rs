//! A request, its seal and its accept: the value opens with its own one-time key alone, once.
use super::*;

fn seeds() -> Seeds {
    Seeds {
        ephemeral: [4; KEY],
        file_key: [5; FILE_KEY],
        nonce: [6; PAYLOAD_NONCE],
    }
}

#[test]
fn a_value_sealed_to_a_request_is_accepted_by_its_one_time_key() {
    let asked = Pending::from_seed([3; KEY]);
    let file = seal(asked.recipient(), &seeds(), b"sk-ant-secret").unwrap();
    assert_eq!(asked.accept(&file).unwrap(), b"sk-ant-secret");
}

#[test]
fn another_requests_key_does_not_accept_it() {
    let asked = Pending::from_seed([3; KEY]);
    let other = Pending::from_seed([8; KEY]);
    let file = seal(asked.recipient(), &seeds(), b"sk").unwrap();
    assert_eq!(other.accept(&file), Err(Refused::Unopenable));
}

#[test]
fn a_kept_seed_is_the_same_request() {
    let asked = Pending::from_seed([3; KEY]);
    let file = seal(asked.recipient(), &seeds(), b"kept").unwrap();
    let kept = Pending::from_seed(asked.seed());
    assert_eq!(kept.accept(&file).unwrap(), b"kept");
}

#[test]
fn a_low_order_recipient_is_refused() {
    assert_eq!(seal([0; KEY], &seeds(), b"sk"), Err(Refused::LowOrderKey));
}

#[test]
fn a_value_sealed_to_a_nodes_ed25519_key_opens_with_that_nodes_seed_alone() {
    let seed = [7; KEY];
    let public = ed25519_dalek::SigningKey::from_bytes(&seed)
        .verifying_key()
        .to_bytes();
    let file = seal(node_recipient(&public).unwrap(), &seeds(), b"accounts").unwrap();
    assert_eq!(open_as_node(&seed, &file).unwrap(), b"accounts");
    assert_eq!(open_as_node(&[8; KEY], &file), Err(Refused::Unopenable));
    let mut neutral = [0; KEY];
    neutral[0] = 1;
    assert_eq!(node_recipient(&neutral), Err(Refused::LowOrderKey));
}
