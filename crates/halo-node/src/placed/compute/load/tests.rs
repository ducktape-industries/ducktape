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

fn computer(runs: usize) -> Computer {
    Computer { runs }
}

fn admission(taken: &[u64], verdict: Verdict) -> Admission {
    Admission {
        taken: taken.to_vec(),
        verdict,
    }
}

#[test]
fn a_node_holding_no_run_takes_the_queues_first_alone() {
    let queued: Vec<Wanting> = (1..=3).map(|id| wanting(id, None)).collect();
    assert_eq!(
        admitted(computer(0), &[], &queued),
        admission(&[1], Verdict::Took)
    );
}

#[test]
fn a_node_holding_a_run_takes_none() {
    let queued = [wanting(1, None)];
    assert_eq!(
        admitted(computer(1), &[], &queued),
        admission(&[], Verdict::Holding)
    );
    let claimed = [wanting(9, None)];
    assert_eq!(
        admitted(computer(0), &claimed, &queued),
        admission(&[], Verdict::Holding),
        "a claimed run not started yet is held"
    );
}

#[test]
fn the_cores_and_peak_a_run_names_are_not_read() {
    let named = [recorded(1, 1000 * GIB), wanting(2, Some(500))];
    assert_eq!(
        admitted(computer(0), &[], &named),
        admission(&[1], Verdict::Took)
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

#[cfg(target_os = "macos")]
#[test]
fn a_mac_reads_the_resident_memory_of_a_process_group() {
    let group = unsafe { libc::getpgrp() };
    let bytes = tree_resident(u32::try_from(group).unwrap()).unwrap();
    assert!(bytes > 0);
}
