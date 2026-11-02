use super::*;

#[test]
fn only_the_exact_value_the_node_named_holds() {
    let value = abi::encode(&18u64);
    assert!(held(&Sought::Written(value.clone()), &value));
    assert!(!held(&Sought::Written(abi::encode(&19u64)), &value));
    assert!(!held(
        &Sought::Written([value.as_slice(), &[0]].concat()),
        &value
    ));
    assert!(!held(&Sought::Missing, &value));
}

#[test]
fn a_claim_names_egress_s_sender_and_placement_rows_of_its_request() {
    let claim = Claim {
        egress: 9,
        requester: 18,
        placement: (4, 1),
    };
    let [sender, placement] = claim.rows();
    assert_eq!(
        sender.key,
        [b"sender/".as_slice(), &9u64.to_be_bytes()].concat()
    );
    assert_eq!(sender.value, abi::encode(&18u64));
    assert_eq!(
        placement.key,
        [b"picked/".as_slice(), &9u64.to_be_bytes()].concat()
    );
    assert_eq!(placement.value, abi::encode(&(4u64, 1u32)));
}

#[test]
fn a_refusal_names_what_the_node_answered() {
    assert_eq!(answered(&Sought::Missing), "no such write");
    assert_eq!(answered(&Sought::Written(vec![0x26, 0])), "the value 2600");
}
