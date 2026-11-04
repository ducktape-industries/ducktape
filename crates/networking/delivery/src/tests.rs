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
