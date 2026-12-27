use super::*;

type Asked = Ledger<char, &'static str>;
type Steps = Vec<Step<char, &'static str>>;

const PEER: char = 'p';

fn ledger(bursts: &[(Channel, u64)]) -> Asked {
    Ledger::new(PEER, 4, bursts.iter().copied())
}

fn sent(ledger: &mut Asked, tokens: impl IntoIterator<Item = Token>) -> Steps {
    let mut steps = Vec::new();
    for token in tokens {
        let handed = Handed {
            channel: 9,
            token,
            message: "ask",
            priority: false,
        };
        ledger.send(handed, &mut steps);
    }
    steps
}

fn told(ledger: &mut Asked, events: impl IntoIterator<Item = Event>) -> Steps {
    let mut steps = Vec::new();
    for event in events {
        ledger.on(event, &mut steps);
    }
    ledger.settle(&mut steps);
    steps
}

fn credit(channel: Channel, amount: u64) -> Step<char, &'static str> {
    Step::Write(Written::Frame(Frame::Credit { channel, amount }))
}

fn fate(fate: Fate<char>) -> Step<char, &'static str> {
    Step::Tell { channel: 9, fate }
}

fn queued(token: Token) -> Step<char, &'static str> {
    fate(Fate::Queued {
        peer: PEER,
        token,
        link: 4,
    })
}

fn credited(amount: u64) -> Step<char, &'static str> {
    fate(Fate::Credited {
        peer: PEER,
        link: 4,
        amount,
    })
}

fn refused(token: Token, why: Refusal) -> Step<char, &'static str> {
    fate(Fate::Refused {
        peer: PEER,
        token,
        why,
    })
}

const ASK: Step<char, &'static str> = Step::Write(Written::Message("ask"));

#[test]
fn a_link_the_peer_never_credited_refuses_as_not_stated() {
    let mut ledger = ledger(&[(9, 2)]);
    let steps = sent(&mut ledger, [1]);
    assert_eq!(steps, [refused(1, Refusal::NotStated)]);
}

#[test]
fn credit_opens_the_link_and_writes_only_within_it() {
    let mut ledger = ledger(&[(9, 2)]);
    let granted = |amount| Event::PeerCredit { channel: 9, amount };
    let steps = told(&mut ledger, [granted(1)]);
    assert_eq!(steps, [Step::Open(9), credited(1)]);
    assert_eq!(sent(&mut ledger, [1, 2]), [queued(1), ASK, queued(2)]);
    assert_eq!(told(&mut ledger, [granted(3)]), [credited(3), ASK]);
}

#[test]
fn a_peer_that_holds_back_more_than_a_burst_ends_the_link() {
    let mut ledger = ledger(&[(9, 2)]);
    told(
        &mut ledger,
        [Event::PeerCredit {
            channel: 9,
            amount: 1,
        }],
    );
    let within = sent(&mut ledger, [1, 2, 3]);
    assert_eq!(within, [queued(1), ASK, queued(2), queued(3)]);
    let past = sent(&mut ledger, [4]);
    assert_eq!(past, [refused(4, Refusal::NoLink), Step::End]);
}

#[test]
fn a_peer_refusal_is_told_as_no_subchannel_and_on_no_other_channel() {
    let mut ledger = ledger(&[(9, 2)]);
    let refusals = [(9, 5), (8, 6)].map(|(channel, token)| Event::PeerRefused { channel, token });
    let steps = told(&mut ledger, refusals);
    assert_eq!(steps, [refused(5, Refusal::NoSubchannel)]);
}

#[test]
fn activation_grants_each_burst_once_and_returns_coalesce() {
    let mut ledger = ledger(&[(9, 2), (11, 3)]);
    let steps = told(&mut ledger, [Event::Activated, Event::Activated]);
    assert_eq!(steps, [credit(9, 2), credit(11, 3)]);

    let untaken = Event::Untaken {
        channel: 11,
        token: 7,
    };
    let steps = told(&mut ledger, [Event::Done(9), Event::Done(9), untaken]);
    let answer = Frame::Refused {
        channel: 11,
        token: 7,
    };
    let answered = Step::Write(Written::Frame(answer));
    assert_eq!(steps, [answered, credit(9, 2)]);
    assert!(told(&mut ledger, []).is_empty());
}
