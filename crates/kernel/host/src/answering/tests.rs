//! Who answers a read under each protocol version, and that a change of version inside an epoch is
//! seen as a change of who answers.
use super::*;
use crate::protocol::Activation;

const RESIDENT: &[u8] = b"resident";
const V1: &[u8] = b"v1";
const V2: &[u8] = b"v2";

fn epoch(validators_answer: bool) -> Seated {
    Seated {
        epoch: 0,
        epoch_length: 8,
        members: vec![RESIDENT.to_vec(), V1.to_vec(), V2.to_vec()],
        validators: vec![V1.to_vec(), V2.to_vec()],
        validators_answer,
    }
}

#[test]
fn before_its_version_the_elected_member_alone_answers_as_the_old_blocks_ran() {
    let seated = epoch(false);
    assert_eq!(seated.answerers(None, 0, 1), vec![RESIDENT]);
    assert_eq!(seated.answerers(None, 1, 1), vec![V1]);
    assert_eq!(seated.answerers(None, 2, 1), vec![V2]);
}

#[test]
fn from_its_version_every_validator_answers_in_turn_and_no_resident_does() {
    let seated = epoch(true);
    assert_eq!(seated.answerers(None, 0, 1), vec![V1, V2]);
    assert_eq!(seated.answerers(None, 1, 1), vec![V2, V1]);
    assert_eq!(seated.answerers(None, 2, 1), vec![V1, V2]);
}

#[test]
fn a_pin_names_who_answers_under_either_version() {
    let pin = namespace::Responder {
        from: 3,
        key: RESIDENT.to_vec(),
    };
    for validators_answer in [false, true] {
        let seated = epoch(validators_answer);
        assert_eq!(seated.answerers(Some(&pin), 1, 3), vec![RESIDENT]);
        assert_eq!(
            seated.answerers(Some(&pin), 1, 2),
            seated.answerers(None, 1, 2)
        );
    }
}

#[test]
fn a_version_that_starts_inside_an_epoch_changes_who_answers_there() {
    let responders = Responders {
        schedule: Schedule::initial(Activation {
            version: Version::ValidatorsAnswer as u64,
            from: 1,
        }),
        seated: epoch(false),
        read_pin: None,
        preparation_pin: None,
    };
    assert!(responders.answer_at(0));
    assert!(!responders.answer_at(1));
}
