use std::time::Duration;

use super::*;

const GIB: u64 = 1 << 30;

fn wanting(id: u64, cores: Option<u32>) -> Wanting {
    Wanting {
        id,
        cores,
        peak: None,
    }
}

fn recorded(id: u64, peak: u64) -> Wanting {
    Wanting {
        id,
        cores: Some(1),
        peak: Some(peak),
    }
}

fn computer(held: usize) -> Computer {
    Computer {
        cores: 56,
        held,
        memory: Some(100 * GIB),
    }
}

fn admission(taken: &[u64], verdict: Verdict) -> Admission {
    Admission {
        taken: taken.to_vec(),
        verdict,
    }
}

#[test]
fn a_node_takes_queued_runs_in_order_while_the_next_ones_cores_are_free() {
    let queued = [
        wanting(1, Some(16)),
        wanting(2, Some(32)),
        wanting(3, Some(16)),
        wanting(4, Some(1)),
    ];
    assert_eq!(
        admitted(computer(0), &[], &queued),
        admission(&[1, 2], Verdict::Full),
        "the third would hold 64 of 56 cores, and the one behind it does not pass it"
    );
    assert_eq!(
        admitted(computer(8), &[], &queued),
        admission(&[1, 2], Verdict::Full)
    );
    assert_eq!(
        admitted(computer(9), &[], &queued),
        admission(&[1], Verdict::Full)
    );
    let small = [wanting(5, Some(4)), wanting(6, Some(4))];
    assert_eq!(
        admitted(computer(0), &[], &small),
        admission(&[5, 6], Verdict::Took)
    );
}

#[test]
fn a_run_that_names_no_cores_or_more_than_the_computer_has_holds_every_core() {
    let whole = [wanting(1, None), wanting(2, Some(1))];
    assert_eq!(
        admitted(computer(0), &[], &whole),
        admission(&[1], Verdict::Full)
    );
    assert_eq!(
        admitted(computer(1), &[], &whole),
        admission(&[], Verdict::Full)
    );
    let more = [wanting(3, Some(500))];
    assert_eq!(
        admitted(computer(0), &[], &more),
        admission(&[3], Verdict::Took)
    );
    assert_eq!(
        admitted(computer(1), &[], &more),
        admission(&[], Verdict::Full)
    );
}

#[test]
fn claimed_runs_not_started_yet_hold_their_cores_as_started_runs_do() {
    let queued = [wanting(1, Some(8))];
    let claimed = [wanting(9, Some(48))];
    assert_eq!(
        admitted(computer(0), &claimed, &queued),
        admission(&[1], Verdict::Took)
    );
    assert_eq!(
        admitted(computer(1), &claimed, &queued),
        admission(&[], Verdict::Full)
    );
    let whole = [wanting(9, None)];
    assert_eq!(
        admitted(computer(0), &whole, &queued),
        admission(&[], Verdict::Full)
    );
}

#[test]
fn a_requeued_run_waits_for_available_memory_to_cover_the_peak_it_was_evicted_at() {
    let tight = Computer {
        memory: Some(35 * GIB),
        ..computer(4)
    };
    let evicted = [recorded(1, 40 * GIB), wanting(2, Some(1))];
    assert_eq!(
        admitted(tight, &[], &evicted),
        admission(&[2], Verdict::Took),
        "the run behind it is taken meanwhile"
    );
    let two = [recorded(3, 20 * GIB), recorded(4, 20 * GIB)];
    assert_eq!(
        admitted(tight, &[], &two),
        admission(&[3], Verdict::Took),
        "each taken peak comes off the memory the next is weighed against"
    );
    let lone = [recorded(5, 40 * GIB)];
    assert_eq!(admitted(tight, &[], &lone), admission(&[], Verdict::Short));
    let holding_nothing = Computer {
        memory: Some(35 * GIB),
        ..computer(0)
    };
    assert_eq!(
        admitted(holding_nothing, &[], &evicted),
        admission(&[1, 2], Verdict::Took),
        "a computer that holds nothing takes it whatever its peak"
    );
}

#[test]
fn a_run_reports_the_largest_resident_it_was_sampled_at() {
    let tracked = Tracked::evictable();
    for bytes in [2 * GIB, 7 * GIB, 3 * GIB] {
        tracked.sampled(bytes);
    }
    assert_eq!(tracked.peak(), 7 * GIB);
}

#[test]
fn the_newest_evictable_run_goes_and_the_oldest_never() {
    let runs = |marks: &[(u64, bool)]| -> Vec<Evictable> {
        marks
            .iter()
            .map(|(number, evictable)| Evictable {
                number: *number,
                evictable: *evictable,
            })
            .collect()
    };
    assert_eq!(victim(&runs(&[(1, true), (2, true), (3, true)])), Some(3));
    assert_eq!(victim(&runs(&[(1, true), (2, true), (3, false)])), Some(2));
    assert_eq!(victim(&runs(&[(1, true)])), None);
    assert_eq!(victim(&runs(&[(4, true), (2, false)])), Some(4));
}

#[test]
fn a_full_stall_past_its_level_over_a_window_evicts_one_run_at_a_time() {
    let run = |number: u64, evictable: bool| Evictable { number, evictable };
    let both = [run(1, true), run(2, true)];
    let start = Instant::now();
    let at = |secs: u64, full: u64| Pressure {
        full,
        at: start + Duration::from_secs(secs),
    };
    let seen = |baseline: Pressure| Stall {
        baseline: Some(baseline),
        evicting: None,
    };
    let (stall, evicted) = Stall::default().looked(at(0, 100), &both);
    assert_eq!((stall, evicted), (seen(at(0, 100)), None));
    let (stall, evicted) = stall.looked(at(5, 4_000_100), &both);
    assert_eq!(
        (stall, evicted),
        (seen(at(0, 100)), None),
        "a window shorter than ten seconds keeps its baseline"
    );
    let (stall, evicted) = stall.looked(at(10, 6_000_100), &both);
    assert_eq!(
        (stall, evicted),
        (seen(at(10, 6_000_100)), None),
        "sixty percent is not past the level"
    );
    let (stall, evicted) = stall.looked(at(20, 6_000_101), &both);
    assert_eq!(
        (stall, evicted),
        (seen(at(20, 6_000_101)), None),
        "a microsecond's rise is no stall"
    );
    let (stall, evicted) = stall.looked(at(30, 12_000_102), &both);
    let evicting = Stall {
        baseline: Some(at(30, 12_000_102)),
        evicting: Some(2),
    };
    assert_eq!((stall, evicted), (evicting, Some(2)));
    let going = [run(1, true), run(2, false)];
    let (stall, evicted) = stall.looked(at(40, 22_000_102), &going);
    assert_eq!((stall, evicted), (evicting, None), "one at a time");
    let (stall, evicted) = stall.looked(at(50, 32_000_102), &[run(1, true)]);
    assert_eq!(
        (stall, evicted),
        (seen(at(50, 32_000_102)), None),
        "a fresh baseline once it is gone"
    );
    let (stall, evicted) = stall.looked(at(60, 42_000_102), &[run(1, true)]);
    assert_eq!(
        (stall, evicted),
        (seen(at(60, 42_000_102)), None),
        "the oldest run is never evicted"
    );
}

#[test]
fn a_full_total_reads_from_the_full_line_of_a_pressure_file_alone() {
    let text = "some avg10=0.31 avg60=0.10 avg300=0.02 total=9000\n\
                full avg10=0.00 avg60=0.00 avg300=0.00 total=578370\n";
    assert_eq!(full_total(text), Some(578370));
    assert_eq!(
        full_total("some avg10=0.00 avg60=0.00 avg300=0.00 total=1\n"),
        None
    );
}
