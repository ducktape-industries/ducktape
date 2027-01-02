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

#[test]
fn a_letter_typed_wrong_shows_in_a_minted_code() {
    assert!(SetupCode::mint().is_checked());
    assert!(!SetupCode([1; CODE_BYTES]).is_checked());
    let printed = SetupCode::of([1; RANDOM_BYTES]).to_string();
    let typed_wrong = (0..printed.len()).flat_map(|at| {
        let (before, rest) = printed.split_at(at);
        let (letter, after) = rest.split_at(1);
        let others = ('A'..='Z').filter(move |other| letter != "-" && !letter.contains(*other));
        others.map(move |other| format!("{before}{other}{after}"))
    });
    let codes: Vec<SetupCode> = typed_wrong
        .map(|typed| SetupCode::parse(&typed).unwrap())
        .collect();
    let unnoticed = codes.iter().filter(|code| code.is_checked()).count();
    assert!(
        codes.len() > 750 && unnoticed < 4,
        "{unnoticed} of {}",
        codes.len()
    );
}

#[cfg(feature = "reach")]
#[test]
fn a_code_is_met_by_one_key_of_its_own() {
    use commonware_cryptography::Signer as _;
    let code = SetupCode::mint();
    let typed = SetupCode::parse(&code.to_string()).unwrap();
    assert_eq!(code.met_by().public_key(), typed.met_by().public_key());
    let another = SetupCode::mint().met_by();
    assert_ne!(code.met_by().public_key(), another.public_key());
}
