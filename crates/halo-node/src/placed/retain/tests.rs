use super::*;

fn head(height: u64) -> Option<Head> {
    Some(Head {
        height,
        id: [0; 32],
        time: 0,
    })
}

#[test]
fn a_halo_with_no_head_wants_no_hold() {
    assert_eq!(wanted(None, Some(37)), None);
}

#[test]
fn a_halo_with_no_read_in_flight_holds_from_its_head() {
    assert_eq!(wanted(head(40), None), Some(Wanted { at: 40, from: 40 }));
}

#[test]
fn a_halo_holds_from_the_lowest_read_in_flight_while_it_stands_at_its_head() {
    assert_eq!(
        wanted(head(40), Some(37)),
        Some(Wanted { at: 40, from: 37 })
    );
}

#[test]
fn a_read_above_the_head_holds_from_the_head() {
    assert_eq!(
        wanted(head(40), Some(44)),
        Some(Wanted { at: 40, from: 40 })
    );
}

#[test]
fn each_read_in_flight_keeps_its_height_until_the_last_one_begun_there_ends() {
    let reads = Arc::new(Reads::default());
    let first = reads.begin(44);
    let later = reads.begin(47);
    let again = reads.begin(44);
    assert_eq!(reads.lowest(), Some(44));
    drop(first);
    assert_eq!(reads.lowest(), Some(44));
    drop(again);
    assert_eq!(reads.lowest(), Some(47));
    drop(later);
    assert_eq!(reads.lowest(), None);
}

#[test]
fn a_read_carried_past_its_step_keeps_the_steps_height_until_it_ends() {
    let reads = Arc::new(Reads::default());
    let step = reads.begin(44);
    let placing = step.again();
    drop(step);
    assert_eq!(reads.lowest(), Some(44));
    drop(placing);
    assert_eq!(reads.lowest(), None);
}

#[test]
fn a_run_waiting_on_nothing_that_reads_holds_nothing_and_reads_on_from_the_newest_head() {
    let reads = Arc::new(Reads::default());
    let step = Arc::new(reads.begin(44));
    let in_flight = Arc::downgrade(&step);
    drop(step);
    assert_eq!(reads.lowest(), None);
    let resumed = reads.resumed(None, &in_flight, 90);
    assert_eq!((resumed.height(), reads.lowest()), (90, Some(90)));
}

#[test]
fn a_run_keeps_its_height_from_a_call_that_reads_to_the_step_its_answer_resumes() {
    let reads = Arc::new(Reads::default());
    let step = Arc::new(reads.begin(44));
    let in_flight = Arc::downgrade(&step);
    let query = step.clone();
    drop(step);
    assert_eq!(reads.lowest(), Some(44));
    let resumed = reads.resumed(Some(query), &in_flight, 90);
    assert_eq!((resumed.height(), reads.lowest()), (44, Some(44)));
}

#[test]
fn a_step_resumed_by_a_call_that_reads_nothing_keeps_the_height_of_one_that_still_reads() {
    let reads = Arc::new(Reads::default());
    let step = Arc::new(reads.begin(44));
    let in_flight = Arc::downgrade(&step);
    let query = step.clone();
    drop(step);
    let resumed = reads.resumed(None, &in_flight, 90);
    assert_eq!(resumed.height(), 44);
    drop(resumed);
    drop(query);
    assert_eq!(reads.lowest(), None);
}
