//! Whom a blob this node lacks is asked of, in turn: the validators, the member that sent it, then the
//! residents, as `halo` lists them; the sender before all of them where the caller says so.
use commonware_cryptography::ed25519::PublicKey;
use halo::Seated;

pub(super) fn asked_in_turn(
    mut seated: Vec<Seated>,
    sender: Option<&PublicKey>,
    sender_first: bool,
) -> Vec<PublicKey> {
    seated.sort_by_key(|member| {
        let sent_it = sender == Some(&member.key);
        match (sent_it, member.validator) {
            (true, _) if sender_first => 0,
            (_, true) => 1,
            (true, false) => 2,
            (false, false) => 3,
        }
    });
    seated.into_iter().map(|member| member.key).collect()
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::{Signer as _, ed25519::PrivateKey};

    use super::*;

    fn key(seed: u64) -> PublicKey {
        PrivateKey::from_seed(seed).public_key()
    }

    fn seated(members: impl IntoIterator<Item = (u64, bool)>) -> Vec<Seated> {
        members
            .into_iter()
            .map(|(seed, validator)| Seated {
                key: key(seed),
                validator,
            })
            .collect()
    }

    #[test]
    fn the_sender_is_asked_first_only_when_told_and_otherwise_after_the_validators() {
        let others = || seated([(2, false), (0, true), (3, false)]);
        let sender = key(3);
        assert_eq!(
            asked_in_turn(others(), Some(&sender), true),
            [key(3), key(0), key(2)]
        );
        assert_eq!(
            asked_in_turn(others(), Some(&sender), false),
            [key(0), key(3), key(2)]
        );
        assert_eq!(
            asked_in_turn(others(), None, true),
            [key(0), key(2), key(3)]
        );
    }

    #[test]
    fn a_sender_that_votes_keeps_its_turn_among_the_validators() {
        let others = seated([(0, true), (1, true), (3, false)]);
        assert_eq!(
            asked_in_turn(others, Some(&key(1)), false),
            [key(0), key(1), key(3)]
        );
    }

    #[test]
    fn a_sender_that_holds_no_seat_is_not_asked() {
        let others = seated([(0, true), (2, false)]);
        assert_eq!(asked_in_turn(others, Some(&key(9)), true), [key(0), key(2)]);
    }
}
