use abi::carrier::{self, valset};

use super::valset_answer;

#[test]
fn a_valset_answer_is_the_validators_role_s_and_no_other() {
    let cleared = valset::Answer::HaloCleared(vec![vec![7]]);
    let answered = abi::encode(&carrier::Answer::Valset(cleared.clone()));
    assert_eq!(valset_answer(&answered).unwrap(), cleared);
    let other = carrier::Answer::Identity(carrier::identity::Answer::Account(None));
    assert!(valset_answer(&abi::encode(&other)).is_err());
    assert!(valset_answer(&[0xff]).is_err());
}
