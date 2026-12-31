use std::collections::{BTreeMap, BTreeSet};

use abi::carrier::sessions;
use abi::session::{
    Declared, Event, Input, Log, Row, Sent, Session, Standing, Tick, Tip, again, input_statement,
    unled,
};
use abi::version::Version;
use abi::{BlobId, Root, Scheme};
use commonware_codec::Encode as _;
use commonware_cryptography::bls12381::primitives::group::{Private, Scalar};
use commonware_cryptography::bls12381::primitives::ops;
use commonware_cryptography::bls12381::primitives::variant::MinPk;
use commonware_cryptography::{Signer as _, ed25519};
use host::{ReadSet, Written};
use live_wire::Code;
use tokio::sync::watch;

use super::chain::{Handed, Telling};
use super::checker::{After, Cursor, Due, Kept, Stage, Told, first_unsigned, tells, woken};
use super::decide::{Doing, Known, Now, Step, leaders, place};
use super::leader::{Ended, Resumed, resumed, unloaded, unstepped, untracked};
use super::left;
use super::listing::{Answered, Listing, PAGE};
use crate::Error;

const PERIOD: u64 = 10;
const VERSION: u64 = Version::RoomFaults as u64;
const CODE: BlobId = BlobId::Sha256([3; 32]);
const NEXT_CODE: BlobId = BlobId::Sha256([4; 32]);

fn session(room: &str) -> Session {
    Session {
        program: "tour".into(),
        room: room.into(),
    }
}

fn row(leader: Option<&[u8]>, since: u64) -> Row {
    Row {
        declared: Declared {
            tick_micros: 1000,
            commit_every: PERIOD,
        },
        leader: leader.map(<[u8]>::to_vec),
        since,
        commits: 0,
        tip: Tip {
            next: 0,
            root: Root([0; 32]),
            present: Vec::new(),
        },
        redo: Vec::new(),
        ended: false,
    }
}

fn played(leader: &[u8], since: u64) -> Row {
    let mut row = row(Some(leader), since);
    row.tip.present = vec![5];
    row
}

fn ranked() -> Vec<Vec<u8>> {
    let mut members = vec![vec![1; 32], vec![2; 32], vec![3; 32]];
    members.sort_by_key(|key| place(&session("square"), key));
    members
}

fn at(height: u64, me: &[u8]) -> Now {
    running(height, me, CODE)
}

fn running(height: u64, me: &[u8], code: BlobId) -> Now {
    Now {
        height,
        me: me.to_vec(),
        members: ranked(),
        programs: BTreeMap::from([("tour".into(), code)]),
    }
}

fn does(known: &Known, now: &Now, doing: Doing) -> Step {
    known.step(now, &session("square"), doing)
}

#[test]
fn the_named_leader_leads_then_follows_then_stops() {
    let me = &ranked()[1];
    let mine = Known::new(row(Some(me), 5));
    assert_eq!(does(&mine, &at(6, me), Doing::Nothing), Step::Lead(CODE));
    assert_eq!(does(&mine, &at(6, me), Doing::Leading), Step::Follow(CODE));
    assert_eq!(does(&mine, &at(6, me), Doing::Leaving), Step::Leave);
    let theirs = Known::new(row(Some(&ranked()[0]), 7));
    assert_eq!(does(&theirs, &at(7, me), Doing::Leading), Step::Stop);
    let mut nowhere = at(8, me);
    nowhere.programs.clear();
    assert_eq!(does(&mine, &nowhere, Doing::Leading), Step::Stop);
}

#[test]
fn each_session_that_has_a_leader_is_named_with_it() {
    let (led, open) = (session("square"), session("field"));
    let rows = [(led.clone(), row(Some(&[2; 32]), 5)), (open, row(None, 5))];
    let named = leaders(rows.iter().map(|(session, row)| (session, row)));
    assert_eq!(named, [(led, vec![2; 32])].into());
}

#[test]
fn an_open_session_is_claimed_first_by_the_first_ranked_member_then_by_the_next() {
    let order = ranked();
    let open = Known::new(row(None, 3));
    assert_eq!(does(&open, &at(3, &order[0]), Doing::Nothing), Step::Claim);
    assert_eq!(does(&open, &at(3, &order[1]), Doing::Nothing), Step::Stay);
    let later = 3 + PERIOD;
    assert_eq!(
        does(&open, &at(later, &order[1]), Doing::Nothing),
        Step::Claim
    );
    assert_eq!(
        does(&open, &at(later, &order[2]), Doing::Nothing),
        Step::Stay
    );
    assert_eq!(does(&open, &at(100, &[9; 32]), Doing::Nothing), Step::Stay);
}

#[test]
fn a_room_someone_plays_in_is_claimed_once_its_leader_lapsed() {
    let order = ranked();
    let led = Known::new(played(&order[1], 0));
    let lapse = 2 * PERIOD;
    assert_eq!(
        does(&led, &at(lapse, &order[0]), Doing::Nothing),
        Step::Stay
    );
    assert_eq!(
        does(&led, &at(lapse + 1, &order[0]), Doing::Nothing),
        Step::Claim
    );
}

#[test]
fn a_room_nobody_plays_in_is_left_to_its_leader_until_a_player_calls_unanswered() {
    let order = ranked();
    let mut idle = Known::new(row(Some(&order[1]), 0));
    assert_eq!(does(&idle, &at(20, &order[0]), Doing::Nothing), Step::Stay);
    for height in [21, 10_000] {
        assert_eq!(
            does(&idle, &at(height, &order[0]), Doing::Nothing),
            Step::Listen
        );
    }
    idle.called = Some(10_000);
    let unanswered = 10_000 + PERIOD + 1;
    assert_eq!(
        does(&idle, &at(unanswered - 1, &order[0]), Doing::Nothing),
        Step::Stay
    );
    let mut answered = idle.clone();
    answered.takes(played(&order[1], 10_002));
    assert_eq!(
        does(&answered, &at(unanswered, &order[0]), Doing::Nothing),
        Step::Stay
    );
    assert_eq!(
        does(&idle, &at(unanswered, &order[0]), Doing::Nothing),
        Step::Claim
    );
}

#[test]
fn an_idle_room_whose_leader_is_no_member_any_more_is_claimed() {
    let me = &ranked()[0];
    let idle = Known::new(row(Some(&[9; 32]), 0));
    assert_eq!(does(&idle, &at(21, me), Doing::Nothing), Step::Claim);
}

#[test]
fn a_node_that_failed_a_rooms_code_leaves_it_until_the_room_is_opened_again() {
    let me = &ranked()[0];
    let other = &ranked()[1];
    let mut failed = Known::new(row(Some(me), 3));
    failed.stuck = Some(CODE);
    failed.takes(row(None, 4));
    assert_eq!(does(&failed, &at(10_000, me), Doing::Nothing), Step::Stay);
    let new_code = running(10_000, me, NEXT_CODE);
    assert_eq!(does(&failed, &new_code, Doing::Nothing), Step::Claim);
    failed.takes(row(Some(other), 20));
    failed.takes(row(None, 21));
    assert_eq!(does(&failed, &at(10_000, me), Doing::Nothing), Step::Stay);
    failed.takes(row(None, 30));
    assert_eq!(does(&failed, &at(10_000, me), Doing::Nothing), Step::Claim);
}

#[test]
fn a_node_the_role_refused_asks_again_only_once_the_role_wrote_the_session() {
    let me = &ranked()[0];
    let mut open = Known::new(row(None, 3));
    open.refused = true;
    assert_eq!(does(&open, &at(10_000, me), Doing::Nothing), Step::Stay);
    let declared_again = open.row.clone();
    open.takes(declared_again);
    assert_eq!(does(&open, &at(10_000, me), Doing::Nothing), Step::Claim);
}

fn told(ended: Ended) -> sessions::Act {
    left(&session("square"), CODE, ended, |_| true)
}

fn reason(ended: Ended) -> String {
    match told(ended) {
        sessions::Act::Fail { reason, code, .. } => {
            assert_eq!(code, CODE);
            reason
        }
        other => panic!("the role was told {other:?}"),
    }
}

#[test]
fn a_leader_that_cannot_go_on_says_why_and_an_interrupted_one_releases() {
    let refused = Error::Session("no session entry".into());
    assert_eq!(reason(unloaded(refused)), unled::CODE_REFUSED);
    let broken = Error::Io(std::io::ErrorKind::NotFound.into());
    assert_eq!(reason(unloaded(broken)), unled::NOT_STARTED);
    let past_a_block = Error::Session("the answer is longer than one carries".into());
    assert_eq!(reason(unstepped(past_a_block)), unled::TOO_LARGE);
    assert_eq!(reason(untracked(Code::NotGranted)), unled::NOT_GRANTED);
    assert_eq!(reason(untracked(Code::TooLarge)), unled::TOO_LARGE);
    let release = sessions::Act::Release(session("square"));
    assert_eq!(told(Ended::Interrupted("closed".into())), release);
    let failed = untracked(Code::NotGranted);
    let unspoken = left(&session("square"), CODE, failed, |_| false);
    assert_eq!(unspoken, release);
}

fn sent(key: &ed25519::PrivateKey, seq: u64) -> Sent {
    let body = vec![1];
    let statement = input_statement(&session("square"), seq, &body);
    let namespace = abi::view_sign::VIEW_SIGN.as_bytes();
    Sent {
        seq,
        body,
        scheme: Scheme::Ed25519,
        key: key.public_key().as_ref().to_vec(),
        proof: key.sign(namespace, &statement).as_ref().to_vec(),
    }
}

fn sent_by_bls(seq: u64) -> Sent {
    let private = Private::new(Scalar::from_u64(7));
    let body = vec![1];
    let statement = input_statement(&session("square"), seq, &body);
    let namespace = abi::view_sign::VIEW_SIGN.as_bytes();
    let key = ops::compute_public::<MinPk>(&private);
    let proof = ops::sign_message::<MinPk>(&private, namespace, &statement);
    Sent {
        seq,
        body,
        scheme: Scheme::Bls12381,
        key: key.encode().to_vec(),
        proof: proof.encode().to_vec(),
    }
}

#[test]
fn an_input_the_kernel_holds_signed_is_never_found_unsigned() {
    let log = |sent| Log {
        session: session("square"),
        code: CODE,
        from: 0,
        to: 9,
        snapshot: Vec::new(),
        present: vec![5],
        ticks: vec![Tick {
            tick: 1,
            inputs: vec![Input {
                account: 5,
                event: Event::Sent(sent),
            }],
            root: Root([0; 32]),
        }],
    };
    assert_eq!(first_unsigned(&log(sent_by_bls(0)), VERSION), None);
    let made_up = Sent {
        seq: 1,
        ..sent_by_bls(0)
    };
    assert_eq!(first_unsigned(&log(made_up), VERSION), Some((0, 0)));
}

#[test]
fn an_input_the_leader_made_up_is_found_by_its_place_in_the_log() {
    let key = ed25519::PrivateKey::from_seed(5);
    let input = |event| Input { account: 5, event };
    let tick = |tick, inputs| Tick {
        tick,
        inputs,
        root: Root([0; 32]),
    };
    let first = vec![input(Event::Joined), input(Event::Sent(sent(&key, 0)))];
    let second = vec![input(Event::Sent(sent(&key, 1))), input(Event::Left)];
    let mut log = Log {
        session: session("square"),
        code: CODE,
        from: 0,
        to: 9,
        snapshot: Vec::new(),
        present: Vec::new(),
        ticks: vec![tick(1, first), tick(4, second)],
    };
    assert_eq!(first_unsigned(&log, VERSION), None);
    let made_up = Sent {
        body: vec![2],
        ..sent(&key, 2)
    };
    log.ticks[1].inputs.insert(1, input(Event::Sent(made_up)));
    assert_eq!(first_unsigned(&log, VERSION), Some((1, 1)));
    log.ticks.push(tick(7, Vec::new()));
    let as_it_was = again(&log, &Standing::Voided { by: 0 });
    let ticks: Vec<u64> = as_it_was.iter().map(|(tick, _)| *tick).collect();
    assert_eq!((ticks, as_it_was[1].1.len()), (vec![1, 4, 7], 3));
    let unsigned = Standing::Unsigned {
        position: 1,
        input: 1,
    };
    let believed = again(&log, &unsigned);
    assert_eq!(
        believed,
        [
            (1, vec![input(Event::Joined)]),
            (4, vec![input(Event::Left)])
        ]
    );
}

#[test]
fn a_fault_of_this_node_passes_no_commit_and_a_restart_goes_on_from_the_last_it_passed() {
    let dir = tempfile::tempdir().expect("a folder");
    let checks = dir.path().join("checks");
    let mut cursor = Cursor::new(Kept::at(&checks, "room"));
    assert_eq!(cursor.after(&Ok(After::Next), 40), After::Next);
    let faults = [
        Error::Io(std::io::ErrorKind::BrokenPipe.into()),
        Error::Session("the sandbox refused its rules".into()),
        Error::Host(host::Error::BlobUnavailable(CODE)),
    ];
    for fault in faults {
        assert_eq!(cursor.after(&Err(fault), 50), After::Block);
    }
    assert_eq!(cursor.after(&Ok(After::Block), 50), After::Block);
    assert_eq!(cursor.at, 1);
    assert_eq!(Cursor::new(Kept::at(&checks, "room")).at, 1);
}

/// `held` is the room's commits by number and the block each landed in, as the role keeps them.
fn goes_on_at(cursor: &mut Cursor, held: &[(u64, u64)]) -> u64 {
    let from = cursor.asks_from();
    let first = held.iter().copied().find(|(index, _)| *index >= from);
    cursor.begins_anew(first);
    cursor.at
}

#[test]
fn a_checker_starts_over_in_another_room_of_the_name_however_many_commits_that_one_holds() {
    for passed in [1, 3] {
        let dir = tempfile::tempdir().expect("a folder");
        let mut cursor = Cursor::new(Kept::at(dir.path(), "room"));
        for number in 0..passed {
            cursor.after(&Ok(After::Next), 40 + number);
        }
        let restarted = || Cursor::new(Kept::at(dir.path(), "room"));
        let the_same: Vec<_> = (0..passed + 2)
            .map(|number| (number, 40 + number))
            .collect();
        assert_eq!(goes_on_at(&mut restarted(), &the_same), passed);
        let settled_since = &the_same[passed as usize..];
        assert_eq!(goes_on_at(&mut restarted(), settled_since), passed);
        for held in [0, passed, passed + 1, passed + 9] {
            let another: Vec<_> = (0..held).map(|number| (number, 90 + number)).collect();
            assert_eq!(goes_on_at(&mut restarted(), &another), 0, "{held} commits");
            assert_eq!(goes_on_at(&mut cursor, &the_same), passed);
        }
    }
}

#[test]
fn a_position_kept_without_its_block_is_none() {
    let dir = tempfile::tempdir().expect("a folder");
    std::fs::write(dir.path().join("room.next"), 7u64.to_le_bytes()).expect("a file");
    assert_eq!(Cursor::new(Kept::at(dir.path(), "room")).at, 0);
}

#[tokio::test]
async fn a_checker_that_waits_looks_again_at_the_next_block_even_in_an_ended_room() {
    let open = Due {
        commits: 1,
        period: PERIOD,
        ended: false,
    };
    let ended = Due {
        ended: true,
        ..open.clone()
    };
    let (told, mut due) = watch::channel(open.clone());
    let (tips, mut blocks) = watch::channel(7);
    for room in [&open, &ended] {
        tips.send_replace(8);
        assert!(woken(After::Block, room, &mut due, &mut blocks).await);
    }
    assert!(!woken(After::Next, &ended, &mut due, &mut blocks).await);
    told.send_replace(ended);
    assert!(woken(After::Next, &open, &mut due, &mut blocks).await);
    drop(told);
    assert!(!woken(After::Block, &open, &mut due, &mut blocks).await);
}

#[test]
fn the_role_is_told_again_after_a_period_and_no_more_after_two_refusals_in_a_row() {
    let mut telling = Telling::of(sessions::Act::Release(session("square")));
    let refused = || Handed::Refused("no".into());
    assert!(telling.due(5, PERIOD));
    assert_eq!(telling.heard(Handed::Taken, 5), None);
    assert!(!telling.due(5 + PERIOD - 1, PERIOD));
    assert!(telling.due(5 + PERIOD, PERIOD));
    assert_eq!(telling.heard(Handed::Unsent, 15), None);
    assert!(telling.due(16, PERIOD));
    assert_eq!(telling.heard(refused(), 16), None);
    assert!(telling.due(17, PERIOD));
    assert_eq!(telling.heard(Handed::Taken, 17), None);
    assert_eq!(telling.heard(refused(), 27), None);
    assert_eq!(telling.heard(refused(), 28), Some("no".into()));
}

#[test]
fn a_validator_tells_what_it_checked_once_for_as_many_commits_as_validators() {
    assert!(tells(1, 0, 1));
    assert!(!tells(1, 1, 1));
    let told: Vec<u64> = (0..=20)
        .scan(0, |told, next| {
            let due = tells(next, *told, 7);
            *told = if due { next } else { *told };
            Some(due.then_some(next))
        })
        .flatten()
        .collect();
    assert_eq!(told, [7, 14]);
}

#[test]
fn a_room_goes_on_from_the_last_commit_made_again_or_from_the_start_of_the_first_voided() {
    let voided = Standing::Voided { by: 2 };
    assert_eq!(resumed(4, &voided, &[2, 3, 4]), Resumed::StartOf(2));
    assert_eq!(resumed(5, &Standing::Standing, &[3, 4]), Resumed::EndOf(5));
    let forged = Standing::Forged {
        position: 0,
        replayed: Root([9; 32]),
    };
    assert_eq!(resumed(5, &forged, &[5, 3, 4]), Resumed::StartOf(5));
    assert_eq!(resumed(7, &Standing::Standing, &[]), Resumed::EndOf(7));
}

#[test]
fn a_role_that_takes_no_word_of_why_a_room_failed_is_told_it_is_released() {
    let release = sessions::Act::Release(session("square"));
    let fail = told(untracked(Code::NotGranted));
    let mut telling = Telling::of(fail.clone()).failing_that(release.clone());
    let refused = || Handed::Refused("no such op".into());
    assert_eq!(telling.heard(refused(), 5), None);
    assert_eq!(telling.act, fail);
    assert_eq!(telling.heard(refused(), 6), None);
    assert_eq!(telling.act, release);
    assert!(telling.due(7, PERIOD));
}

#[test]
fn a_commit_is_replayed_still_where_the_role_takes_no_word_of_an_unsigned_input() {
    assert_eq!(Stage::Replay.after(Told::Refused), None);
    assert_eq!(Stage::Over.after(Told::Refused), Some(After::Next));
    assert_eq!(Stage::Replay.after(Told::Settled), Some(After::Next));
    assert_eq!(Stage::Replay.after(Told::Waits), Some(After::Block));
}

fn answered(at: u64, from: &str, rows: Vec<(Session, Row)>) -> Answered {
    let mut reads = ReadSet::default();
    reads.point("sessions", from.as_bytes());
    Answered { at, reads, rows }
}

fn wrote(key: &str) -> Written {
    let keys = BTreeSet::from([key.as_bytes().to_vec()]);
    Written::from([("sessions".to_owned(), keys)])
}

#[test]
fn a_role_filled_by_another_name_or_program_moves_only_the_rooms_it_answers_otherwise() {
    let mut listing = Listing::new();
    listing.wrote(5, &wrote("elsewhere"));
    let quay = (session("quay"), row(Some(&[1; 32]), 1));
    let square = (session("square"), row(Some(&[1; 32]), 1));
    let both = vec![quay.clone(), square.clone()];
    listing.takes(None, answered(5, "rooms", both.clone()));
    listing.forget();
    assert_eq!(listing.unread(), Some(None));
    assert!(listing.takes(None, answered(6, "renamed", both)).is_empty());
    listing.forget();
    let (gone, was) = square;
    let ended = Row { ended: true, ..was };
    assert_eq!(
        listing.takes(None, answered(7, "another", vec![quay])),
        [(gone, ended)]
    );
}

#[test]
fn the_list_is_read_again_only_once_a_block_wrote_what_it_was_answered_from() {
    let mut listing = Listing::new();
    listing.wrote(5, &wrote("elsewhere"));
    assert_eq!(listing.unread(), Some(None));
    let quay = (session("quay"), row(None, 1));
    let square = (session("square"), row(None, 1));
    let both = vec![quay.clone(), square];
    assert_eq!(
        listing.takes(None, answered(5, "rooms", both.clone())),
        both
    );
    listing.wrote(6, &wrote("elsewhere"));
    assert_eq!(listing.unread(), None);
    listing.wrote(7, &wrote("rooms"));
    assert_eq!(listing.unread(), Some(None));
    let claimed = (session("square"), row(Some(&[1; 32]), 7));
    let now = vec![quay, claimed.clone()];
    assert_eq!(
        listing.takes(None, answered(7, "rooms", now.clone())),
        [claimed]
    );
    let a_height_was_missed = 9;
    listing.wrote(a_height_was_missed, &wrote("elsewhere"));
    assert_eq!(listing.unread(), Some(None));
    assert!(listing.takes(None, answered(12, "rooms", now)).is_empty());
    listing.wrote(10, &wrote("rooms"));
    assert_eq!(listing.unread(), None);
}

fn read_what_is_unread(
    listing: &mut Listing,
    at: u64,
    rooms: &BTreeMap<Session, Row>,
) -> (usize, Vec<(Session, Row)>) {
    let mut pages = 0;
    let mut changed = Vec::new();
    while let Some(after) = listing.unread() {
        let rows = rooms
            .iter()
            .filter(|(session, _)| Some(*session) > after.as_ref())
            .take(PAGE as usize)
            .map(|(session, row)| (session.clone(), row.clone()))
            .collect();
        let from = after
            .as_ref()
            .map_or(String::new(), |after| after.room.clone());
        pages += 1;
        changed.extend(listing.takes(after, answered(at, &from, rows)));
    }
    (pages, changed)
}

#[test]
fn one_room_that_comes_or_goes_in_a_long_list_costs_no_other_page_a_read() {
    let mut rooms: BTreeMap<Session, Row> = (0..2 * PAGE + 2)
        .map(|room| (session(&format!("{room:04}")), row(None, 1)))
        .collect();
    let mut listing = Listing::new();
    listing.wrote(1, &wrote(""));
    let (pages, changed) = read_what_is_unread(&mut listing, 1, &rooms);
    assert_eq!((pages, changed.len()), (3, rooms.len()));
    let new = (session("0000-b"), row(None, 2));
    rooms.insert(new.0.clone(), new.1.clone());
    listing.wrote(2, &wrote(""));
    let its_page_and_what_it_pushed_out = 2;
    assert_eq!(
        read_what_is_unread(&mut listing, 2, &rooms),
        (its_page_and_what_it_pushed_out, vec![new])
    );
    let gone = session("0100");
    let mut ended = rooms.remove(&gone).expect("a room of the list");
    ended.ended = true;
    listing.wrote(3, &wrote("0063"));
    assert_eq!(
        read_what_is_unread(&mut listing, 3, &rooms),
        (1, vec![(gone, ended)])
    );
}
