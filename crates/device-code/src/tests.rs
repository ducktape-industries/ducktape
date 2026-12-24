use super::*;

const ASKING_HELLO: &str = "416617ba65579d4fdd3c749733e9cee8c8692a50246cab1d8ba89852bad3615e83";
const ANSWERING_HELLO: &str = "42c7581838411e47ff1a348b9dddfc876c2fd1e17bd14dc19ed3b192d1f843f6fb";
const SEALED: &str = "71852c61c519d72fe7d4cd66222426ce63d3c3a5153c2e787c88500a2552d5351d4a0e698e8b2fffe7cdab11c82b2211627b703f56004c377d81b0a9afaba26dc789b46e41c6c9eb1dae4ab2fe4cd133058ebe93f177bf236b0070214673f7e5f17524b397f8fd2e8731dc7adb4d6f74a2dccb98bb0541fbca68d7804e39f34e5bf504f3354338db";
const REQUEST: u64 = 98305;

fn new_key() -> NewKey {
    NewKey {
        network: b"pond".to_vec(),
        scheme: Scheme::Ed25519,
        key: vec![7; 32],
    }
}

fn consent(account: u64) -> Consent {
    Consent {
        key: vec![8; 32],
        account,
        expires_at: u64::MAX,
        proof: vec![9; 64],
    }
}

fn asker() -> Asker {
    Asker {
        key: new_key(),
        secret: *b"M9XPT",
        seed: [1; 32],
    }
}

#[test]
fn the_exchange_is_the_one_the_readme_spells_out() {
    let asker = asker();
    let hello = asker.hello();
    assert_eq!(hex::encode(&hello), ASKING_HELLO);
    let code = Code::typed("001M-9XPT").unwrap();
    let sent = answer_drawn([2; 32], &code, &new_key(), REQUEST, &hello, &consent(18)).unwrap();
    assert_eq!(hex::encode(&sent.hello), ANSWERING_HELLO);
    assert_eq!(hex::encode(&sent.sealed), SEALED);
    let opened = asker.open(REQUEST, &sent.hello, &sent.sealed);
    assert_eq!(opened, Some(consent(18)));
}

#[test]
fn a_code_reads_as_it_is_shown_however_it_is_typed() {
    let code = asker().code(32 * 32 * 19 + 32 * 23 + 4).unwrap();
    assert_eq!(code.to_string(), "KQ4M-9XPT");
    for typed in ["KQ4M-9XPT", "kq4m9xpt", " kq4m 9xpt\n"] {
        assert!(Code::typed(typed) == Some(code.clone()), "{typed}");
    }
    assert!(Code::typed("oiL0-0000") == Code::typed("0110-0000"));
    for refused in ["", "KQ4M-9XP", "KQ4M-9XPTA", "KQ4M-9XPU", "KQ4M-9XP!"] {
        assert!(Code::typed(refused).is_none(), "{refused}");
    }
    assert!(
        asker().code(PLACES).is_none(),
        "3 letters name no such place"
    );
}

#[test]
fn a_new_device_draws_letters_a_person_can_type_back() {
    for place in [0, 1, PLACES - 1] {
        let code = Asker::new(new_key()).code(place).unwrap();
        let typed = Code::typed(&code.to_string()).unwrap();
        assert!(typed == code);
        assert_eq!(typed.place(), place);
    }
}

#[test]
fn an_answer_opens_only_for_the_letters_the_key_and_the_request_it_was_made_for() {
    let asker = Asker::new(new_key());
    let hello = asker.hello();
    let code = asker.code(5).unwrap();
    let opens = |code: &Code, key: &NewKey, request: u64| {
        let sent = answer(code, key, request, &hello, &consent(18)).unwrap();
        asker.open(5, &sent.hello, &sent.sealed)
    };
    assert_eq!(opens(&code, &new_key(), 5), Some(consent(18)));

    let mut misread = code.clone();
    misread.secret[4] = letter_of(u64::from(value_of(char::from(code.secret[4])).unwrap()) + 1);
    assert_eq!(opens(&misread, &new_key(), 5), None);
    assert_eq!(opens(&code, &new_key(), 5 + PLACES), None);
    for other in [
        NewKey {
            network: b"marsh".to_vec(),
            ..new_key()
        },
        NewKey {
            scheme: Scheme::MlDsa65,
            ..new_key()
        },
        NewKey {
            key: vec![6; 32],
            ..new_key()
        },
    ] {
        assert_eq!(opens(&code, &other, 5), None, "{other:?}");
    }
}

#[test]
fn a_device_opens_the_answer_that_fits_after_any_number_that_do_not() {
    let asker = Asker::new(new_key());
    let hello = asker.hello();
    let right = asker.code(5).unwrap();
    let guess = Code::typed("0050-0000").unwrap();
    for _ in 0..3 {
        let sent = answer(&guess, &new_key(), 5, &hello, &consent(66)).unwrap();
        assert_eq!(asker.open(5, &sent.hello, &sent.sealed), None);
    }
    assert_eq!(asker.open(5, b"", b""), None);
    assert_eq!(asker.open(5, &hello, b"its own hello sent back"), None);
    let sent = answer(&right, &new_key(), 5, &hello, &consent(18)).unwrap();
    assert_eq!(asker.open(5, &sent.hello, &sent.sealed), Some(consent(18)));
}

#[test]
fn a_hello_of_no_exchange_is_not_answered() {
    let code = Code::typed("0050-0000").unwrap();
    for hello in [&b""[..], &[0x41; 32], &[0x42; 33]] {
        assert_eq!(answer(&code, &new_key(), 5, hello, &consent(18)), None);
    }
}

#[test]
fn a_fingerprint_is_two_groups_a_person_compares() {
    assert_eq!(fingerprint(&[7; 32]), "4BB0 6F8E");
}
