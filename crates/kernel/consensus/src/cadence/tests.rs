use super::*;

const BLOCK: Duration = Duration::from_millis(250);

fn ms(millis: u64) -> Option<Duration> {
    Some(Duration::from_millis(millis))
}

#[test]
fn the_defaults_are_multiples_of_the_block_time() {
    let cadence = Cadence::new(BLOCK, Timeouts::default()).unwrap();
    assert_eq!(cadence.leader_timeout(), Duration::from_millis(500));
    assert_eq!(
        cadence.certification_timeout(),
        Duration::from_millis(7_750)
    );
    assert_eq!(cadence.timeout_retry(), Duration::from_millis(500));
    assert_eq!(cadence.skip_timeout(), Duration::from_millis(8_000));
    assert_eq!(cadence.fetch_timeout().get(), BLOCK);
}

#[test]
fn skip_and_fetch_follow_the_configured_timeouts() {
    let timeouts = Timeouts {
        leader: ms(2_000),
        certification: ms(3_000),
        retry: ms(1_000),
    };
    let cadence = Cadence::new(BLOCK, timeouts).unwrap();
    assert_eq!(cadence.leader_timeout(), Duration::from_millis(2_250));
    assert_eq!(
        cadence.certification_timeout(),
        Duration::from_millis(3_250)
    );
    assert_eq!(cadence.timeout_retry(), Duration::from_millis(1_000));
    assert_eq!(cadence.skip_timeout(), Duration::from_millis(3_500));
    assert_eq!(cadence.fetch_timeout().get(), BLOCK);
}

#[test]
fn an_unset_timeout_keeps_its_default() {
    let timeouts = Timeouts {
        leader: ms(400),
        ..Timeouts::default()
    };
    let cadence = Cadence::new(BLOCK, timeouts).unwrap();
    assert_eq!(cadence.leader_timeout(), Duration::from_millis(650));
    assert_eq!(
        cadence.certification_timeout(),
        Duration::from_millis(7_750)
    );
    assert_eq!(cadence.timeout_retry(), Duration::from_millis(500));
}

#[test]
fn both_timeouts_of_a_view_count_from_the_end_of_the_block_time_its_leader_may_rest() {
    for (leader, certification) in [(1, 2), (250, 251), (6_000, 7_500)] {
        let timeouts = Timeouts {
            leader: ms(leader),
            certification: ms(certification),
            ..Timeouts::default()
        };
        let cadence = Cadence::new(BLOCK, timeouts).unwrap();
        assert_eq!(Some(cadence.leader_timeout() - BLOCK), ms(leader));
        assert_eq!(
            Some(cadence.certification_timeout() - BLOCK),
            ms(certification)
        );
    }
}

/// What core a7d171dd, a published stable, took.
fn a_stable_took(timeouts: Timeouts) -> bool {
    let leader = timeouts.leader.unwrap_or(BLOCK);
    let certification = timeouts.certification.unwrap_or(BLOCK * 30);
    let retry = timeouts.retry.unwrap_or(BLOCK * 2);
    let above_zero = !leader.is_zero() && !retry.is_zero();
    above_zero && certification > leader && retry < certification + BLOCK
}

#[test]
fn timeouts_a_published_stable_took_are_taken_and_hold_what_the_engine_asks() {
    let set = [
        0, 1, 249, 250, 251, 499, 500, 501, 2_000, 7_250, 7_499, 7_500, 7_749, 7_750, 60_000,
    ];
    let mut values = vec![None];
    values.extend(set.map(ms));
    for &leader in &values {
        for &certification in &values {
            for &retry in &values {
                let timeouts = Timeouts {
                    leader,
                    certification,
                    retry,
                };
                if !a_stable_took(timeouts) {
                    continue;
                }
                let cadence = Cadence::new(BLOCK, timeouts)
                    .unwrap_or_else(|refusal| panic!("{timeouts:?}: {refusal}"));
                assert!(cadence.certification_timeout() > cadence.leader_timeout());
                assert!(cadence.skip_timeout() > cadence.certification_timeout());
                assert!(cadence.skip_timeout() > cadence.timeout_retry());
            }
        }
    }
}

#[test]
fn invalid_timeouts_are_refused() {
    let refused = |block: Duration, timeouts: Timeouts| Cadence::new(block, timeouts);
    assert_eq!(
        refused(Duration::ZERO, Timeouts::default()),
        Err(CadenceError::BlockTimeZero)
    );
    assert_eq!(
        refused(
            BLOCK,
            Timeouts {
                leader: ms(0),
                ..Timeouts::default()
            }
        ),
        Err(CadenceError::LeaderZero)
    );
    assert_eq!(
        refused(
            BLOCK,
            Timeouts {
                leader: ms(8_000),
                ..Timeouts::default()
            }
        ),
        Err(CadenceError::CertificationNotAboveLeader {
            leader: 8_000,
            certification: 7_500
        })
    );
    assert_eq!(
        refused(
            BLOCK,
            Timeouts {
                leader: ms(3_000),
                certification: ms(3_000),
                ..Timeouts::default()
            }
        ),
        Err(CadenceError::CertificationNotAboveLeader {
            leader: 3_000,
            certification: 3_000
        })
    );
    assert_eq!(
        refused(
            BLOCK,
            Timeouts {
                retry: ms(0),
                ..Timeouts::default()
            }
        ),
        Err(CadenceError::RetryZero)
    );
    assert_eq!(
        refused(
            BLOCK,
            Timeouts {
                retry: ms(8_000),
                ..Timeouts::default()
            }
        ),
        Err(CadenceError::RetryNotBelowSkip {
            retry: 8_000,
            skip: 8_000
        })
    );
}

#[test]
fn a_block_time_the_timeouts_do_not_fit_runs_at_its_own_defaults() {
    let timeouts = Timeouts {
        certification: ms(6_000),
        ..Timeouts::default()
    };
    let (fits, unfit) = Cadence::fitting(BLOCK, timeouts).unwrap();
    assert_eq!(fits.certification_timeout(), Duration::from_millis(6_250));
    assert_eq!(unfit, None);
    let slower = Duration::from_secs(8);
    let (defaults, unfit) = Cadence::fitting(slower, timeouts).unwrap();
    assert_eq!(defaults, Cadence::new(slower, Timeouts::default()).unwrap());
    assert_eq!(
        unfit,
        Some(CadenceError::CertificationNotAboveLeader {
            leader: 8_000,
            certification: 6_000
        })
    );
    assert_eq!(
        Cadence::fitting(Duration::ZERO, timeouts),
        Err(CadenceError::BlockTimeZero)
    );
}

#[test]
fn timeouts_no_block_time_fits_are_unsound() {
    let given = |leader, certification, retry| {
        Timeouts {
            leader,
            certification,
            retry,
        }
        .sound()
    };
    assert_eq!(given(ms(0), None, None), Err(CadenceError::LeaderZero));
    assert_eq!(given(None, None, ms(0)), Err(CadenceError::RetryZero));
    assert_eq!(
        given(ms(3), ms(3), None),
        Err(CadenceError::CertificationNotAboveLeader {
            leader: 3,
            certification: 3
        })
    );
    assert!(given(ms(2), ms(3), ms(9)).is_ok());
    assert!(given(None, ms(1), None).is_ok());
}
