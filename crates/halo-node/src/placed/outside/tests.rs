use connections::{Left, Sizes};
use futures::FutureExt as _;

use super::super::run::Admitted;
use super::*;

pub(crate) const MEGABYTE: u64 = 1 << 20;

pub(crate) fn always_with_left(bytes: u64) -> Arc<Connections> {
    let sizes = Sizes {
        idle: 0,
        largest: MEGABYTE,
    };
    Connections::measured(sizes, move || Left {
        bytes: Some(bytes),
        files: None,
    })
}

fn asking(computer: &Arc<Connections>, program: &str, bytes: u64) -> Outside {
    let outside = Outside::new(computer.clone(), program);
    outside.asks();
    outside.holds(bytes);
    outside
}

fn calls<const N: usize>(targets: [&str; N]) -> VecDeque<Awaited> {
    let says = vec![0; MEGABYTE as usize];
    let call = |target: &str| (0, Admitted::for_test(target, says.clone()));
    targets.map(call).into()
}

async fn stands(outside: &Outside) -> Result<(), String> {
    outside.ended_for_room(std::future::pending()).await
}

#[test]
fn the_program_that_holds_the_most_loses_the_run_that_heard_nothing_for_longest() {
    let computer = always_with_left(20 * MEGABYTE);
    let model = asking(&computer, "model", 7 * MEGABYTE);
    let silent = asking(&computer, "egress", 4 * MEGABYTE);
    let answered = asking(&computer, "egress", 4 * MEGABYTE);
    let first = asking(&computer, "egress", MEGABYTE);
    first.asks();
    let runs = [&model, &silent, &answered, &first];
    let ended = || runs.map(|run| stands(run).now_or_never());
    assert_eq!(ended(), [None, None, None, None]);
    answered.holds(9 * MEGABYTE);
    let no_room = Some(Err(NO_ROOM.to_owned()));
    assert_eq!(ended(), [None, no_room, None, None]);
    assert_eq!(computer.held().0, 17 * MEGABYTE);
}

#[test]
fn a_run_that_asked_no_server_and_no_lane_is_neither_counted_nor_ended() {
    let computer = always_with_left(MEGABYTE);
    let outside = Outside::new(computer.clone(), "compute");
    outside.holds(100 * MEGABYTE);
    let sent = outside.sends(&calls(["process", SUBMIT]));
    assert!(sent.iter().all(Option::is_none));
    assert_eq!(stands(&outside).now_or_never(), None);
    assert_eq!(computer.held().0, 0);
}

#[test]
fn what_a_run_held_already_counts_from_its_first_ask_until_it_ended() {
    let computer = always_with_left(10 * MEGABYTE);
    let outside = Outside::new(computer.clone(), "egress");
    outside.holds(3 * MEGABYTE);
    outside.asks();
    outside.asks();
    assert_eq!(computer.held().0, 3 * MEGABYTE);
    let ended = outside.ended_for_room(std::future::ready(Ok(())));
    assert_eq!(ended.now_or_never(), Some(Ok(())));
    drop(outside);
    assert_eq!(computer.held().0, 0);
}

#[test]
fn a_run_counts_by_whichever_way_it_first_asks_a_server_or_a_lane() {
    for target in [HTTP, HTTP_OPEN, HTTP_WHILE, LANE] {
        let computer = always_with_left(100 * MEGABYTE);
        let outside = Outside::new(computer.clone(), "egress");
        let _sending = outside.sends(&calls([target]));
        assert_eq!(computer.held().0, 2 * MEGABYTE, "{target}");
    }
}

#[test]
fn what_a_run_sends_counts_from_its_first_ask_outside_until_it_is_sent() {
    let computer = always_with_left(100 * MEGABYTE);
    let outside = Outside::new(computer.clone(), "egress");
    let sending = outside.sends(&calls([SUBMIT, HTTP_OPEN, HTTP]));
    assert_eq!(computer.held().0, (4 + 2 + 2) * MEGABYTE);
    let [submit, open, whole] = <[_; 3]>::try_from(sending).ok().unwrap();
    drop(open);
    assert_eq!(computer.held().0, (4 + 2) * MEGABYTE);
    drop((submit, whole));
    assert_eq!(computer.held().0, 0);
}

#[test]
fn what_strangers_send_over_a_door_ends_its_own_programs_runs_and_no_others() {
    let computer = always_with_left(20 * MEGABYTE);
    let model = asking(&computer, "model", 7 * MEGABYTE);
    let strangers = [(); 3].map(|()| {
        let run = Outside::new(computer.clone(), "email");
        run.sends(&[(0, Admitted::for_test(LANE, Vec::new()))].into());
        run
    });
    for bytes in 1..=100 {
        strangers.iter().for_each(|run| run.holds(bytes * MEGABYTE));
    }
    assert_eq!(stands(&model).now_or_never(), None);
    let ended = strangers.map(|run| stands(&run).now_or_never());
    assert!(ended.contains(&Some(Err(NO_ROOM.to_owned()))), "{ended:?}");
}
