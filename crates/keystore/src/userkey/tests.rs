use super::*;

const V1_SEVEN: &str = "ducktape-user-key-v1:oaGhoaGhoaGhoaGhoaGhoQAAAQADAAAAAQAAALKysrKysrKysrKysrKysrKy\
     srKysrKysupKbGPinFIKvvVQexMuxfmVR3auvr57kkIe6mkURtIs-WYt2Z5Ws4TMsmxhtzpnlBqRi2VR\
     UEmVhQ-Q-_HPf4sbBBeGxf-D0HioE8ivI0Fe";

const QUICK: Cost = Cost {
    kib: 8_192,
    passes: 1,
    lanes: 1,
};

fn quick(kind: Kind, seed: u8, password: &str) -> String {
    sealed_with(
        kind,
        &[seed; SEED],
        password,
        &[0xA1; SALT],
        &[0xB2; NONCE],
        QUICK,
    )
    .unwrap()
}

fn edited(line: &str, edit: impl FnOnce(&mut Vec<u8>)) -> String {
    let mut blob = B64.decode(line.strip_prefix(LINE).unwrap()).unwrap();
    edit(&mut blob);
    format!("{LINE}{}", B64.encode(blob))
}

fn opens(line: &str, password: &str) -> Result<Vec<u8>, String> {
    open_user_key(line, password).map(|key| key.public_key())
}

#[test]
fn a_line_sealed_before_schemes_were_named_opens_as_its_ed25519_key() {
    let expected = Kind::Ed25519.signer(&[7; SEED]).public_key();
    let read = parsed(V1_SEVEN).unwrap();
    assert_eq!(
        (read.kind, &read.pubkey, read.cost),
        (Kind::Ed25519, &expected, DEFAULT_COST)
    );
    assert_eq!(opens(V1_SEVEN, "correct horse"), Ok(expected));
    assert_eq!(opens(V1_SEVEN, "wrong"), Err(WRONG_PASSWORD.into()));
    let relabelled = V1_SEVEN.replacen("v1", "v2", 1);
    assert!(parsed(&relabelled).is_err());
}

#[test]
fn a_sealed_line_names_its_scheme_and_key_and_opens_under_its_password_alone() {
    for kind in Kind::ALL {
        let expected = kind.signer(&[7; SEED]).public_key();
        let line = quick(kind, 7, "correct horse");
        let read = parsed(&line).unwrap();
        assert_eq!((read.kind, &read.pubkey), (kind, &expected));
        assert_eq!(opens(&line, "correct horse"), Ok(expected));
        assert_eq!(opens(&line, "wrong"), Err(WRONG_PASSWORD.into()));
    }
}

#[test]
fn the_line_keeps_its_byte_layout() {
    let line = quick(Kind::Ed25519, 7, "correct horse");
    let blob = B64.decode(line.strip_prefix(LINE).unwrap()).unwrap();
    assert_eq!(blob.len(), 133);
    assert_eq!(blob[0], 0);
    assert_eq!(&blob[1..17], &[0xA1; 16]);
    assert_eq!(blob[17..21], 8_192u32.to_le_bytes());
    assert_eq!(blob[21..25], 1u32.to_le_bytes());
    assert_eq!(blob[25..29], 1u32.to_le_bytes());
    assert_eq!(&blob[29..53], &[0xB2; 24]);
    assert_eq!(
        &blob[101..],
        Kind::Ed25519.signer(&[7; SEED]).public_key().as_slice()
    );
}

#[test]
fn a_line_whose_scheme_key_or_seal_was_changed_does_not_open() {
    let line = quick(Kind::Ed25519, 7, "correct horse");
    let other = Kind::Ed25519.signer(&[8; SEED]).public_key();
    let swapped = edited(&line, |blob| blob[101..].copy_from_slice(&other));
    let flipped = edited(&line, |blob| blob[100] ^= 1);
    for changed in [swapped, flipped] {
        assert_eq!(opens(&changed, "correct horse"), Err(WRONG_PASSWORD.into()));
    }
    let renamed = edited(&line, |blob| blob[0] = KeyScheme::MlDsa65.tag());
    let unknown = edited(&line, |blob| blob[0] = 99);
    let cut = edited(&line, |blob| blob.truncate(60));
    for unread in [renamed, unknown, cut] {
        assert!(parsed(&unread).is_err());
    }
}

#[test]
fn a_cost_no_device_should_pay_is_refused_before_it_is_paid() {
    let line = quick(Kind::Ed25519, 7, "correct horse");
    let costing = |kib, passes, lanes| {
        let cost = Cost { kib, passes, lanes };
        parsed(&edited(&line, |blob| {
            blob[17..29].copy_from_slice(&cost.encode())
        }))
    };
    for (kib, passes, lanes) in [
        (u32::MAX, 3, 1),
        (8_191, 3, 1),
        (65_536, 0, 1),
        (65_536, 65, 1),
        (65_536, 3, 0),
        (65_536, 3, 9),
    ] {
        assert!(costing(kib, passes, lanes).is_err());
    }
    assert!(costing(8_192, 1, 1).is_ok());
    assert!(costing(1_048_576, 64, 8).is_ok());
}

#[test]
fn a_minted_key_comes_back_from_its_words_under_its_own_scheme() {
    let dir = tempfile::tempdir().unwrap();
    for kind in Kind::ALL {
        let minted = dir.path().join(format!("{kind}.key"));
        let (words, key) = mint_user_key(&minted, kind, "password-123").unwrap();
        assert_eq!(words.split_whitespace().count(), 24);
        assert_eq!(key.scheme(), kind.scheme());
        let path = dir.path().join(format!("{kind}-again.key"));
        let restored = restore_user_key_at(&path, kind, &words, "another-password").unwrap();
        assert_eq!(restored.public_key(), key.public_key());
        let opened = open_user_key_at(&path, "another-password").unwrap();
        assert_eq!(opened.public_key(), key.public_key());
        assert!(open_user_key_at(&path, "password-123").is_err());
    }
    let short = dir.path().join("short.key");
    assert!(mint_user_key(&short, Kind::MlDsa65, "pw").is_err());
    assert!(!short.exists());
}

#[test]
fn a_key_that_does_not_reopen_is_refused_and_not_left_behind() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("user.key");
    let line = quick(Kind::Ed25519, 7, "correct horse");
    let public = parsed(&line).unwrap().pubkey;
    write_user_key_new(&path, &line).unwrap();
    assert!(reopened(&path, "correct horse", &public).is_ok());
    std::fs::write(&path, edited(&line, |blob| blob[100] ^= 1)).unwrap();
    let why = reopened(&path, "correct horse", &public).err().unwrap();
    assert!(why.contains("not a wrong password"), "{why}");
    assert!(!path.exists());
}

#[test]
fn only_a_file_that_reads_is_called_encrypted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("user.key");
    assert_eq!(key_file_state(&path), KeyFileState::Absent);
    for line in [V1_SEVEN.to_owned(), quick(Kind::MlDsa65, 8, "pw")] {
        std::fs::write(&path, line).unwrap();
        assert_eq!(key_file_state(&path), KeyFileState::Encrypted);
    }
    for line in ["", "plaintext-key", "ducktape-user-key-v2:not-base64!!"] {
        std::fs::write(&path, line).unwrap();
        assert_eq!(key_file_state(&path), KeyFileState::Unreadable);
    }
}

const TWELVE: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";
const TWENTY_FOUR: &str = "legal winner thank year wave sausage worth useful \
                           legal winner thank year wave sausage worth useful \
                           legal winner thank year wave sausage worth title";

#[test]
fn the_same_words_give_the_same_seed_for_good() {
    assert_eq!(*seed_of_mnemonic(TWENTY_FOUR).unwrap(), [0x7f; SEED]);
    let derived = [
        0x61, 0x86, 0xd1, 0x41, 0x10, 0x4b, 0xb7, 0xf4, 0xa2, 0x98, 0x1a, 0xeb, 0x29, 0xfe, 0xa6,
        0x74, 0xab, 0x39, 0xd8, 0x26, 0x8e, 0xbf, 0xe2, 0x1e, 0x34, 0x00, 0x88, 0xa0, 0x0f, 0xc2,
        0x2a, 0x4a,
    ];
    assert_eq!(*seed_of_mnemonic(TWELVE).unwrap(), derived);
}

#[test]
fn the_same_words_open_what_was_sealed_to_them_for_good_under_any_password() {
    let dir = tempfile::tempdir().unwrap();
    let expected = [
        0x0e, 0xa1, 0x67, 0xff, 0xf2, 0xd5, 0xa4, 0x6f, 0x25, 0x56, 0x4c, 0x3e, 0xae, 0xad, 0xcf,
        0xf7, 0xf0, 0x08, 0x6e, 0xc3, 0xa4, 0x5f, 0x87, 0xd1, 0x98, 0xfc, 0xd6, 0xe9, 0x0b, 0x70,
        0xbc, 0x65,
    ];
    for (name, password) in [
        ("one.key", "correct horse"),
        ("other.key", "battery staple"),
    ] {
        let path = dir.path().join(name);
        restore_user_key_at(&path, Kind::MlDsa65, TWENTY_FOUR, password).unwrap();
        let secret = recipient_secret_at(&path, password).unwrap();
        assert_eq!(*secret, expected);
        assert!(recipient_secret_at(&path, "wrong password").is_err());
    }
}

#[test]
fn a_seed_that_12_words_made_is_the_same_seed_written_as_24() {
    let seed = seed_of_mnemonic(TWELVE).unwrap();
    let written = mnemonic_of_seed(&seed);
    assert_eq!(written.split_whitespace().count(), 24);
    assert_eq!(seed_of_mnemonic(&written).unwrap(), seed);
}

#[test]
fn new_words_are_12_and_drawn_anew_each_time() {
    let (one, other) = (new_words(), new_words());
    assert_eq!(one.split_whitespace().count(), 12);
    let (one, other) = (seed_of_mnemonic(&one), seed_of_mnemonic(&other));
    assert_ne!(one.unwrap(), other.unwrap());
}

#[test]
fn words_of_any_other_length_are_refused_by_their_count() {
    let fifteen_that_bip39_takes = "legal winner thank year wave sausage worth useful \
                                    legal winner thank year wave sausage wise";
    for (words, count) in [(fifteen_that_bip39_takes, 15), ("legal winner", 2), ("", 0)] {
        let refused = seed_of_mnemonic(words).unwrap_err();
        let said = format!("a key's words are 12 or 24, and {count} were given");
        assert_eq!(refused, said);
    }
}

#[test]
fn a_flipped_word_is_refused() {
    let words = mnemonic_of_seed(&[7; SEED]);
    assert_eq!(*seed_of_mnemonic(&words).unwrap(), [7; SEED]);
    let list = bip39::Language::English.word_list();
    let mut parts: Vec<&str> = words.split_whitespace().collect();
    let first = bip39::Language::English.find_word(parts[0]).unwrap() as usize;
    parts[0] = list[(first + 1) % list.len()];
    assert!(seed_of_mnemonic(&parts.join(" ")).is_err());
}

#[test]
fn a_key_file_is_written_once_and_for_its_owner() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("user.key");
    write_user_key_new(&path, "first").unwrap();
    assert!(write_user_key_new(&path, "second").is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "first");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
