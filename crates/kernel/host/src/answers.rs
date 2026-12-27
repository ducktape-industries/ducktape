//! What programs answered while one block runs, so the same question is worked out once. An answer
//! stands until a row it read is written or has a write undone, and whoever is given it again pays the
//! fuel it took and is marked as reading the bodies it read, so a block's outcome is the same as if
//! every question were run.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use abi::{Env, ProgramCall, ProgramId, Refusal};
use state::Overlay;

use crate::reads::ReadSet;

#[derive(Default)]
pub(crate) struct Answers(Mutex<BTreeMap<Question, Arc<Answer>>>);

/// All a query can tell two askings apart by, besides rows and what one block holds constant.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Question(Vec<u8>);

pub(crate) struct Answer {
    pub(crate) reply: Result<Vec<u8>, Refusal>,
    pub(crate) reads: ReadSet,
    /// Whether its run read a body every holder of which says no block does.
    pub(crate) read_unread: bool,
    pub(crate) price: Price,
    pub(crate) writes_and_undos: u64,
}

/// What an answer costs whoever is given it again: the fuel its run burned, or nothing where the
/// network counts none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Price {
    Fuel(u64),
    Uncounted,
}

impl Question {
    pub(crate) fn new(stack: &[ProgramId], env: &Env, call: &ProgramCall) -> Question {
        let Env {
            network: _,
            height: _,
            time: _,
            roles: _,
            me,
            origin,
            sender,
            cause,
        } = env;
        Question(abi::encode(&(stack, me, origin, sender, cause, call)))
    }
}

impl Price {
    /// The price of a run that began with `before` and ended with `after`; none where it may have
    /// ended because its fuel did.
    pub(crate) fn of(before: Option<u64>, after: Option<u64>) -> Option<Price> {
        match (before, after) {
            (None, None) => Some(Price::Uncounted),
            (Some(before), Some(after)) if after > 0 => {
                Some(Price::Fuel(before.saturating_sub(after)))
            }
            _ => None,
        }
    }

    /// What an asker holding `fuel` has once it paid; none where it cannot pay and keep some, or
    /// its fuel is counted and the answer's was not.
    fn leaves(self, fuel: Option<u64>) -> Option<Option<u64>> {
        match (self, fuel) {
            (Price::Uncounted, None) => Some(None),
            (Price::Fuel(burned), Some(held)) if held > burned => Some(Some(held - burned)),
            _ => None,
        }
    }
}

impl Answers {
    pub(crate) fn again(
        &self,
        question: &Question,
        overlay: &Overlay,
        fuel: &mut Option<u64>,
    ) -> Option<Arc<Answer>> {
        let answer = self.kept().get(question).cloned()?;
        let left = answer.price.leaves(*fuel)?;
        if !answer.reads.stands(overlay, answer.writes_and_undos) {
            return None;
        }
        *fuel = left;
        Some(answer)
    }

    pub(crate) fn keeps(&self, question: &Question) -> bool {
        self.kept().contains_key(question)
    }

    pub(crate) fn keep(&self, question: Question, answer: Answer) {
        self.kept().insert(question, Arc::new(answer));
    }

    fn kept(&self) -> MutexGuard<'_, BTreeMap<Question, Arc<Answer>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use abi::{Cause, Entry, Env, Origin, ProgramCall, Roles, Scan};
    use state::Overlay;

    use super::{Answer, Answers, Price, Question};
    use crate::reads::ReadSet;

    fn question(origin: Origin, stack: &[&str]) -> Question {
        let env = Env {
            network: Vec::new(),
            height: 1,
            time: 1,
            me: "identity".to_owned(),
            origin,
            sender: None,
            roles: Roles::default(),
            cause: Cause::Direct,
        };
        let stack: Vec<_> = stack.iter().map(|program| (*program).to_owned()).collect();
        Question::new(&stack, &env, &ProgramCall::Query(b"who".to_vec()))
    }

    fn answer(program: &str, overlay: &Overlay) -> Answer {
        let mut reads = ReadSet::default();
        reads.point(program, b"k");
        Answer {
            reply: Ok(b"5".to_vec()),
            reads,
            read_unread: false,
            price: Price::Fuel(10),
            writes_and_undos: overlay.writes_and_undos(),
        }
    }

    #[test]
    fn an_answer_is_given_again_at_its_price_until_what_it_read_moves() {
        let answers = Answers::default();
        let asked = question(Origin::System, &["identity"]);
        let mut overlay = Overlay::default();
        answers.keep(asked.clone(), answer("identity", &overlay));
        overlay.set("chat", b"k".to_vec(), b"v".to_vec());
        overlay.set("identity", b"another".to_vec(), b"v".to_vec());
        let mut fuel = Some(100);
        assert!(answers.again(&asked, &overlay, &mut fuel).is_some());
        assert_eq!(fuel, Some(90));
        overlay.set("identity", b"k".to_vec(), b"v".to_vec());
        assert!(answers.again(&asked, &overlay, &mut fuel).is_none());
        assert_eq!(fuel, Some(90));
        assert!(answers.keeps(&asked), "it was asked before all the same");
    }

    #[test]
    fn an_answer_that_read_a_write_ends_as_the_write_is_undone() {
        let answers = Answers::default();
        let asked = question(Origin::System, &["identity"]);
        let mut overlay = Overlay::default();
        let checkpoint = overlay.checkpoint();
        overlay.set("identity", b"k".to_vec(), b"v".to_vec());
        answers.keep(asked.clone(), answer("identity", &overlay));
        assert!(answers.again(&asked, &overlay, &mut Some(100)).is_some());
        overlay.restore(checkpoint);
        assert!(answers.again(&asked, &overlay, &mut Some(100)).is_none());
    }

    #[test]
    fn an_asking_that_cannot_pay_and_have_fuel_left_runs_the_question() {
        let answers = Answers::default();
        let asked = question(Origin::System, &["identity"]);
        let overlay = Overlay::default();
        answers.keep(asked.clone(), answer("identity", &overlay));
        let mut fuel = Some(10);
        assert!(answers.again(&asked, &overlay, &mut fuel).is_none());
        assert_eq!(fuel, Some(10));
        assert!(answers.again(&asked, &overlay, &mut None).is_none());
        assert!(answers.again(&asked, &overlay, &mut Some(11)).is_some());
    }

    #[test]
    fn another_asker_or_another_stack_is_another_question() {
        let answers = Answers::default();
        let overlay = Overlay::default();
        let chat = Origin::Program("chat".to_owned());
        let asked = question(chat.clone(), &["chat", "identity"]);
        answers.keep(asked.clone(), answer("identity", &overlay));
        let elsewhere = question(Origin::Program("task".to_owned()), &["chat", "identity"]);
        let deeper = question(chat, &["task", "chat", "identity"]);
        for other in [elsewhere, deeper] {
            assert!(answers.again(&other, &overlay, &mut Some(100)).is_none());
        }
        assert!(answers.again(&asked, &overlay, &mut Some(100)).is_some());
    }

    #[test]
    fn an_answer_that_walked_rows_stands_until_one_moves_where_it_walked() {
        let row = |key: &[u8]| Entry {
            key: key.to_vec(),
            value: Vec::new(),
        };
        let to_the_end = Scan::prefix(b"a/");
        let first_two = Scan::prefix(b"a/").limit(2);
        let found = [row(b"a/1"), row(b"a/3")];
        let walked = [
            (&to_the_end, &b"a/4"[..], true),
            (&to_the_end, b"b", false),
            (&first_two, b"a/2", true),
            (&first_two, b"a/3", true),
            (&first_two, b"a/4", false),
        ];
        for (scan, written, moves) in walked {
            let answers = Answers::default();
            let asked = question(Origin::System, &["identity"]);
            let mut overlay = Overlay::default();
            let mut walk = answer("identity", &overlay);
            walk.reads.scanned("identity", scan, &found);
            answers.keep(asked.clone(), walk);
            overlay.set("identity", written.to_vec(), Vec::new());
            let again = answers.again(&asked, &overlay, &mut Some(100));
            assert_eq!(again.is_none(), moves, "{written:?}");
        }
    }

    #[test]
    fn an_answer_that_read_a_program_whole_ends_with_any_write_to_it() {
        let answers = Answers::default();
        let asked = question(Origin::System, &["identity"]);
        let mut overlay = Overlay::default();
        let mut whole = answer("identity", &overlay);
        whole.reads.whole("chat");
        answers.keep(asked.clone(), whole);
        assert!(answers.again(&asked, &overlay, &mut Some(100)).is_some());
        overlay.set("chat", b"any".to_vec(), Vec::new());
        assert!(answers.again(&asked, &overlay, &mut Some(100)).is_none());
    }

    #[test]
    fn where_no_fuel_is_counted_an_answer_is_given_again_for_nothing() {
        let answers = Answers::default();
        let asked = question(Origin::System, &["identity"]);
        let mut overlay = Overlay::default();
        let uncounted = Answer {
            price: Price::of(None, None).unwrap(),
            ..answer("identity", &overlay)
        };
        answers.keep(asked.clone(), uncounted);
        let mut fuel = None;
        assert!(answers.again(&asked, &overlay, &mut fuel).is_some());
        assert_eq!(fuel, None);
        assert!(answers.again(&asked, &overlay, &mut Some(100)).is_none());
        overlay.set("identity", b"k".to_vec(), b"v".to_vec());
        assert!(answers.again(&asked, &overlay, &mut None).is_none());
    }

    #[test]
    fn a_run_that_may_have_ended_for_want_of_fuel_has_no_price() {
        assert_eq!(Price::of(Some(100), Some(60)), Some(Price::Fuel(40)));
        assert_eq!(Price::of(Some(100), Some(0)), None);
        assert_eq!(Price::of(None, None), Some(Price::Uncounted));
    }
}
