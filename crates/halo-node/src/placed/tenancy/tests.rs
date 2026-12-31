// What stays open of the work a slot's runs were handed: a refused run's until one over it ends well,
// joined however the runs ended, a key's newest write winning, a follow's for whoever asks it; and
// what an allowance replaces.
use abi::role::halo::{Capability, FollowAsk};

use super::*;

fn stopped() -> String {
    "the node stopped".to_owned()
}

fn queue() -> Follow {
    follow("q/")
}

fn follow(prefix: &str) -> Follow {
    Follow::of(&FollowAsk {
        id: 0,
        program: "model".to_owned(),
        prefixes: vec![prefix.as_bytes().to_vec()],
    })
}

fn refused(tenancy: &Tenancy, event: Event, height: u64) {
    left_by(tenancy, Work::of(event, height));
}

fn refused_of(tenancy: &Tenancy, follow: Follow, event: Event) {
    left_by(tenancy, Work::followed(follow, event));
}

fn left_by(tenancy: &Tenancy, work: Work) {
    let left = work.left.expect("the event covers blocks");
    tenancy.leave(left, stopped());
}

fn reopened(tenancy: &Tenancy) -> Vec<Event> {
    reopened_to(tenancy, &[(2, queue())])
}

fn reopened_to(tenancy: &Tenancy, asked: &[(u32, Follow)]) -> Vec<Event> {
    let works = tenancy.reopened(asked);
    works.into_iter().map(|work| work.event).collect()
}

fn unfinished(since: u64, height: u64) -> Event {
    Event::Unfinished {
        since,
        height,
        why: stopped(),
    }
}

type Writes = Vec<(Vec<u8>, Option<Vec<u8>>)>;

fn writes(of: &[(&str, Option<&str>)]) -> Writes {
    let bytes = |text: &str| text.as_bytes().to_vec();
    (of.iter())
        .map(|(key, value)| (bytes(key), value.map(bytes)))
        .collect()
}

fn changed(since: u64, height: u64, of: &[(&str, Option<&str>)]) -> Event {
    Event::Changed {
        id: 2,
        since,
        height,
        writes: writes(of),
    }
}

fn unanswered(since: u64, height: u64, of: &[(&str, Option<&str>)]) -> Event {
    Event::Unanswered {
        id: 2,
        since,
        height,
        why: stopped(),
        writes: writes(of),
    }
}

#[test]
fn work_is_handed_again_after_each_refused_run_until_one_over_it_ends_well() {
    let tenancy = Tenancy::new(&Given::default());
    refused(&tenancy, Event::Placed { id: 4 }, 45);
    for _ in 0..3 {
        let mut works = tenancy.reopened(&[]);
        let work = works.pop().expect("the work is open");
        assert_eq!(work.event, unfinished(0, 45));
        assert!(works.is_empty());
        tenancy.leave(work.left.expect("it stays open while refused"), stopped());
    }
    assert_eq!(reopened(&tenancy), [unfinished(0, 45)]);
    assert_eq!(
        reopened(&tenancy),
        [],
        "a run over it that is not refused closes it"
    );
}

#[test]
fn work_refused_at_every_head_is_told_in_the_log_only_as_its_refusals_double() {
    let tenancy = Tenancy::new(&Given::default());
    let head = Event::Head {
        since: 44,
        height: 45,
    };
    let mut work = Work::of(head, 45);
    let mut told = Vec::new();
    for run in 0..=16 {
        let left = work.left.take().expect("it stays open while refused");
        if left.is_news() {
            told.push(run);
        }
        tenancy.leave(left, stopped());
        work = tenancy.reopened(&[]).pop().expect("the work is open");
    }
    assert_eq!(told, [0, 1, 2, 4, 8, 16]);
}

#[test]
fn windows_refused_in_any_order_are_one_window_over_all_of_them() {
    let tenancy = Tenancy::new(&Given::default());
    let head = |since, height| Event::Head { since, height };
    refused(&tenancy, head(48, 50), 50);
    refused(&tenancy, head(40, 45), 51);
    refused(&tenancy, head(45, 48), 48);
    assert_eq!(reopened(&tenancy), [unfinished(40, 50)]);
}

#[test]
fn a_follows_refused_runs_are_one_window_with_the_newest_write_of_each_key() {
    let tenancy = Tenancy::new(&Given::default());
    refused_of(&tenancy, queue(), changed(48, 50, &[("a", Some("50"))]));
    refused_of(
        &tenancy,
        queue(),
        changed(40, 45, &[("a", Some("45")), ("b", Some("45"))]),
    );
    let mut works = tenancy.reopened(&[(2, queue())]);
    let work = works.pop().expect("the follow's work is open");
    let both = unanswered(40, 50, &[("a", Some("50")), ("b", Some("45"))]);
    assert_eq!(work.event, both);
    refused_of(
        &tenancy,
        queue(),
        changed(45, 47, &[("a", Some("47")), ("b", None)]),
    );
    tenancy.leave(work.left.expect("it stays open while refused"), stopped());
    let newest = unanswered(40, 50, &[("a", Some("50")), ("b", None)]);
    assert_eq!(reopened(&tenancy), [newest]);
}

#[test]
fn a_follows_open_work_is_handed_under_the_number_the_slots_code_asks_that_follow_by_now() {
    let tenancy = Tenancy::new(&Given::default());
    let queued = [("q/1", Some("asked"))];
    refused_of(&tenancy, queue(), changed(40, 45, &queued));
    let renumbered = [(2, follow("t/")), (5, queue())];
    let of = |id| Event::Unanswered {
        id,
        since: 40,
        height: 45,
        why: stopped(),
        writes: writes(&queued),
    };
    assert_eq!(reopened_to(&tenancy, &renumbered), [of(5)]);
    refused_of(&tenancy, queue(), changed(40, 45, &queued));
    let twice = [(5, queue()), (7, queue())];
    assert_eq!(reopened_to(&tenancy, &twice), [of(5), of(7)]);
}

#[test]
fn the_open_work_of_two_follows_is_never_joined_though_two_codes_gave_them_one_number() {
    let tenancy = Tenancy::new(&Given::default());
    let (queued, terms) = ([("q/1", Some("asked"))], [("t/1", Some("terms"))]);
    refused_of(&tenancy, queue(), changed(40, 45, &queued));
    refused_of(&tenancy, follow("t/"), changed(46, 47, &terms));
    let terms = unanswered(46, 47, &terms);
    assert_eq!(reopened_to(&tenancy, &[(2, follow("t/"))]), [terms]);
    assert_eq!(reopened(&tenancy), [unanswered(40, 45, &queued)]);
}

#[test]
fn a_follows_open_work_waits_while_the_slots_code_does_not_ask_that_follow() {
    let tenancy = Tenancy::new(&Given::default());
    let queued = [("q/1", Some("asked"))];
    refused_of(&tenancy, queue(), changed(40, 45, &queued));
    assert_eq!(reopened_to(&tenancy, &[]), []);
    assert_eq!(reopened_to(&tenancy, &[(2, follow("t/"))]), []);
    assert_eq!(reopened(&tenancy), [unanswered(40, 45, &queued)]);
    assert_eq!(reopened(&tenancy), []);
}

#[test]
fn a_seeds_refused_run_leaves_every_row_the_seed_held_from_the_start_when_it_was_a_load() {
    let seeded = |after| Event::Seeded {
        id: 2,
        since: 40,
        height: 44,
        entries: vec![(b"k".to_vec(), b"v".to_vec())],
        after,
    };
    let tenancy = Tenancy::new(&Given::default());
    refused_of(&tenancy, queue(), seeded(Seeding::Load));
    assert_eq!(reopened(&tenancy), [unanswered(0, 44, &[("k", Some("v"))])]);
    refused_of(&tenancy, queue(), seeded(Seeding::Cut));
    assert_eq!(
        reopened(&tenancy),
        [unanswered(40, 44, &[("k", Some("v"))])]
    );
}

#[test]
fn a_cut_covers_no_blocks_so_its_run_leaves_nothing_open() {
    let cut = Event::Cut {
        id: 1,
        why: "gone".to_owned(),
    };
    assert_eq!(Work::followed(queue(), cut).left, None);
}

#[test]
fn what_a_slot_is_allowed_now_is_what_every_run_of_it_is_allowed() {
    let first = Given {
        powers: vec![Capability::Shell, Capability::Submit],
        targets: vec!["blobs".to_owned()],
        ..Given::default()
    };
    let tenancy = Tenancy::new(&first);
    let narrower = Given {
        powers: vec![Capability::Submit],
        ..Given::default()
    };
    tenancy.allow(&narrower);
    assert_eq!(*tenancy.given(), narrower);
}
