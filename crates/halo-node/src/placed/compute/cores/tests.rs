use super::*;

#[test]
fn a_run_holds_the_count_it_names_up_to_every_core_and_every_core_when_it_names_none() {
    assert_eq!(held_by(Some(8), 56), 8);
    assert_eq!(held_by(Some(64), 56), 56);
    assert_eq!(held_by(None, 56), 56);
    assert_eq!(held_by(Some(0), 56), 56);
}

#[test]
fn cores_read_as_a_count_above_zero_or_left_out() {
    assert_eq!(wanted(br#"{"command": ["x"]}"#), Ok(None));
    assert_eq!(wanted(br#"{"cores": null}"#), Ok(None));
    assert_eq!(wanted(br#"{"cores": 8}"#), Ok(Some(8)));
    let refused: [&[u8]; 5] = [
        br#"{"cores": 0}"#,
        br#"{"cores": -1}"#,
        br#"{"cores": 2.5}"#,
        br#"{"cores": "8"}"#,
        br#"{"cores": 4294967296}"#,
    ];
    for workload in refused {
        let read = wanted(workload);
        assert!(
            read.is_err(),
            "{}: {read:?}",
            String::from_utf8_lossy(workload)
        );
    }
}

#[test]
fn a_run_is_given_free_cores_in_the_computers_order_or_none_when_too_few_are_free() {
    let computer = [0, 1, 2, 3, 8, 9];
    let held = BTreeSet::from([1, 3]);
    assert_eq!(chosen(&computer, &held, 3), Some(vec![0, 2, 8]));
    assert_eq!(chosen(&computer, &held, 4), Some(vec![0, 2, 8, 9]));
    assert_eq!(chosen(&computer, &held, 5), None);
}

#[test]
fn cargo_jobs_and_test_threads_are_the_count_of_cores_held() {
    let named = env(6).map(|(name, value)| (name, value.into_string().unwrap()));
    let six = |name: &str| (name.to_owned(), "6".to_owned());
    assert_eq!(named, [six("CARGO_BUILD_JOBS"), six("RUST_TEST_THREADS")]);
}

#[test]
fn the_computers_cores_are_those_the_halo_may_run_on() {
    let cores = computer().unwrap();
    let parallelism = std::thread::available_parallelism().unwrap().get();
    assert_eq!(cores.len(), parallelism);
}

#[test]
fn a_run_waits_for_its_cores_behind_the_runs_that_asked_before_it_until_a_holder_drops_them() {
    let pool = Pool::of(vec![0, 1, 2, 3]);
    let Holding::Given(first) = pool.ask(3) else {
        panic!("four cores are free");
    };
    assert_eq!(first.cores(), [0, 1, 2]);
    let Holding::Waiting(mut second) = pool.ask(2) else {
        panic!("one core is free");
    };
    let Holding::Waiting(mut third) = pool.ask(1) else {
        panic!("a run waits behind the run that asked before it");
    };
    assert_eq!(pool.held(), 6, "a waiting run's count is held");
    assert!(second.try_recv().is_err());
    drop(first);
    let second = second.try_recv().unwrap();
    let third = third.try_recv().unwrap();
    assert_eq!((second.cores(), third.cores()), (&[0, 1][..], &[2][..]));
    assert_eq!(pool.held(), 3);
    drop((second, third));
    assert_eq!(pool.held(), 0);
}

#[test]
fn cores_handed_to_a_run_gone_while_it_waited_go_to_the_run_behind_it() {
    let pool = Pool::of(vec![0, 1]);
    let Holding::Given(first) = pool.ask(2) else {
        panic!("two cores are free");
    };
    let Holding::Waiting(gone) = pool.ask(2) else {
        panic!("no core is free");
    };
    let Holding::Waiting(mut next) = pool.ask(1) else {
        panic!("no core is free");
    };
    drop(gone);
    drop(first);
    assert_eq!(next.try_recv().unwrap().cores(), [0]);
    assert_eq!(pool.held(), 0);
}
