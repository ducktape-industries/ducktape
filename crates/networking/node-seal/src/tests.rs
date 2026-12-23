use super::*;

#[test]
fn a_setup_code_reads_back_as_printed_in_any_case() {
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
}
