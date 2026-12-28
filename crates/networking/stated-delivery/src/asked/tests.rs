use super::*;

const PEER: char = 'p';

fn queued(token: Token, link: Link) -> Fate<char> {
    Fate::Queued {
        peer: PEER,
        token,
        link,
    }
}

fn refused(token: Token, why: Refusal) -> Fate<char> {
    Fate::Refused {
        peer: PEER,
        token,
        why,
    }
}

fn ended(link: Link) -> Fate<char> {
    Fate::Ended { peer: PEER, link }
}

fn asked(ids: &[(u8, Token)]) -> Asked<char, u8> {
    let mut asked = Asked::default();
    for (id, token) in ids {
        asked.sent(*id, PEER, *token);
    }
    asked
}

#[test]
fn an_answered_request_is_lost_to_no_later_end() {
    let mut asked = asked(&[(1, 0)]);
    assert!(asked.told(&queued(0, 3)).is_empty());
    asked.forget(1);
    assert!(asked.told(&ended(3)).is_empty());
    assert!(asked.told(&refused(0, Refusal::NoSubchannel)).is_empty());
}

#[test]
fn a_refused_request_is_lost_once_and_by_why_it_was_refused() {
    let mut asked = asked(&[(1, 0), (2, 1), (3, 2)]);
    let unread = asked.told(&refused(0, Refusal::NoSubchannel));
    assert_eq!(unread, [(1, Lost::Unread)]);
    let unsent = asked.told(&refused(1, Refusal::NoLink));
    assert_eq!(unsent, [(2, Lost::Unsent)]);
    assert!(asked.told(&refused(1, Refusal::NoLink)).is_empty());
}

#[test]
fn an_ended_link_loses_only_what_was_queued_on_it() {
    let mut asked = asked(&[(1, 0), (2, 1)]);
    asked.told(&queued(0, 3));
    assert_eq!(asked.told(&ended(3)), [(1, Lost::Cut)]);
    asked.told(&queued(1, 4));
    assert!(asked.told(&ended(3)).is_empty());
    assert_eq!(asked.told(&ended(4)), [(2, Lost::Cut)]);
}

#[test]
fn an_ended_link_loses_the_plain_requests_it_carried_and_they_take_no_stated_ones_room() {
    let mut asked = asked(&[(1, 0)]);
    asked.sent_plain(2, 3);
    asked.sent_plain(3, 4);
    asked.sent_plain(4, 3);
    assert!(asked.takes_room(1) && !asked.takes_room(2));
    assert_eq!(asked.unanswered(&PEER), 1);
    asked.forget(4);
    assert_eq!(asked.told(&ended(3)), [(2, Lost::Cut)]);
    assert!(asked.told(&ended(3)).is_empty());
    assert_eq!(asked.told(&ended(4)), [(3, Lost::Cut)]);
}

#[test]
fn a_request_counts_at_its_peer_until_it_is_answered_or_lost() {
    let mut asked = asked(&[(1, 0), (2, 1), (3, 2)]);
    asked.sent(4, 'q', 3);
    asked.told(&queued(0, 3));
    assert_eq!((asked.unanswered(&PEER), asked.unanswered(&'q')), (3, 1));
    asked.forget(2);
    asked.forget(2);
    assert_eq!(asked.unanswered(&PEER), 2);
    asked.told(&ended(3));
    asked.told(&refused(2, Refusal::NoLink));
    assert_eq!((asked.unanswered(&PEER), asked.unanswered(&'q')), (0, 1));
}
