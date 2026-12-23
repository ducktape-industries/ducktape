use super::*;

fn ends() -> (Asking, Answering) {
    let code = SetupCode::mint();
    let (asking, answering) = (Asking::new(code.clone()), Answering::new(code));
    asking.heard_run(answering.run().bytes()).unwrap();
    (asking, answering)
}

#[test]
fn an_ask_is_taken_once_and_its_answer_opens_over_it_alone() {
    let (asking, answering) = ends();
    let asked = asking.ask(b"found").unwrap();
    let (plain, owed) = answering.take(asked.closed()).unwrap();
    assert_eq!(plain, b"found");
    let answer = owed.close(b"founding").unwrap();
    assert_eq!(asked.open(&answer).unwrap(), b"founding");
    assert_eq!(
        answering.take(asked.closed()).err(),
        Some(Untaken::Taken),
        "an ask sent again was taken as new"
    );
    let next = asking.ask(b"found").unwrap();
    assert_eq!(
        next.open(&answer),
        Err(Unanswered::Mismatched),
        "an answer sent again answered the next ask"
    );
}

#[test]
fn an_ask_of_an_earlier_start_is_refused_until_the_client_hears_the_new_one() {
    let code = SetupCode::mint();
    let asking = Asking::new(code.clone());
    let (before, now) = (Answering::new(code.clone()), Answering::new(code));
    asking.heard_run(before.run().bytes()).unwrap();
    let old = asking.ask(b"restart").unwrap();
    assert!(before.take(old.closed()).is_ok());
    assert_eq!(now.take(old.closed()).err(), Some(Untaken::AnotherRun));
    let renamed = [now.run().bytes(), &old.closed()[RUN..]].concat();
    assert_eq!(now.take(&renamed).err(), Some(Untaken::Mismatched));
    asking.heard_run(now.run().bytes()).unwrap();
    let asked = asking.ask(b"restart").unwrap();
    assert_eq!(now.take(asked.closed()).unwrap().0, b"restart");
}

#[test]
fn an_ask_is_never_read_as_an_answer_and_another_code_opens_neither() {
    let (asking, answering) = ends();
    let asked = asking.ask(b"found").unwrap();
    assert_eq!(
        asked.open(&asked.closed()[RUN..]),
        Err(Unanswered::Mismatched)
    );
    let stranger = Asking::new(SetupCode::mint());
    stranger.heard_run(answering.run().bytes()).unwrap();
    let foreign = stranger.ask(b"found").unwrap();
    assert_eq!(
        answering.take(foreign.closed()).err(),
        Some(Untaken::Mismatched)
    );
    assert_eq!(answering.take(b"short").err(), Some(Untaken::Mismatched));
    assert_eq!(asking.heard_run(b"short"), Err(Unanswered::Unnamed));
}
