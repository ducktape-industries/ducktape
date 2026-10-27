use super::*;

#[test]
fn each_attempt_has_one_terminal_outcome_and_releases_in_flight() {
    let log = TransferLog::default();
    let completed = log.fetching();
    let unserved = log.fetching();
    let failed = log.fetching();
    let superseded = log.fetching();
    let cancelled = log.fetching();
    assert_eq!(log.read().fetching.in_flight, 5);
    completed.finish(Outcome::Completed);
    unserved.finish(Outcome::Unserved);
    failed.finish(Outcome::Failed);
    superseded.finish(Outcome::Superseded);
    drop(cancelled);
    assert_eq!(
        log.read().fetching,
        TransferCounts {
            started: 5,
            in_flight: 0,
            completed: 1,
            unserved: 1,
            failed: 1,
            superseded: 1,
            cancelled: 1,
        }
    );
    assert_eq!(log.read().serving, TransferCounts::default());
}

#[test]
fn serving_is_independent_and_protocol_lacks_is_not_transport_failure() {
    let log = TransferLog::default();
    log.serving().finish(TransferFailure::Unserved.outcome());
    log.serving()
        .finish(TransferFailure::OffsetPastEnd.outcome());
    log.serving()
        .finish(TransferFailure::Failed("broken").outcome());
    assert_eq!(
        log.read().serving,
        TransferCounts {
            started: 3,
            in_flight: 0,
            unserved: 2,
            failed: 1,
            ..TransferCounts::default()
        }
    );
    assert_eq!(log.read().fetching, TransferCounts::default());
}
