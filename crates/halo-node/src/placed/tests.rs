// How a halo reads its own row each time it moves (owned, it is held; asked of its owner, it waits
// for the claim; gone, it was taken off; else it asks), keeps the newest head it heard to sign at, and
// that a replaced placement starts as a fresh one does and one that did not load is read again.
use abi::role::halo::{FollowAsk, Heads, Seeding};

use super::*;

fn node(owner: Option<AccountNumber>, asks: Option<AccountNumber>) -> Listed {
    Listed { owner, asks }
}

#[test]
fn a_node_its_owner_claimed_is_held() {
    for was in [
        Registration::Unasked,
        Registration::Asked,
        Registration::Held,
    ] {
        let claimed = registration(was, Some(&node(Some(7), None)), 7);
        assert_eq!(claimed, Registration::Held);
        let asking = registration(was, Some(&node(Some(7), Some(7))), 7);
        assert_eq!(asking, Registration::Held);
    }
}

#[test]
fn a_node_that_asks_its_owner_waits_for_the_claim() {
    let asks = |node| registration(Registration::Unasked, Some(&node), 7);
    assert_eq!(asks(node(None, Some(7))), Registration::Asked);
    assert_eq!(asks(node(Some(8), Some(7))), Registration::Asked);
}

#[test]
fn an_unlisted_node_or_one_asking_another_asks_again() {
    let read = |row: Option<Listed>| registration(Registration::Unasked, row.as_ref(), 7);
    assert_eq!(read(None), Registration::Unasked);
    assert_eq!(read(Some(node(None, Some(8)))), Registration::Unasked);
    assert_eq!(read(Some(node(Some(8), None))), Registration::Unasked);
}

#[test]
fn a_node_whose_row_goes_was_taken_off_and_does_not_list_itself_again() {
    for was in [
        Registration::Asked,
        Registration::Held,
        Registration::TakenOff,
    ] {
        assert_eq!(registration(was, None, 7), Registration::TakenOff);
    }
    let back = registration(Registration::TakenOff, Some(&node(Some(7), None)), 7);
    assert_eq!(back, Registration::Held);
}

#[test]
fn a_member_behind_the_block_a_halo_was_listed_at_cannot_say_it_was_taken_off() {
    assert!(as_far_as(40, 39).unwrap_err().contains("before block 40"));
    assert_eq!(as_far_as(40, 40), Ok(()));
    assert_eq!(as_far_as(40, 41), Ok(()));
}

#[test]
fn an_unclaimed_halo_reads_its_own_row_at_each_head_only_while_no_follow_tells_of_it() {
    let read_again = |now, followed| own_row(now, followed) == Reconciled::Owed;
    assert!(read_again(Registration::Asked, false));
    assert!(!read_again(Registration::Asked, true));
    for followed in [false, true] {
        assert!(read_again(Registration::Unasked, followed));
        assert!(!read_again(Registration::Held, followed));
        assert!(!read_again(Registration::TakenOff, followed));
    }
}

#[test]
fn a_refused_invite_ends_the_halo_for_good_and_a_refusal_of_the_moment_does_not() {
    use abi::reason::{ANCHOR, INVALID_INPUT, NOT_FOUND, UNAUTHORIZED, WRONG_STATE};
    let said = |reason| abi::Refusal::new(reason, "said by the network");
    for refused_by_a_block_or_by_the_node in [Unlanded::Refused, Unlanded::Unpooled] {
        let ends = |reason| ends_the_invite(&refused_by_a_block_or_by_the_node(said(reason)));
        assert_eq!(ends(NOT_FOUND).as_deref(), Some(crate::reach::SPENT));
        assert_eq!(ends(UNAUTHORIZED).as_deref(), Some(GONE));
        for reason in [WRONG_STATE, INVALID_INPUT] {
            assert_eq!(ends(reason).as_deref(), Some("said by the network"));
        }
        assert_eq!(ends(ANCHOR), None);
    }
    for reason in [NOT_FOUND, WRONG_STATE, INVALID_INPUT] {
        assert_eq!(ends_the_invite(&Unlanded::Unknown(said(reason))), None);
    }
}

#[test]
fn a_register_refused_because_the_key_may_not_act_is_not_asked_again() {
    let said = |reason| abi::Refusal::new(reason, "account 7 is suspended");
    let refused = |reason| Unlanded::Unpooled(said(reason)).key_stopped();
    assert!(refused(abi::reason::UNAUTHORIZED));
    assert!(!refused(abi::reason::ANCHOR));
    assert!(!refused(abi::reason::WRONG_STATE));
}

#[test]
fn a_halo_told_no_roles_yet_reads_no_placement_and_goes_on_without_waiting_for_them() {
    let halo = abi::role::HALO;
    assert!(bound_in(None, halo).is_err());
    let told = abi::Roles::declared([(halo, "halo")]).unwrap();
    assert_eq!(bound_in(Some(&told), halo), Ok("halo".to_owned()));
    assert!(bound_in(Some(&told), abi::role::PROGRAMS).is_err());
}

fn placed(id: PlacementId, program: &str, code: &[u8]) -> Placement {
    let framed = blob::frame("program", code).unwrap();
    Placement {
        id,
        node: vec![1],
        program: program.to_owned(),
        code: blob::id_of(abi::HashKind::Sha256, &framed).unwrap(),
        grants: Vec::new(),
        folder: None,
        by: 7,
        since: id,
    }
}

#[test]
fn a_slots_commands_are_told_of_what_moves_in_its_own_folder_until_it_is_listed_no_more() {
    let home = Path::new("/home/ada/halo");
    let told = |known: &mut BTreeSet<PathBuf>, programs: &[&str], proven| {
        let slotted = |program: &&str| Slotted {
            placement: placed(1, program, b"code"),
            needs: Vec::new(),
            given: Given::default(),
            earlier: Vec::new(),
        };
        let listed = programs
            .iter()
            .map(|program| ((*program).to_owned(), slotted(program)));
        let slots = judged(home, &listed.collect()).unwrap();
        listed_since(known, &slots, proven)
    };
    let acp = folder(home, "ducktape-industries/acp", None).unwrap();
    let workspace = folder(home, "workspace", None).unwrap();
    let mut known = BTreeSet::new();
    assert!(told(
        &mut known,
        &["ducktape-industries/acp"],
        Reconciled::Current
    ));
    assert_eq!(known, BTreeSet::from([acp.clone()]));
    assert!(!told(
        &mut known,
        &["ducktape-industries/acp"],
        Reconciled::Current
    ));
    assert!(told(&mut known, &["workspace"], Reconciled::Owed));
    assert_eq!(known, BTreeSet::from([acp, workspace.clone()]));
    assert!(told(&mut known, &["workspace"], Reconciled::Current));
    assert_eq!(known, BTreeSet::from([workspace]));
}

fn heads(height: u64, since: u64) -> Vec<Event> {
    vec![Event::Head { height, since }]
}

fn events(handing: &Handing, tenancy: &Tenancy, height: u64) -> Vec<Event> {
    let works = handing.hand(tenancy, &[], Heads::Each, height);
    works.into_iter().map(|work| work.event).collect()
}

#[test]
fn a_replacement_is_placed_afresh_from_its_load_and_the_running_one_is_left_alone() {
    let old = placed(3, "model", b"old");
    let new = placed(4, "model", b"new");
    assert!(taking_over(Some(&old), &old, 45, 45).is_none());
    let (swapped, first) = taking_over(Some(&old), &new, 45, 45).unwrap();
    assert_eq!(first, Event::Placed { id: 4 });
    let tenancy = Tenancy::new(&Given::default());
    assert_eq!(events(&swapped, &tenancy, 46), heads(46, 45));
    let (fresh, first) = taking_over(None, &new, 47, 2).unwrap();
    assert_eq!(first, Event::Placed { id: 4 });
    assert_eq!(events(&fresh, &tenancy, 48), heads(48, 47));
}

#[test]
fn what_a_slot_was_assigned_while_it_waited_for_its_first_load_here_is_new_to_it() {
    let egress = placed(1, "ducktape-industries/egress", b"code");
    let assigned = FollowAsk {
        id: 0,
        program: egress.program.clone(),
        prefixes: vec![b"a/".to_vec()],
    };
    let left_until = |earlier: &EarlierLoads, loaded| {
        let names = ["ducktape-industries/egress", "egress"].into_iter();
        let left_until = earlier.left_until(names, loaded);
        let (handing, _) = taking_over(None, &egress, loaded, left_until).unwrap();
        let window = handing.window(&assigned);
        assert_eq!(window.after, Seeding::Load);
        window.since
    };

    let mut running = EarlierLoads::default();
    running.heard(2);
    running.heard(14);
    assert_eq!(left_until(&running, 15), 2);
    running.ended("model", 20);
    assert_eq!(left_until(&running, 22), 2);
    running.ended("egress", 20);
    assert_eq!(left_until(&running, 22), 20);

    let mut started_again = EarlierLoads::default();
    started_again.heard(30);
    assert_eq!(left_until(&started_again, 30), 30);
}

#[test]
fn a_halo_reports_its_version_before_placing_and_explains_missing_grants_afterwards() {
    use AfterDescription::{Lacks, Placements, Runs};

    let recorded = Description::of(&Ok(()));
    let steps = after_description(true, Reconciled::Owed, recorded);
    assert!(steps.eq([Runs, Placements, Lacks]));
    let unchanged = after_description(false, Reconciled::Owed, Description::Recorded);
    assert!(unchanged.eq([Placements, Lacks]));
    let placed = after_description(false, Reconciled::Current, Description::Recorded);
    assert!(placed.eq([Lacks]));
}

#[test]
fn a_refused_or_missing_description_keeps_no_slot_waiting_and_sends_no_reasons() {
    use AfterDescription::{Placements, Runs};

    let refusal = Refusal::new(reason::UNAUTHORIZED, "no owner");
    let refused = Description::of(&Err(Unlanded::Refused(refusal)));
    let steps = after_description(true, Reconciled::Owed, refused);
    assert!(steps.eq([Runs, Placements]));
    let unlisted = after_description(false, Reconciled::Owed, Description::Untold);
    assert!(unlisted.eq([Placements]));
    let mut current = after_description(false, Reconciled::Current, Description::Untold);
    assert!(current.next().is_none());
}

#[test]
fn a_placement_that_did_not_load_is_read_again_on_the_next_head() {
    assert!(settled(Reconciled::Current, false) == Reconciled::Current);
    assert!(settled(Reconciled::Current, true) == Reconciled::Owed);
    assert!(settled(Reconciled::Owed, false) == Reconciled::Owed);
    assert!(settled(Reconciled::Owed, true) == Reconciled::Owed);
}

fn head(height: u64) -> Head {
    Head {
        height,
        id: [u8::try_from(height % 256).unwrap(); 32],
        time: height,
    }
}

type Feed = futures::channel::mpsc::UnboundedReceiver<node_client::Result<Head>>;
type Subscribed = futures::future::Ready<node_client::Result<Feed>>;
type Asked = std::sync::Arc<std::sync::Mutex<Vec<tokio::time::Instant>>>;

fn subscriptions(feeds: Vec<node_client::Result<Feed>>) -> (impl Fn() -> Subscribed, Asked) {
    let feeds = std::sync::Mutex::new(std::collections::VecDeque::from(feeds));
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let at = asked.clone();
    let subscribe = move || {
        at.lock().unwrap().push(tokio::time::Instant::now());
        let next = feeds.lock().unwrap().pop_front();
        futures::future::ready(next.unwrap_or_else(|| Ok(futures::channel::mpsc::unbounded().1)))
    };
    (subscribe, asked)
}

#[tokio::test(start_paused = true)]
async fn the_newest_head_is_the_last_heard_however_far_its_reader_lags() {
    let (newest, mut read) = watch::channel(None);
    let (feed, heads) = futures::channel::mpsc::unbounded();
    for height in 1..=300 {
        feed.unbounded_send(Ok(head(height))).unwrap();
    }
    let (subscribe, _) = subscriptions(vec![Ok(heads)]);
    let (rejoined, _) = watch::channel(0);
    let (_moving, mut way_moves) = watch::channel(0);
    tokio::select! {
        _ = follow(subscribe, &newest, &rejoined, &mut way_moves) => unreachable!("following never ends"),
        held = read.wait_for(|held| *held == Some(head(300))) => { held.unwrap(); }
    }
    drop(feed);
}

#[tokio::test(start_paused = true)]
async fn a_broken_head_stream_is_subscribed_again_at_once_and_its_heads_keep_coming() {
    let (newest, mut read) = watch::channel(None);
    let (first, first_heads) = futures::channel::mpsc::unbounded();
    let (second, second_heads) = futures::channel::mpsc::unbounded();
    first.unbounded_send(Ok(head(7))).unwrap();
    first
        .unbounded_send(Err(node_client::Error::Closed))
        .unwrap();
    second.unbounded_send(Ok(head(8))).unwrap();
    let (subscribe, asked) = subscriptions(vec![Ok(first_heads), Ok(second_heads)]);
    let (rejoined, _) = watch::channel(0);
    let (_moving, mut way_moves) = watch::channel(0);
    tokio::select! {
        _ = follow(subscribe, &newest, &rejoined, &mut way_moves) => unreachable!("following never ends"),
        held = read.wait_for(|held| *held == Some(head(8))) => { held.unwrap(); }
    }
    assert_eq!(
        *rejoined.borrow(),
        2,
        "each stream that hears a head counts once"
    );
    assert_eq!(asked.lock().unwrap().len(), 2);
    drop((first, second));
}

#[tokio::test]
async fn a_subscription_that_hears_nothing_is_asked_again_only_once_the_way_moves() {
    let (newest, read) = watch::channel(None);
    let (feed, heads) = futures::channel::mpsc::unbounded();
    feed.unbounded_send(Ok(head(1))).unwrap();
    let (subscribe, asked) = subscriptions(vec![
        Err(node_client::Error::Closed),
        Err(node_client::Error::Closed),
        Ok(heads),
    ]);
    let asks = || asked.lock().unwrap().len();
    let (rejoined, _) = watch::channel(0);
    let (moving, mut way_moves) = watch::channel(0);
    let following = follow(subscribe, &newest, &rejoined, &mut way_moves);
    futures::pin_mut!(following);
    assert!(futures::poll!(following.as_mut()).is_pending());
    assert!(futures::poll!(following.as_mut()).is_pending());
    assert_eq!(asks(), 1);
    moving.send_modify(|moves| *moves += 1);
    assert!(futures::poll!(following.as_mut()).is_pending());
    assert_eq!(asks(), 2);
    moving.send_modify(|moves| *moves += 1);
    assert!(futures::poll!(following.as_mut()).is_pending());
    assert_eq!(asks(), 3);
    assert_eq!(*read.borrow(), Some(head(1)));
    drop(feed);
}

#[tokio::test(start_paused = true)]
async fn a_wake_carries_the_head_and_holding_it_lets_the_next_head_land() {
    let (newest, mut read) = watch::channel(None);
    let mut watching = newest.subscribe();
    let (_moved, mut placements) = mpsc::unbounded_channel();
    let (feed, heads) = futures::channel::mpsc::unbounded();
    feed.unbounded_send(Ok(head(1))).unwrap();
    let (subscribe, _) = subscriptions(vec![Ok(heads)]);
    let handled = async {
        let first = woke(&mut read, &mut placements).await;
        feed.unbounded_send(Ok(head(2))).unwrap();
        let second = watching.wait_for(|held| *held == Some(head(2))).await;
        (first, second.map(|held| *held))
    };
    let (rejoined, _) = watch::channel(0);
    let (_moving, mut way_moves) = watch::channel(0);
    tokio::select! {
        _ = follow(subscribe, &newest, &rejoined, &mut way_moves) => unreachable!("following never ends"),
        (first, second) = handled => {
            assert!(matches!(first, Woke::Head(Some(held)) if held == head(1)));
            assert_eq!(second.unwrap(), Some(head(2)));
        }
    }
    drop(feed);
}

#[test]
fn the_service_does_not_carry_the_placement_loop_inline() {
    fn run_size<F>(_: fn(Host) -> F) -> usize {
        size_of::<F>()
    }

    assert!(size_of_val(&hosted(None)) < run_size(Host::run));
}

#[tokio::test]
async fn a_head_is_handed_to_what_runs_while_a_read_of_the_placements_is_unanswered() {
    let (newest, mut heads) = watch::channel(None);
    let (asked, mut asks) = mpsc::unbounded_channel();
    let (handed, mut hands) = mpsc::unbounded_channel();
    let unanswered = async {
        asked.send(()).unwrap();
        std::future::pending::<Result<()>>().await
    };
    let tracking = tracked(unanswered, &mut heads, |head: Head| {
        handed.send(head.height).unwrap();
    });
    let told = async {
        asks.recv().await.unwrap();
        newest.send_replace(Some(head(1)));
        assert_eq!(hands.recv().await, Some(1));
        newest.send_replace(Some(head(2)));
        assert_eq!(hands.recv().await, Some(2));
    };
    tokio::select! {
        _ = tracking => unreachable!("tracking ends only once its heads do"),
        () = told => {}
    }
}

#[test]
fn a_code_that_cannot_run_is_told_once_for_each_slot_that_holds_it() {
    let code = placed(3, "compute", b"new").code;
    let mut unrunnable = Unrunnable {
        code,
        why: "it asks a call this halo does not have".to_owned(),
        answered: None,
    };
    let act = |id| carrier::halo::Act::Unrunnable {
        id,
        code,
        why: "it asks a call this halo does not have".to_owned(),
    };
    assert_eq!(unrunnable.owed(3, code), Some(act(3)));
    unrunnable.answered = Some(Answered::Heard(3));
    assert_eq!(unrunnable.owed(3, code), None);
    unrunnable.moved();
    assert_eq!(unrunnable.owed(3, code), None);
    assert_eq!(unrunnable.owed(4, code), Some(act(4)));
    let changed = placed(4, "compute", b"newer").code;
    assert_eq!(unrunnable.owed(4, changed), None);
}

#[test]
fn a_refused_unrunnable_is_told_again_only_once_something_moved() {
    let code = placed(3, "compute", b"new").code;
    let mut unrunnable = Unrunnable {
        code,
        why: "it asks a call this halo does not have".to_owned(),
        answered: Some(Answered::Refused(3)),
    };
    assert_eq!(unrunnable.owed(3, code), None);
    unrunnable.moved();
    assert!(unrunnable.owed(3, code).is_some());
}

#[test]
fn what_was_told_of_a_programs_code_is_forgotten_once_that_programs_code_is_written_again() {
    let code = placed(3, "compute", b"new").code;
    let told = || Unrunnable {
        code,
        why: "it asks a call this halo does not have".to_owned(),
        answered: Some(Answered::Heard(3)),
    };
    let mut unrunnable = BTreeMap::from([
        ("compute".to_owned(), told()),
        ("model".to_owned(), told()),
        ("rank".to_owned(), told()),
    ]);
    let mut after = |moved: Moved| -> Vec<String> {
        forget_rewritten(&mut unrunnable, &moved);
        unrunnable.keys().cloned().collect()
    };
    assert_eq!(after(Moved::Placements(7)), ["compute", "model", "rank"]);
    let written = Moved::Codes(vec!["compute".to_owned()]);
    assert_eq!(after(written), ["model", "rank"]);
    assert!(after(Moved::EveryCode).is_empty());
}
