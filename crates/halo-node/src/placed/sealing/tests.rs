use super::*;

#[test]
fn a_value_is_taken_byte_for_byte_and_an_empty_one_is_none() {
    for value in [&b"token"[..], b"-----END KEY-----\n", b"\0\xff"] {
        assert_eq!(value_given(value), Ok(value.to_vec()));
    }
    assert!(value_given(&b""[..]).is_err());
}

#[test]
fn a_value_is_sealed_to_a_node_key_and_to_nothing_else() {
    let no_point = "00".repeat(KEY);
    for node in ["", "node", "0c6f", no_point.as_str()] {
        let refused = sealed_for(node, "model", None, b"token".to_vec()).unwrap_err();
        assert!(refused.contains(node), "{refused}");
    }
}
