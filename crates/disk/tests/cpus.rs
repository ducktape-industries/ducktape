//! A process reserves its CPUs once. A borrowed thread returns to its own CPUs on every way out.

#![cfg(target_os = "linux")]

use disk::cpus::{computing, part, storing, storing_thread};
use rustix::thread::{CpuSet, sched_getaffinity};

fn here() -> Vec<usize> {
    let allowed = sched_getaffinity(None).unwrap();
    (0..CpuSet::MAX_CPU)
        .filter(|cpu| allowed.is_set(*cpu))
        .collect()
}

#[test]
fn a_scope_lends_the_calling_thread_without_keeping_it() {
    let all = here();
    assert_eq!(storing(here), all);
    assert_eq!(computing(here), all);
    let block = &all[..1];
    let rest = match &all[1..] {
        [] => block,
        others => others,
    };
    assert!(part(&[], rest).is_err());
    assert!(part(block, &[CpuSet::MAX_CPU]).is_err());
    part(block, rest).unwrap();
    assert!(!fluent31::place_syncs(|| None));
    part(block, rest).unwrap();
    if block != rest {
        assert!(part(rest, block).is_err());
    }
    let failed = computing(|| {
        assert_eq!(here(), rest);
        storing(|| {
            assert_eq!(here(), block);
            assert_eq!(computing(here), rest);
            assert_eq!(here(), block);
        });
        assert_eq!(here(), rest);
        std::io::Result::<()>::Err(std::io::Error::other("not written"))
    });
    assert!(failed.is_err());
    assert_eq!(here(), all);
    assert!(std::panic::catch_unwind(|| storing(|| panic!("interrupted"))).is_err());
    assert_eq!(here(), all);
    let placed = std::thread::spawn(|| {
        storing_thread();
        here()
    })
    .join()
    .unwrap();
    assert_eq!(placed, block);
    assert_eq!(here(), all);
}
