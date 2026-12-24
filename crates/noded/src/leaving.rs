//! When this node leaves to become the core its network adopted. A validator says so on the chain
//! first, and goes once the others alone sign what is final; until one has signed as the new core
//! only one may be away. A node that signs nothing goes once a validator has.
use std::collections::BTreeMap;

use abi::protocol::Turns;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Turn {
    /// Another goes first.
    Waits,
    /// It says on the chain that it leaves.
    Says,
    /// Its word stands in the row, and it goes once the others do without it.
    Stands,
    Leaves,
}

/// What this node says on the chain of leaving for the core that `decision` adopted, which `stands` once the row lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Word {
    pub decision: u64,
    pub stands: bool,
}

/// What a node knows of the others at the block it applied last.
pub(crate) struct Standing<'a> {
    pub me: &'a [u8],
    pub seated: &'a [Vec<u8>],
    pub signed: &'a BTreeMap<Vec<u8>, u64>,
    pub tip: u64,
}

pub(crate) fn turn(turns: &Turns, standing: &Standing<'_>) -> Turn {
    let signs_nothing = !standing.seated.iter().any(|key| key == standing.me);
    if signs_nothing {
        return match turns.signed {
            true => Turn::Leaves,
            false => Turn::Waits,
        };
    }
    let mine =
        |away: &abi::protocol::Away| away.key == standing.me && away.decision == turns.decision;
    if let Some(place) = turns.away.iter().position(mine) {
        let earlier = turns.away[..place].iter().map(|away| &away.key);
        return match others_do_without(standing, &earlier.collect::<Vec<_>>()) {
            true => Turn::Leaves,
            false => Turn::Stands,
        };
    }
    let another_tries = turns
        .away
        .iter()
        .any(|away| away.decision == turns.decision && away.key != standing.me);
    let tried_already = another_tries || turns.failed.is_some();
    match turns.signed || !tried_already {
        true => Turn::Says,
        false => Turn::Waits,
    }
}

fn others_do_without(standing: &Standing<'_>, earlier: &[&Vec<u8>]) -> bool {
    let sign_the_tip = standing.seated.iter().filter(|key| {
        let is_another = key.as_slice() != standing.me && !earlier.contains(key);
        is_another && standing.signed.get(*key) == Some(&standing.tip)
    });
    sign_the_tip.count() >= needed(standing.seated.len())
}

fn needed(validators: usize) -> usize {
    let spare = validators.saturating_sub(1) / 3;
    validators.saturating_sub(spare.max(1))
}

#[cfg(test)]
mod tests {
    use abi::protocol::{Away, Failed};

    use super::*;

    const TIP: u64 = 40;

    struct Net {
        seated: Vec<Vec<u8>>,
        signed: BTreeMap<Vec<u8>, u64>,
        turns: Turns,
    }

    impl Net {
        fn of(validators: u8) -> Net {
            let seated: Vec<_> = (0..validators).map(|key| vec![key]).collect();
            Net {
                signed: seated.iter().map(|key| (key.clone(), TIP)).collect(),
                seated,
                turns: Turns {
                    decision: 2,
                    version: 9,
                    signed: false,
                    failed: None,
                    away: Vec::new(),
                    source: None,
                },
            }
        }

        fn away(mut self, keys: &[u8]) -> Net {
            let away = |key: &u8| Away {
                key: vec![*key],
                decision: 2,
            };
            self.turns.away = keys.iter().map(away).collect();
            self
        }

        fn off(mut self, key: u8) -> Net {
            self.signed.insert(vec![key], TIP - 1);
            self
        }

        fn proven(mut self) -> Net {
            self.turns.signed = true;
            self
        }

        fn turn(&self, me: u8) -> Turn {
            let standing = Standing {
                me: &[me],
                seated: &self.seated,
                signed: &self.signed,
                tip: TIP,
            };
            turn(&self.turns, &standing)
        }
    }

    #[test]
    fn until_one_has_signed_as_the_new_core_only_the_first_to_say_so_goes() {
        let five = Net::of(5);
        assert_eq!((five.turn(0), five.turn(4)), (Turn::Says, Turn::Says));
        let one = five.away(&[3]);
        assert_eq!((one.turn(3), one.turn(0)), (Turn::Leaves, Turn::Waits));
        assert_eq!(one.turn(9), Turn::Waits, "a node that signs nothing");
        let mut failed = Net::of(5);
        failed.turns.failed = Some(Failed {
            key: vec![3],
            why: "no".to_owned(),
        });
        assert_eq!(failed.turn(0), Turn::Waits);
        assert_eq!(failed.turn(9), Turn::Waits);
        let proven = Net::of(5).proven();
        assert_eq!((proven.turn(0), proven.turn(9)), (Turn::Says, Turn::Leaves));
    }

    #[test]
    fn one_leaves_only_while_the_others_make_a_quorum_without_it_and_the_earlier_ones() {
        let four = Net::of(4).proven().away(&[0, 1]);
        assert_eq!((four.turn(0), four.turn(1)), (Turn::Leaves, Turn::Stands));
        let seven = Net::of(7).proven().away(&[0, 1, 2]);
        assert_eq!((seven.turn(1), seven.turn(2)), (Turn::Leaves, Turn::Stands));
        let one_off = |n| Net::of(n).off(n - 1).proven().away(&[0]);
        assert_eq!(one_off(4).turn(0), Turn::Stands);
        assert_eq!(one_off(6).turn(0), Turn::Stands);
        assert_eq!(one_off(7).turn(0), Turn::Leaves);
    }

    #[test]
    fn a_network_too_small_to_spare_one_lets_one_go_while_every_other_signs() {
        assert_eq!(Net::of(1).away(&[0]).turn(0), Turn::Leaves);
        for validators in [2, 3] {
            let net = Net::of(validators).away(&[0]);
            assert_eq!(net.turn(0), Turn::Leaves);
            assert_eq!(net.off(1).turn(0), Turn::Stands);
            let both = Net::of(validators).proven().away(&[1, 0]);
            assert_eq!(both.turn(0), Turn::Stands);
        }
    }

    #[test]
    fn a_word_given_for_an_earlier_decision_is_given_again() {
        let mut net = Net::of(4).away(&[0]);
        net.turns.decision = 3;
        assert_eq!(net.turn(0), Turn::Says);
        assert_eq!(net.turn(1), Turn::Says);
    }

    #[test]
    fn no_two_leave_together_past_what_a_quorum_spares_whatever_the_order() {
        for validators in 4..=13u8 {
            let order: Vec<u8> = (0..validators).rev().collect();
            let net = Net::of(validators).proven().away(&order);
            let leaving = order.iter().filter(|me| net.turn(**me) == Turn::Leaves);
            assert_eq!(leaving.count(), usize::from((validators - 1) / 3));
        }
    }
}
