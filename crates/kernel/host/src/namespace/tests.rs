use super::Activations;
use crate::protocol::{Assignment, History};

#[test]
fn an_import_replays_each_earlier_cut_and_its_responders_hold_past_the_decision() {
    let history = History {
        reads: Some(1),
        measured_depth: Some(2),
        counted_depth: Some(3),
        layout: Some(4),
        renamed: Some(5),
        carrier: Some(6),
        kernel: Some(7),
        follows: Some(8),
        calls_follow: Some(9),
        preparation_responder: Some(Assignment {
            from: 2,
            key: [5; 32],
        }),
        read_responder: Some(Assignment {
            from: 3,
            key: [6; 32],
        }),
    };
    let prior = Activations::until(&history, 11);
    assert_eq!(prior.reads_from, 1);
    assert_eq!(prior.measured_depth_from, 2);
    assert_eq!(prior.counted_depth_from, 3);
    assert_eq!(prior.layout_from, 4);
    assert_eq!(prior.renamed_from, 5);
    assert_eq!(prior.carrier_from, 6);
    assert_eq!(prior.kernel_from, 7);
    assert_eq!(prior.follows_from, 8);
    assert_eq!(prior.calls_follow_from, 9);
    let pin = prior.read_responder.unwrap();
    assert_eq!(pin.key, [6; 32]);
    assert!(!pin.applies(2));
    assert!(pin.applies(3));
    assert!(pin.applies(10));
    assert!(pin.applies(11));
    assert!(pin.applies(u64::MAX));
    let preparation = prior.preparation_responder.unwrap();
    assert!(!preparation.applies(1));
    assert!(preparation.applies(2));
    assert!(preparation.applies(11));
    let other = Activations::until(
        &History {
            reads: Some(1),
            ..History::default()
        },
        11,
    );
    assert_eq!(other.reads_from, 1);
    assert_eq!(other.kernel_from, 11);
    assert_eq!(other.renamed_from, 11);
    assert_eq!(other.layout_from, 11);
    assert_eq!(other.read_responder, None);
    assert_eq!(Activations::default().kernel_from, 0);
}

#[test]
fn every_kernel_namespace_shows_under_a_kernel_name_and_a_program_as_itself() {
    for kernel in super::RESERVED.into_iter().chain([
        abi::role::reads::PROGRAM,
        abi::carrier::PROGRAM,
        abi::bulk::PROGRAM,
    ]) {
        let shown = abi::shown_name(kernel);
        assert!(abi::owned_by_the_kernel(shown), "{kernel} shows as {shown}");
    }
    assert_eq!(abi::shown_name("chat"), "chat");
}
