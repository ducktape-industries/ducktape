//! Who answers a read under each protocol version, the one a pin names among them, and that a change
//! of version inside an epoch is seen as a change of who answers.
use super::*;
use crate::protocol::Activation;

const RESIDENT: &[u8] = b"resident";
const V1: &[u8] = b"v1";
const V2: &[u8] = b"v2";

fn epoch(rules: Version) -> Seated {
    Seated {
        epoch: 0,
        epoch_length: 8,
        members: vec![RESIDENT.to_vec(), V1.to_vec(), V2.to_vec()],
        validators: vec![V1.to_vec(), V2.to_vec()],
        validators_answer: rules >= Version::ValidatorsAnswer,
        until_answered: rules >= Version::UntilAnswered,
    }
}

#[test]
fn before_its_version_the_elected_member_alone_answers_as_the_old_blocks_ran() {
    let seated = epoch(Version::First);
    assert_eq!(seated.answerers(None, 0, 1), vec![RESIDENT]);
    assert_eq!(seated.answerers(None, 1, 1), vec![V1]);
    assert_eq!(seated.answerers(None, 2, 1), vec![V2]);
}

#[test]
fn from_its_version_every_validator_answers_in_turn_and_no_resident_does() {
    for rules in [Version::ValidatorsAnswer, Version::UntilAnswered] {
        let seated = epoch(rules);
        let turns = |id| seated.answerers(None, id, 1);
        assert_eq!(turns(0), vec![V1, V2]);
        assert_eq!(turns(1), vec![V2, V1]);
        assert_eq!(turns(2), vec![V1, V2]);
    }
}

#[test]
fn below_until_answered_a_pinned_member_answers_alone() {
    let pin = namespace::Responder {
        from: 3,
        key: RESIDENT.to_vec(),
    };
    for rules in [Version::First, Version::ValidatorsAnswer, Version::Limits] {
        let seated = epoch(rules);
        assert_eq!(seated.answerers(Some(&pin), 1, 3), vec![RESIDENT]);
        assert_eq!(
            seated.answerers(Some(&pin), 1, 2),
            seated.answerers(None, 1, 2)
        );
    }
}

#[test]
fn a_pin_names_the_validator_that_answers_first_and_the_others_follow_it() {
    let seated = epoch(Version::UntilAnswered);
    let turns = |key: &[u8], made| {
        let pin = namespace::Responder {
            from: 3,
            key: key.to_vec(),
        };
        let turns = seated.answerers(Some(&pin), 1, made);
        turns.into_iter().map(<[u8]>::to_vec).collect::<Vec<_>>()
    };
    assert_eq!(turns(V1, 3), [V1, V2]);
    assert_eq!(turns(V1, 2), [V2, V1], "asked before the pin");
    assert_eq!(turns(V2, 3), [V2, V1]);
    let unseen = "no block shows a member that is no validator stopped";
    assert_eq!(turns(RESIDENT, 3), [V2, V1], "{unseen}");
}

#[test]
fn a_version_that_starts_inside_an_epoch_changes_who_answers_there() {
    let runs = [
        (Version::Limits, Version::Limits, true),
        (Version::First, Version::ValidatorsAnswer, false),
        (Version::Limits, Version::UntilAnswered, false),
    ];
    for (seated, running, same) in runs {
        let responders = Responders {
            schedule: Schedule::initial(Activation {
                version: running as u64,
                from: 1,
            }),
            seated: epoch(seated),
            read_pin: None,
            preparation_pin: None,
        };
        assert_eq!(responders.answer_at(1), same, "{seated:?} to {running:?}");
    }
}
