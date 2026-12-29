use super::*;
use crate::testkit::{FIRST, SECOND, Set, THIRD, card, computer, founded_by, seated, signed, step};
use crate::{Founding, GoesBy, Sought};

const PLACES: usize = 16;

fn empty() -> Registry {
    Registry::restored([], PLACES)
}

fn whole(founding: &Founding) -> Named {
    Named::Whole(founding.genesis())
}

fn id(founding: &Founding) -> Named {
    let id = founding.id().unwrap();
    Named::Id {
        label: id.label,
        salt: id.salt,
    }
}

fn registers(
    registry: &mut Registry,
    founding: &Founding,
    epoch: u64,
    set: Set,
    of: u64,
) -> Answer {
    let card = signed(founding, epoch, set, of);
    registry.register(of, &computer(of), card, Vec::new()).0
}

fn found(answer: Answer) -> Found {
    match answer {
        Answer::Found(found) => found,
        other => panic!("{other:?}"),
    }
}

/// A network founded before a first block named its computers.
fn unnamed(time: u64) -> Founding {
    Founding {
        time,
        beginning: None,
        ..founded_by(FIRST)
    }
}

#[test]
fn a_network_is_found_by_its_id_while_one_of_its_computers_is_connected() {
    let mut registry = empty();
    let founding = founded_by(FIRST);
    assert_eq!(
        registry.find(&id(&founding), None),
        Answer::Not(Turned::Unknown)
    );
    let card = signed(&founding, 1, FIRST, 2);
    let (answer, taken) = registry.register(2, &computer(2), card.clone(), Vec::new());
    assert_eq!(answer, Answer::Registered);
    let kept = taken.keep[0].clone();
    assert_eq!(kept.genesis(), &founding.genesis());
    for named in [id(&founding), whole(&founding)] {
        assert_eq!(found(registry.find(&named, None)).card, card);
    }
    assert!(registry.holds(&founding.genesis(), &computer(2)));
    registry.left(2);
    assert_eq!(
        registry.find(&id(&founding), None),
        Answer::Not(Turned::Away)
    );
    let restored = Registry::restored([kept], PLACES);
    assert_eq!(
        restored.find(&id(&founding), None),
        Answer::Not(Turned::Away)
    );
}

#[test]
fn a_network_known_already_is_kept_again_only_as_its_computers_change() {
    let mut registry = empty();
    let founding = founded_by(FIRST);
    registers(&mut registry, &founding, 1, FIRST, 1);
    let again = signed(&founding, 2, FIRST, 2);
    let (answer, taken) = registry.register(2, &computer(2), again, Vec::new());
    assert_eq!((answer, taken), (Answer::Registered, Taken::default()));
}

#[test]
fn a_computer_that_linked_again_stays_connected_as_its_earlier_stream_ends() {
    let mut registry = empty();
    let founding = founded_by(FIRST);
    for stream in [1, 2] {
        let card = signed(&founding, 1, FIRST, 3);
        registry.register(stream, &computer(3), card, Vec::new());
    }
    registry.left(1);
    assert!(registry.holds(&founding.genesis(), &computer(3)));
    registry.left(2);
    assert!(!registry.holds(&founding.genesis(), &computer(3)));
}

#[test]
fn the_card_that_stood_last_is_the_one_answered() {
    let mut registry = empty();
    let founding = founded_by(FIRST);
    for (epoch, of) in [(2, 1), (3, 2), (1, 3)] {
        registers(&mut registry, &founding, epoch, FIRST, of);
    }
    let newest = found(registry.find(&id(&founding), None));
    assert_eq!(newest.card.read().unwrap().computer, computer(2));
}

#[test]
fn a_changed_set_is_taken_by_the_steps_that_lead_to_it() {
    let mut registry = empty();
    let founding = founded_by(FIRST);
    registers(&mut registry, &founding, 1, FIRST, 1);
    let behind = Answer::Behind {
        set: seated(0, FIRST).set(),
    };
    assert_eq!(registers(&mut registry, &founding, 3, THIRD, 1), behind);
    let first = vec![step(1, SECOND)];
    let card = || signed(&founding, 3, THIRD, 1);
    let (part, taken) = registry.register(1, &computer(1), card(), first);
    let behind = Answer::Behind {
        set: seated(0, SECOND).set(),
    };
    assert_eq!(part, behind);
    assert!(!taken.keep.is_empty());
    let rest = vec![step(2, THIRD)];
    let (whole_way, _) = registry.register(1, &computer(1), card(), rest);
    assert_eq!(whole_way, Answer::Registered);
    let genesis = founding.genesis();
    for set in [FIRST, SECOND, THIRD] {
        let set = seated(0, set).set();
        let found = found(registry.find(&id(&founding), Some(set)));
        let known = Sought::Known(GoesBy { genesis, set });
        assert!(known.opened(&found).is_ok());
    }
}

#[test]
fn a_false_history_signed_by_computers_that_left_is_not_taken() {
    let mut registry = empty();
    let founding = founded_by(FIRST);
    registers(&mut registry, &founding, 1, FIRST, 1);
    let there = signed(&founding, 2, SECOND, 1);
    let (answer, _) = registry.register(1, &computer(1), there, vec![step(1, SECOND)]);
    assert_eq!(answer, Answer::Registered);
    let gone: Set = &[4, 11, 12, 13];
    let false_one = signed(&founding, 5, gone, 4);
    let (answer, taken) = registry.register(4, &computer(4), false_one, vec![step(5, gone)]);
    assert_eq!(answer, Answer::Not(Turned::Unfollowed));
    assert_eq!(taken, Taken::default());
    assert!(!registry.holds(&founding.genesis(), &computer(4)));
}

#[test]
fn a_card_goes_by_the_link_of_its_own_computer_alone() {
    let mut registry = empty();
    let card = signed(&founded_by(FIRST), 1, FIRST, 2);
    let (answer, _) = registry.register(3, &computer(3), card, Vec::new());
    assert!(
        matches!(answer, Answer::Not(Turned::Unfit(_))),
        "{answer:?}"
    );
}

#[test]
fn a_network_whose_first_block_names_no_computers_waits_for_the_operator() {
    let mut registry = empty();
    let founding = unnamed(7);
    let refused = Answer::Not(Turned::Unentered);
    assert_eq!(registers(&mut registry, &founding, 1, FIRST, 1), refused);
    registry
        .enter(founding.genesis(), seated(0, FIRST))
        .unwrap();
    let taken = registers(&mut registry, &founding, 1, FIRST, 1);
    assert_eq!(taken, Answer::Registered);
    let others: Set = &[11, 12, 13, 14];
    let behind = registers(&mut registry, &founding, 1, others, 11);
    assert!(matches!(behind, Answer::Behind { .. }), "{behind:?}");
    assert!(!registry.holds(&founding.genesis(), &computer(11)));
}

#[test]
fn of_two_networks_with_one_id_it_opens_the_first_until_the_operator_enters_the_other() {
    let [one, other] = [7, 8].map(|time| Founding {
        time,
        ..founded_by(FIRST)
    });
    let mut registry = empty();
    registers(&mut registry, &one, 1, FIRST, 1);
    registers(&mut registry, &other, 1, FIRST, 2);
    let same = Named::Id {
        label: "pond".into(),
        salt: Vec::new(),
    };
    assert_eq!(registry.find(&same, None), Answer::Not(Turned::Unknown));
    let opens = |registry: &Registry| {
        let mut named: Vec<&Entry> = registry.networks().collect();
        named.sort_by_key(|entry| entry.standing());
        *named[0].genesis()
    };
    assert_eq!(opens(&registry), one.genesis());
    registry.enter(other.genesis(), seated(0, FIRST)).unwrap();
    assert_eq!(opens(&registry), other.genesis());
    let by_all_of_it = found(registry.find(&whole(&one), None));
    assert_eq!(by_all_of_it.card.read().unwrap().founding, one);
}

#[test]
fn past_its_places_a_newcomer_takes_the_place_of_the_last_that_registered_itself() {
    let networks = [7, 8, 9, 10, 11].map(|time| Founding {
        time,
        ..founded_by(FIRST)
    });
    let mut registry = Registry::restored([], 2);
    registry
        .enter(networks[0].genesis(), seated(0, FIRST))
        .unwrap();
    registers(&mut registry, &networks[1], 1, FIRST, 1);
    registry.left(1);
    let mut told = 1;
    let mut comes = |registry: &mut Registry, network: &Founding| {
        told += 1;
        let card = signed(network, 1, FIRST, 2);
        let (answer, taken) = registry.register(told, &computer(2), card, Vec::new());
        assert_eq!(answer, Answer::Registered);
        taken.drop
    };
    assert!(comes(&mut registry, &networks[2]).is_empty());
    assert_eq!(comes(&mut registry, &networks[3]), [networks[2].genesis()]);
    assert_eq!(comes(&mut registry, &networks[4]), [networks[3].genesis()]);
    assert!(comes(&mut registry, &networks[1]).is_empty());

    let left: Vec<Genesis> = registry.networks().map(|entry| *entry.genesis()).collect();
    assert_eq!(left.len(), 3);
    for kept in [0, 1, 4] {
        assert!(left.contains(&networks[kept].genesis()));
    }
    registry
        .enter(networks[2].genesis(), seated(0, FIRST))
        .unwrap();
    assert_eq!(registry.networks().count(), 4);
}

#[test]
fn a_network_that_outgrows_its_place_forgets_its_own_earliest_sets_alone() {
    let mut entry = registered_alone(&founded_by(FIRST));
    let grown = |epoch, set| {
        let mut header = step(epoch, set);
        header.certificate = vec![0; MOST_KEPT / 3];
        let reached = seated(epoch, set);
        Step { header, reached }
    };
    entry.steps = vec![grown(1, SECOND), grown(2, THIRD)];
    let before = entry.clone();
    entry.forget_past_its_place();
    assert_eq!(entry, before);

    entry.steps.extend([grown(3, SECOND), grown(4, FIRST)]);
    let [.., third, fourth] = &entry.steps[..] else {
        unreachable!()
    };
    let newest = [third.clone(), fourth.clone()];
    entry.forget_past_its_place();
    assert_eq!(entry.earliest, seated(2, THIRD));
    assert_eq!(entry.steps, newest);
    assert!(size(&entry) <= MOST_KEPT);
}

fn registered_alone(founding: &Founding) -> Entry {
    let card = card(founding, 1, FIRST, 1).sign(&header_fixture::key(1));
    let (_, mut taken) = empty().register(1, &computer(1), card, Vec::new());
    taken.keep.remove(0)
}

#[test]
fn a_network_goes_once_none_of_its_computers_came_for_as_long_as_it_is_kept() {
    let mut registry = empty();
    registry.dawns(1);
    let founding = founded_by(FIRST);
    registers(&mut registry, &founding, 1, FIRST, 1);
    let mut seen = registry.dawns(5).keep;
    assert_eq!(
        seen.len(),
        1,
        "one with a computer connected is seen each day"
    );
    let kept = seen.remove(0);
    registry.left(1);
    let stranger = signed(&founding, 1, &[4, 11, 12, 13], 4);
    registry.register(4, &computer(4), stranger, Vec::new());
    assert_eq!(registry.dawns(5 + REMEMBERED_DAYS), Taken::default());
    let gone = Taken {
        keep: Vec::new(),
        drop: vec![founding.genesis()],
    };
    assert_eq!(registry.dawns(6 + REMEMBERED_DAYS), gone);
    let unknown = Answer::Not(Turned::Unknown);
    assert_eq!(registry.find(&whole(&founding), None), unknown);

    let mut restarted = Registry::restored([kept], PLACES);
    assert_eq!(restarted.dawns(4 + REMEMBERED_DAYS), Taken::default());
    let again = signed(&founding, 2, FIRST, 1);
    let (_, taken) = restarted.register(1, &computer(1), again, Vec::new());
    assert_eq!(taken.keep.len(), 1, "that it came is kept once a day");
    restarted.left(1);
    assert_eq!(restarted.dawns(6 + REMEMBERED_DAYS), Taken::default());
}

#[test]
fn a_network_is_forgotten_on_the_word_of_any_computer_that_runs_it_and_of_no_other() {
    let mut registry = empty();
    let founding = founded_by(FIRST);
    let genesis = founding.genesis();
    let gone = Taken {
        keep: Vec::new(),
        drop: vec![genesis],
    };
    let (answer, taken) = registry.forget(&computer(11), &genesis, Vec::new());
    assert_eq!((answer, &taken), (Answer::Forgotten, &gone));
    registers(&mut registry, &founding, 1, FIRST, 1);
    let behind = Answer::Behind {
        set: seated(0, FIRST).set(),
    };
    let stranger = computer(11);
    let (answer, taken) = registry.forget(&stranger, &genesis, Vec::new());
    assert_eq!((answer, taken), (behind, Taken::default()));
    let forged = vec![step(5, &[4, 11, 12, 13])];
    let (answer, _) = registry.forget(&stranger, &genesis, forged);
    assert_eq!(answer, Answer::Not(Turned::Unfollowed));
    assert!(registry.holds(&genesis, &computer(1)));

    let came_since = SECOND.iter().find(|of| !FIRST.contains(of)).unwrap();
    let steps = vec![step(1, SECOND)];
    let (answer, taken) = registry.forget(&computer(*came_since), &genesis, steps);
    assert_eq!((answer, taken), (Answer::Forgotten, gone));
    let unknown = Answer::Not(Turned::Unknown);
    assert_eq!(registry.find(&whole(&founding), None), unknown);
    registry.left(1);
    let again = registers(&mut registry, &founding, 1, FIRST, 1);
    assert_eq!(again, Answer::Registered);
}

#[test]
fn a_computer_that_came_since_has_its_network_forgotten_however_many_asks_the_steps_to_it_take() {
    let mut registry = empty();
    let founding = founded_by(FIRST);
    let genesis = founding.genesis();
    registers(&mut registry, &founding, 1, FIRST, 1);
    let came_last = THIRD.iter().find(|of| !SECOND.contains(of)).unwrap();
    let came_last = computer(*came_last);
    let halfway = Answer::Behind {
        set: seated(1, SECOND).set(),
    };
    let steps = vec![step(1, SECOND)];
    let (answer, taken) = registry.forget(&came_last, &genesis, steps);
    assert_eq!(answer, halfway);
    assert_eq!(taken.keep.len(), 1);
    let steps = vec![step(2, THIRD)];
    let (answer, _) = registry.forget(&came_last, &genesis, steps);
    assert_eq!(answer, Answer::Forgotten);
}

#[test]
fn an_introducer_that_keeps_none_takes_only_what_its_operator_entered() {
    let mut registry = Registry::restored([], 0);
    let founding = founded_by(FIRST);
    let none = Answer::Not(Turned::KeepsNone);
    assert_eq!(registers(&mut registry, &founding, 1, FIRST, 1), none);
    assert_eq!(registry.networks().count(), 0);
    let older = unnamed(7);
    registry.enter(older.genesis(), seated(0, FIRST)).unwrap();
    let taken = registers(&mut registry, &older, 1, FIRST, 1);
    assert_eq!(taken, Answer::Registered);
}
