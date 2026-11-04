use super::*;

#[test]
fn a_setup_code_reads_back_as_printed_in_any_case_and_keys_only_its_own_channel() {
    let code = SetupCode::mint();
    let printed = code.to_string();
    assert_eq!(printed.len(), 39);
    assert_eq!(printed.split('-').count(), 8);
    assert!(SetupCode::parse(&printed) == Ok(code.clone()));
    let typed = printed.to_ascii_lowercase().replace('-', " ");
    assert!(SetupCode::parse(&typed) == Ok(code.clone()));
    assert!(SetupCode::parse(&printed[..30]).is_err());
    let mistyped = format!("{}1", &printed[..printed.len() - 1]);
    assert!(SetupCode::parse(&mistyped).is_err());
    let closed = code.close(b"found").unwrap();
    assert_eq!(code.open(&closed).unwrap(), b"found");
    let other = SetupCode::mint();
    assert_eq!(other.open(&closed), Err(Unsealed::Mismatched));
    assert_eq!(code.open(&closed[..8]), Err(Unsealed::Mismatched));
}
