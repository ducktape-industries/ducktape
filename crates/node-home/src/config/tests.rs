use super::coordinators;

#[test]
fn a_workspace_lists_its_coordinators_by_hex_key_and_address_with_their_sequence() {
    let key = "07".repeat(32);
    let text =
        format!("sequence = 2\n\n[[list]]\nkey = \"{key}\"\nat = \"coordinator.example:9100\"\n");
    let listed = coordinators(&text).unwrap();
    assert_eq!(listed.sequence, 2);
    assert_eq!(listed.list.len(), 1);
    assert_eq!(listed.list[0].key, vec![7; 32]);
    assert_eq!(listed.list[0].at, "coordinator.example:9100");
    assert_eq!(
        coordinators("").unwrap(),
        abi::role::halo::Coordinators::default()
    );
    assert!(coordinators("[[list]]\nkey = \"zz\"\nat = \"x:1\"\n").is_err());
    assert!(coordinators("sequence = 1\nseq = 2\n").is_err());
}
