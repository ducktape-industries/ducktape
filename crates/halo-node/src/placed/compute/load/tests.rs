use std::time::Duration;

use super::*;

const GIB: u64 = 1 << 30;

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

fn runs(runs: u64, starting: u64) -> Running {
    Running {
        runs,
        starting,
        settling: false,
        memory: 0,
        disk: 0,
    }
}

fn took(taken: &[u64]) -> Admission {
    Admission {
        taken: taken.to_vec(),
        verdict: Verdict::Took,
    }
}

fn shut(verdict: Verdict) -> Admission {
    Admission {
        taken: Vec::new(),
        verdict,
    }
}

#[test]
fn a_node_takes_one_run_an_ask_once_its_started_runs_were_measured_and_a_core_stayed_idle() {
    let deep = queued(&[1, 2, 3, 4]);
    let none = Largest::default();
    let cold = admitted(&free(64, 100 * GIB), none, runs(0, 0), &[], &deep);
    assert_eq!(cold, took(&[1]));
    let claimed = admitted(&free(64, 100 * GIB), none, runs(0, 0), &queued(&[1]), &deep);
    assert_eq!(
        claimed,
        shut(Verdict::Starting),
        "a claimed run not started holds the next"
    );
    let starting = admitted(&free(64, 100 * GIB), none, runs(0, 1), &[], &deep);
    assert_eq!(starting, shut(Verdict::Starting));
    let measuring = Running {
        settling: true,
        ..runs(4, 0)
    };
    let settling = admitted(&free(64, 100 * GIB), none, measuring, &[], &deep);
    assert_eq!(
        settling,
        shut(Verdict::Settling),
        "the ask after a run started or ended measures, and takes nothing"
    );
    let idle = admitted(&free(41, 100 * GIB), none, runs(4, 0), &[], &deep);
    assert_eq!(
        idle,
        took(&[1]),
        "one run an ask, however many cores are idle"
    );
    let full = admitted(&free(0, 100 * GIB), none, runs(4, 0), &[], &deep);
    assert_eq!(full, shut(Verdict::Saturated));
}

#[test]
fn memory_under_pressure_takes_nothing() {
    let stalled = Free {
        memory_stalled: true,
        ..free(64, 100 * GIB)
    };
    let deep = queued(&[1]);
    let taken = admitted(&stalled, Largest::default(), runs(0, 0), &[], &deep);
    assert_eq!(taken, shut(Verdict::Stalled));
}

#[test]
fn each_confined_run_holds_the_largest_peak_less_its_resident_memory_and_the_largest_tree() {
    let largest = Largest {
        peak: 10 * GIB,
        tree: 3 * GIB,
    };
    let occupants = [
        Occupant {
            started: true,
            resident: 4 * GIB,
        },
        Occupant {
            started: true,
            resident: 12 * GIB,
        },
        Occupant {
            started: false,
            resident: 0,
        },
    ];
    let held = Running {
        runs: 2,
        starting: 1,
        settling: false,
        memory: 16 * GIB,
        disk: 9 * GIB,
    };
    assert_eq!(running(largest, &occupants), held);
}

#[test]
fn available_memory_less_what_the_runs_may_still_grow_into_covers_the_largest_peak() {
    let largest = Largest {
        peak: 10 * GIB,
        tree: GIB,
    };
    let deep = queued(&[1, 2]);
    let at = |resident: u64| {
        let run = Occupant {
            started: true,
            resident,
        };
        running(largest, &[run; 4])
    };
    let ramping = admitted(&free(64, 35 * GIB), largest, at(2 * GIB), &[], &deep);
    assert_eq!(
        ramping,
        shut(Verdict::Short),
        "four runs at 2 GiB on their way to 10 GiB still hold 32 GiB"
    );
    let peaked = admitted(&free(64, 35 * GIB), largest, at(10 * GIB), &[], &deep);
    assert_eq!(peaked, took(&[1]));
    let tight = admitted(&free(64, 5 * GIB), largest, at(10 * GIB), &[], &deep);
    assert_eq!(tight, shut(Verdict::Short));
    let big = vec![
        Candidate {
            id: 1,
            peak: Some(40 * GIB),
        },
        Candidate { id: 2, peak: None },
    ];
    let taken = admitted(&free(64, 35 * GIB), largest, at(10 * GIB), &[], &big);
    assert_eq!(
        taken,
        took(&[2]),
        "the evicted run waits for memory its peak needs"
    );
    let alone = admitted(&free(64, 35 * GIB), largest, runs(0, 0), &[], &big);
    assert_eq!(
        alone,
        took(&[1]),
        "a node that runs nothing takes it whatever its peak"
    );
}

#[test]
fn free_disk_less_the_runs_holds_covers_the_largest_work_tree() {
    let largest = Largest {
        peak: 0,
        tree: 100 * GIB,
    };
    let disk = |bytes: u64| Free {
        disk: Some(bytes),
        ..free(64, 100 * GIB)
    };
    let holding = |bytes: u64| Running {
        disk: bytes,
        ..runs(1, 0)
    };
    let deep = queued(&[1, 2]);
    let tight = admitted(&disk(50 * GIB), largest, holding(0), &[], &deep);
    assert_eq!(tight, shut(Verdict::Short));
    let roomy = admitted(&disk(250 * GIB), largest, holding(100 * GIB), &[], &deep);
    assert_eq!(roomy, took(&[1]));
    let held = admitted(&disk(250 * GIB), largest, holding(200 * GIB), &[], &deep);
    assert_eq!(held, shut(Verdict::Short));
}

#[test]
fn a_computer_that_measures_nothing_takes_one_run_only_when_it_runs_none() {
    let blind = Free::default();
    let deep = queued(&[1, 2]);
    assert_eq!(
        admitted(&blind, Largest::default(), runs(0, 0), &[], &deep),
        took(&[1])
    );
    assert_eq!(
        admitted(&blind, Largest::default(), runs(1, 0), &[], &deep),
        shut(Verdict::Blind)
    );
}

#[test]
fn a_node_that_runs_nothing_takes_one_run_while_a_core_is_idle() {
    let deep = queued(&[1, 2]);
    let none = Largest::default();
    let idle = admitted(&free(50, 100 * GIB), none, runs(0, 0), &[], &deep);
    assert_eq!(idle, took(&[1]));
    let full = admitted(&free(0, 100 * GIB), none, runs(0, 0), &[], &deep);
    assert_eq!(full, shut(Verdict::Saturated));
}

#[test]
fn a_window_reads_idle_cores_between_two_asks_and_opens_anew_when_the_started_runs_change() {
    let opened = CpuTimes {
        idle: 1000,
        total: 2000,
        cores: 8,
    };
    let later = CpuTimes {
        idle: 1500,
        total: 3000,
        cores: 8,
    };
    let window = |cpu: CpuTimes, started: &[u64]| Window {
        cpu,
        started: started.to_vec(),
    };
    let (open, idle) = windowed(None, opened, vec![1]);
    assert_eq!((open.clone(), idle), (window(opened, &[1]), None));
    let (next, idle) = windowed(Some(open.clone()), later, vec![1]);
    assert_eq!(
        (next, idle),
        (window(later, &[1]), Some(4)),
        "the same started runs: the idle cores since the last ask"
    );
    let (swapped, idle) = windowed(Some(open.clone()), later, vec![2]);
    assert_eq!(
        (swapped, idle),
        (window(later, &[2]), None),
        "a run that ended as another started opens it anew"
    );
    let (joined, idle) = windowed(Some(open), later, vec![1, 2]);
    assert_eq!(
        (joined, idle),
        (window(later, &[1, 2]), None),
        "a run that started opens it anew"
    );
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
