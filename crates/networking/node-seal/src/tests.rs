use super::*;

#[test]
fn a_secret_sealed_to_a_key_opens_with_that_key_alone_and_only_unchanged() {
    let key = SealKey::from_seed(seed());
    let (from, text) = seal(key.public(), b"sk-secret").unwrap();
    assert_eq!(key.open(from, &text).unwrap(), b"sk-secret");
    let other = SealKey::from_seed(seed());
    assert_eq!(other.open(from, &text), Err(Unsealed::Mismatched));
    let mut changed = text.clone();
    changed[0] ^= 1;
    assert_eq!(key.open(from, &changed), Err(Unsealed::Mismatched));
    assert_eq!(key.open([0; 32], &text), Err(Unsealed::NotAKey));
}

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
