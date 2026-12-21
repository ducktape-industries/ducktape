use super::*;
use valset_contract::protocol::Upgrade;

mod upgrade;

#[test]
fn an_old_reader_stops_on_the_first_unsupported_block_not_on_the_vote() {
    let first = Activation {
        version: CURRENT,
        from: 5,
    };
    let next = Activation {
        version: CURRENT + 1,
        from: 9,
    };
    let upgrade = Upgrade {
        previous: first,
        next,
    };
    let adoption = Adoption { at: 5, upgrade };
    let start = Schedule::initial(first);
    assert_eq!(start.execution(4).unwrap(), Execution::Historical);
    assert_eq!(start.execution(5).unwrap(), Execution::Version(CURRENT));
    let voted = Schedule::following(first, adoption, 4).unwrap();
    assert_eq!(voted.execution(8).unwrap(), Execution::Version(CURRENT));
    assert!(
        matches!(voted.execution(9), Err(Error::UnsupportedProtocol { version, from: 9 }) if version == next.version)
    );
    let later = Activation {
        version: next.version + 1,
        from: 13,
    };
    let second = Adoption {
        at: 9,
        upgrade: Upgrade {
            previous: next,
            next: later,
        },
    };
    let resumed = Schedule::following(first, second, 4).unwrap();
    assert!(
        matches!(resumed.execution(12), Err(Error::UnsupportedProtocol { version, .. }) if version == next.version)
    );
    assert!(
        matches!(resumed.execution(13), Err(Error::UnsupportedProtocol { version, .. }) if version == later.version)
    );
}

#[test]
fn no_change_can_rewrite_the_block_that_authenticates_it() {
    let first = Activation {
        version: CURRENT,
        from: 0,
    };
    let next = Activation {
        version: CURRENT + 1,
        from: 4,
    };
    let upgrade = Upgrade {
        previous: first,
        next,
    };
    let vote = Adoption { at: 3, upgrade };
    assert!(matches!(
        Schedule::following(first, vote, 4),
        Err(Error::ProtocolHistory)
    ));
}

#[test]
fn a_height_waits_only_for_the_decisions_the_lead_lets_govern_it() {
    for height in 0..40 {
        for at in 0..40 {
            let governs = after_opening(at, 4).is_some_and(|from| from <= height);
            let awaited = governing(height, 4).is_some_and(|last| at <= last);
            assert_eq!(governs, awaited, "height {height}, decision at {at}");
        }
    }
    assert_eq!(governing(9, 4), Some(7));
    assert_eq!(governing(8, 4), Some(3));
    assert_eq!(governing(4, 4), None);
    assert_eq!(governing(9, 0), None);
}

#[test]
fn one_binary_runs_each_block_under_the_version_in_force_at_its_height() {
    let first = Activation {
        version: OLDEST,
        from: 5,
    };
    let next = Activation {
        version: CURRENT,
        from: 9,
    };
    let adoption = Adoption {
        at: 5,
        upgrade: Upgrade {
            previous: first,
            next,
        },
    };
    let voted = Schedule::following(first, adoption, 4).unwrap();
    assert_eq!(voted.execution(8).unwrap(), Execution::Version(OLDEST));
    assert_eq!(voted.execution(9).unwrap(), Execution::Version(CURRENT));
    assert!(!voted.runs(8, abi::bulk::VERSION));
    assert!(voted.runs(9, abi::bulk::VERSION));
    assert!(!voted.runs(8, crate::namespace::UNADMITTED_VERSION));
    assert!(voted.runs(9, crate::namespace::UNADMITTED_VERSION));
    assert!(!Schedule::initial(first).runs(4, OLDEST));
}
