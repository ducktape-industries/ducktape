use super::Activations;

#[test]
fn reads_activate_for_duckpond_sealpond_and_their_descendants_without_changing_other_gates() {
    let duckpond = Activations::of(b"duckpond", None);
    assert_eq!(duckpond.reads_from, 553015);
    let responder = duckpond.preparation_responder.unwrap();
    assert_eq!(responder.from, 563700);
    assert_eq!(
        responder.key,
        &[
            0x75, 0xbf, 0x26, 0x5d, 0x1e, 0x35, 0x10, 0x36, 0x77, 0xd0, 0x09, 0xf4, 0xfb, 0xba,
            0x04, 0x01, 0x99, 0x6c, 0x43, 0x7f, 0x56, 0xe0, 0x48, 0x1b, 0x3a, 0x9f, 0x9c, 0x1e,
            0x53, 0xaf, 0xe3, 0x7d
        ]
    );
    let reads = duckpond.read_responder.unwrap();
    assert_eq!(reads.key, responder.key);
    assert_eq!(reads.from, 763050);
    assert_eq!(duckpond.layout_from, 905000);
    assert_eq!(duckpond.measured_depth_from, 700000);
    assert_eq!(Activations::of(b"lab", Some(b"duckpond")), duckpond);

    let sealpond = Activations::of(b"sealpond", None);
    assert_eq!(sealpond.reads_from, 857000);
    assert_eq!(sealpond.layout_from, u64::MAX);
    assert_eq!(sealpond.measured_depth_from, u64::MAX);
    assert_eq!(sealpond.read_responder, None);
    assert_eq!(Activations::of(b"lab", Some(b"sealpond")), sealpond);
    assert_eq!(Activations::of(b"independent", None).reads_from, 0);
}

#[test]
fn depth_is_counted_from_1100000_on_duckpond_and_unannounced_on_sealpond() {
    assert_eq!(
        Activations::of(b"duckpond", None).counted_depth_from,
        1100000
    );
    assert_eq!(
        Activations::of(b"lab", Some(b"duckpond")).counted_depth_from,
        1100000
    );
    assert_eq!(
        Activations::of(b"sealpond", None).counted_depth_from,
        u64::MAX
    );
    assert_eq!(
        Activations::of(b"lab", Some(b"sealpond")).counted_depth_from,
        u64::MAX
    );
    assert_eq!(Activations::of(b"independent", None).counted_depth_from, 0);
}

#[test]
fn every_kernel_namespace_shows_under_a_kernel_name_and_a_program_as_itself() {
    for kernel in super::RESERVED
        .into_iter()
        .chain([abi::role::reads::PROGRAM])
    {
        let shown = abi::shown_name(kernel);
        assert!(abi::owned_by_the_kernel(shown), "{kernel} shows as {shown}");
    }
    assert_eq!(abi::shown_name("chat"), "chat");
}

#[test]
fn kernel_entries_and_the_carrier_start_at_2640000_on_duckpond_and_are_unannounced_on_sealpond() {
    let duckpond = Activations::of(b"duckpond", None);
    assert_eq!(
        (duckpond.kernel_from, duckpond.carrier_from),
        (2640000, 2640000)
    );
    assert_eq!(Activations::of(b"lab", Some(b"duckpond")), duckpond);
    let sealpond = Activations::of(b"sealpond", None);
    assert_eq!(
        (sealpond.kernel_from, sealpond.carrier_from),
        (u64::MAX, u64::MAX)
    );
    let independent = Activations::of(b"independent", None);
    assert_eq!((independent.kernel_from, independent.carrier_from), (0, 0));
}

#[test]
fn renamed_ids_are_followed_where_announced() {
    assert_eq!(Activations::of(b"duckpond", None).follows_from, 4280000);
    assert_eq!(Activations::of(b"sealpond", None).follows_from, u64::MAX);
    assert_eq!(Activations::of(b"independent", None).follows_from, 0);
}

#[test]
fn calls_follow_renames_from_their_own_announced_height() {
    assert_eq!(
        Activations::of(b"duckpond", None).calls_follow_from,
        4800000
    );
    assert_eq!(
        Activations::of(b"sealpond", None).calls_follow_from,
        u64::MAX
    );
    assert_eq!(Activations::of(b"independent", None).calls_follow_from, 0);
}
