use std::time::Duration;

use super::*;

const GIB: u64 = 1 << 30;
const EVERY_CORE: u64 = 64;

fn queued(ids: &[u64]) -> Vec<Candidate> {
    ids.iter()
        .map(|id| Candidate {
            id: *id,
            peak: None,
        })
        .collect()
}

fn free(cores: u64, memory: u64) -> Free {
    Free {
        idle_cores: Some(cores),
        memory: Some(memory),
        memory_stalled: false,
        disk: Some(1000 * GIB),
    }
}

fn running(runs: u64, measured: u64, starting: u64) -> Running {
    let busy = std::iter::repeat_n(EVERY_CORE, runs as usize)
        .chain(std::iter::repeat_n(0, starting as usize))
        .collect();
    Running {
        runs,
        measured,
        starting,
        busy,
    }
}

#[test]
fn a_cold_node_with_a_deep_queue_takes_one_run_and_then_as_many_as_it_runs_measured() {
    let deep = queued(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    let cold = admitted(
        &free(64, 100 * GIB),
        Largest::default(),
        running(0, 0, 0),
        &[],
        &deep,
    );
    assert_eq!(cold, [1]);
    let one_starting = admitted(
        &free(64, 100 * GIB),
        Largest::default(),
        running(0, 0, 1),
        &[],
        &deep,
    );
    assert!(
        one_starting.is_empty(),
        "a run still starting holds the ramp"
    );
    let warm = Largest {
        peak: GIB,
        tree: GIB,
        cores: 0,
    };
    let four = admitted(&free(64, 100 * GIB), warm, running(4, 4, 0), &[], &deep);
    assert_eq!(four, [1, 2, 3, 4]);
}

#[test]
fn idle_cores_less_the_runs_not_started_bound_what_it_takes() {
    let deep = queued(&[1, 2, 3, 4, 5, 6, 7, 8]);
    let unstarted = queued(&[90, 91]);
    let taken = admitted(
        &free(5, 100 * GIB),
        Largest::default(),
        running(8, 8, 0),
        &unstarted,
        &deep,
    );
    assert_eq!(taken, [1, 2, 3], "five idle cores less two unstarted runs");
}

#[test]
fn memory_under_pressure_takes_nothing() {
    let stalled = Free {
        memory_stalled: true,
        ..free(64, 100 * GIB)
    };
    let taken = admitted(
        &stalled,
        Largest::default(),
        running(0, 0, 0),
        &[],
        &queued(&[1]),
    );
    assert!(taken.is_empty());
}

#[test]
fn available_memory_covers_each_run_at_the_largest_peak_and_an_evicted_run_at_its_own() {
    let largest = Largest {
        peak: 10 * GIB,
        tree: GIB,
        cores: 0,
    };
    let deep = queued(&[1, 2, 3, 4]);
    let taken = admitted(&free(64, 35 * GIB), largest, running(4, 4, 0), &[], &deep);
    assert_eq!(taken, [1, 2, 3]);
    let big = vec![
        Candidate {
            id: 1,
            peak: Some(40 * GIB),
        },
        Candidate { id: 2, peak: None },
    ];
    let taken = admitted(&free(64, 35 * GIB), largest, running(4, 4, 0), &[], &big);
    assert_eq!(
        taken,
        [2],
        "the evicted run waits for memory its peak needs"
    );
    let alone = admitted(&free(64, 35 * GIB), largest, running(0, 0, 0), &[], &big);
    assert_eq!(
        alone,
        [1],
        "a node that runs nothing takes it whatever its peak"
    );
}

#[test]
fn free_disk_covers_each_run_at_the_largest_work_tree() {
    let largest = Largest {
        peak: 0,
        tree: 100 * GIB,
        cores: 0,
    };
    let tight = Free {
        disk: Some(250 * GIB),
        ..free(64, 100 * GIB)
    };
    let taken = admitted(
        &tight,
        largest,
        running(4, 4, 0),
        &[],
        &queued(&[1, 2, 3, 4]),
    );
    assert_eq!(taken, [1, 2]);
}

#[test]
fn a_computer_that_measures_nothing_takes_one_run_only_when_it_runs_none() {
    let blind = Free::default();
    let deep = queued(&[1, 2]);
    assert_eq!(
        admitted(&blind, Largest::default(), running(0, 0, 0), &[], &deep),
        [1]
    );
    assert!(admitted(&blind, Largest::default(), running(1, 0, 0), &[], &deep).is_empty());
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
fn a_full_stall_past_its_level_over_a_window_shuts_admission_and_evicts_one_run_at_a_time() {
    let run = |number: u64, evictable: bool| Evictable { number, evictable };
    let both = [run(1, true), run(2, true)];
    let start = Instant::now();
    let at = |secs: u64, full: u64| Pressure {
        full,
        at: start + Duration::from_secs(secs),
    };
    let seen = |baseline: Pressure, stalled: bool| Stall {
        baseline: Some(baseline),
        stalled,
        evicting: None,
    };
    let (stall, evicted) = Stall::default().looked(at(0, 100), &both);
    assert_eq!((stall, evicted), (seen(at(0, 100), false), None));
    let (stall, evicted) = stall.looked(at(5, 4_000_100), &both);
    assert_eq!(
        (stall, evicted),
        (seen(at(0, 100), false), None),
        "a window shorter than ten seconds keeps its baseline"
    );
    let (stall, evicted) = stall.looked(at(10, 6_000_100), &both);
    assert_eq!(
        (stall, evicted),
        (seen(at(10, 6_000_100), false), None),
        "sixty percent is not past the level"
    );
    let (stall, evicted) = stall.looked(at(20, 6_000_101), &both);
    assert_eq!(
        (stall, evicted),
        (seen(at(20, 6_000_101), false), None),
        "a microsecond's rise is no stall"
    );
    let (stall, evicted) = stall.looked(at(30, 12_000_102), &both);
    let evicting = Stall {
        baseline: Some(at(30, 12_000_102)),
        stalled: true,
        evicting: Some(2),
    };
    assert_eq!((stall, evicted), (evicting, Some(2)));
    assert!(stall.stalled(), "a stalled computer takes no new runs");
    let going = [run(1, true), run(2, false)];
    let (stall, evicted) = stall.looked(at(40, 22_000_102), &going);
    assert_eq!((stall, evicted), (evicting, None), "one at a time");
    let (stall, evicted) = stall.looked(at(50, 32_000_102), &[run(1, true)]);
    assert_eq!(
        (stall, evicted),
        (seen(at(50, 32_000_102), true), None),
        "a fresh baseline once it is gone, still stalled until a window says otherwise"
    );
    let (stall, evicted) = stall.looked(at(55, 33_000_102), &[run(1, true)]);
    assert_eq!(
        (stall, evicted),
        (seen(at(50, 32_000_102), true), None),
        "a short window keeps the stall it measured last"
    );
    let (stall, evicted) = stall.looked(at(60, 42_000_102), &[run(1, true)]);
    assert_eq!(
        (stall, evicted),
        (seen(at(60, 42_000_102), true), None),
        "the oldest run is never evicted"
    );
    let (stall, evicted) = stall.looked(at(70, 43_000_102), &[]);
    assert_eq!(
        (stall, evicted),
        (seen(at(70, 43_000_102), false), None),
        "a window under the level opens admission again"
    );
}

#[test]
fn idle_cores_are_the_idle_share_of_the_ticks_since_the_last_look() {
    let before = CpuTimes {
        idle: 1000,
        total: 2000,
        cores: 8,
    };
    let now = CpuTimes {
        idle: 1500,
        total: 3000,
        cores: 8,
    };
    assert_eq!(idle_cores(before, now), Some(4));
    assert_eq!(idle_cores(now, now), None);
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

#[test]
fn each_run_holds_the_busiest_runs_cores_so_a_node_takes_only_what_its_idle_cores_serve() {
    let busy = Largest {
        peak: GIB,
        tree: GIB,
        cores: 27,
    };
    let deep = queued(&[1, 2, 3, 4]);
    let taken = admitted(&free(64, 100 * GIB), busy, running(4, 4, 0), &[], &deep);
    assert_eq!(taken, [1, 2], "64 idle cores serve two runs of 27");
    let unstarted = queued(&[90]);
    let taken = admitted(
        &free(64, 100 * GIB),
        busy,
        running(4, 4, 0),
        &unstarted,
        &deep,
    );
    assert_eq!(taken, [1], "a run not started yet holds its 27 cores");
    let saturated = admitted(&free(20, 100 * GIB), busy, running(3, 3, 0), &[], &deep);
    assert!(saturated.is_empty(), "20 idle cores serve no run of 27");
}

#[test]
fn a_node_that_runs_nothing_takes_one_run_while_a_core_is_idle() {
    let busy = Largest {
        peak: GIB,
        tree: GIB,
        cores: 56,
    };
    let deep = queued(&[1, 2]);
    let idle = admitted(&free(50, 100 * GIB), busy, running(0, 0, 0), &[], &deep);
    assert_eq!(idle, [1]);
    let full = admitted(&free(0, 100 * GIB), busy, running(0, 0, 0), &[], &deep);
    assert!(full.is_empty());
}

#[test]
fn a_run_that_spawned_holds_the_cores_it_has_not_yet_shown_busy() {
    let busy = Largest {
        peak: GIB,
        tree: GIB,
        cores: 56,
    };
    let deep = queued(&[1, 2]);
    let spawned = Running {
        runs: 1,
        measured: 1,
        starting: 0,
        busy: vec![0],
    };
    let taken = admitted(&free(60, 100 * GIB), busy, spawned, &[], &deep);
    assert!(taken.is_empty(), "60 idle cores less the 56 it holds");
    let linking = Running {
        runs: 1,
        measured: 1,
        starting: 0,
        busy: vec![1],
    };
    let wide = Largest { cores: 27, ..busy };
    let taken = admitted(&free(63, 100 * GIB), wide, linking, &[], &deep);
    assert_eq!(taken, [1], "63 idle cores less the 26 a one-core run holds");
}

#[test]
fn a_run_keeps_as_many_cores_busy_as_its_tree_ticked_over_the_beat() {
    let at = Instant::now();
    let before = Sample { at, ticks: 1000 };
    let now = Sample {
        at: at + Duration::from_secs(2),
        ticks: 1430,
    };
    assert_eq!(cores_used(before, now, 100), Some(3), "430 ticks over 200");
    assert_eq!(cores_used(before, before, 100), None);
}

#[test]
fn a_process_counts_its_own_ticks_and_those_of_the_children_it_reaped() {
    let stat = "4242 (rustc (x) y) R 1 4242 4242 0 -1 4194560 100 0 0 0 1500 250 7 3 20 0 56 0 987654 1000 200";
    assert_eq!(stat_ticks(stat), Some(1760));
    assert_eq!(stat_ticks("4242 (gone"), None);
}
