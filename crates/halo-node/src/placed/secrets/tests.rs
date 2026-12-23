use std::os::unix::fs::PermissionsExt as _;

use abi::role::halo::SecretAsk;
use commonware_codec::{Copying, DecodeExt as _, Encode as _};
use commonware_cryptography::ed25519::{PrivateKey, Signature};
use commonware_cryptography::{Signer as _, Verifier as _};

fn node() -> PrivateKey {
    PrivateKey::from_seed(5)
}

fn ask(folder: &std::path::Path, ask: SecretAsk) -> Result<Vec<u8>, abi::Refusal> {
    let node = super::NodeKey::new(&node(), "model", &[]);
    super::answered(&folder.join(super::SECRETS), &node, ask)
}

#[test]
fn a_secret_put_reads_back_whole_private_and_an_unput_one_reads_as_none() {
    let folder = tempfile::tempdir().unwrap();
    let get = |name: &str| SecretAsk::Get { name: name.into() };
    let none: Option<Vec<u8>> = abi::decode(&ask(folder.path(), get("accounts")).unwrap()).unwrap();
    assert_eq!(none, None);
    for value in [b"first".to_vec(), b"second, longer".to_vec()] {
        let put = SecretAsk::Put {
            name: "accounts".into(),
            value: value.clone(),
        };
        assert_eq!(ask(folder.path(), put).unwrap(), Vec::<u8>::new());
        let read: Option<Vec<u8>> =
            abi::decode(&ask(folder.path(), get("accounts")).unwrap()).unwrap();
        assert_eq!(read, Some(value));
    }
    let dir = folder.path().join("secrets");
    let mode = |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode();
    assert_eq!(mode(&dir) & 0o777, 0o700);
    assert_eq!(mode(&dir.join("accounts")) & 0o777, 0o600);
    assert!(!dir.join(".accounts.new").exists());
}

#[test]
fn a_removed_secret_reads_as_none_and_removing_one_not_kept_is_no_error() {
    let folder = tempfile::tempdir().unwrap();
    let put = SecretAsk::Put {
        name: "github".into(),
        value: b"token".to_vec(),
    };
    ask(folder.path(), put).unwrap();
    let remove = || SecretAsk::Remove {
        name: "github".into(),
    };
    assert_eq!(ask(folder.path(), remove()).unwrap(), Vec::<u8>::new());
    let get = SecretAsk::Get {
        name: "github".into(),
    };
    let gone: Option<Vec<u8>> = abi::decode(&ask(folder.path(), get).unwrap()).unwrap();
    assert_eq!(gone, None);
    assert_eq!(ask(folder.path(), remove()).unwrap(), Vec::<u8>::new());
    let outside = SecretAsk::Remove {
        name: "../accounts".into(),
    };
    assert_eq!(
        ask(folder.path(), outside).unwrap_err().reason,
        abi::reason::INVALID_INPUT
    );
}

#[test]
fn a_name_that_could_leave_the_folder_or_hide_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    for name in ["", "../key", "a/b", ".hidden", "nul\0"] {
        let refused = ask(folder.path(), SecretAsk::Get { name: name.into() });
        assert_eq!(
            refused.unwrap_err().reason,
            abi::reason::INVALID_INPUT,
            "{name:?}"
        );
    }
    assert!(!folder.path().join("secrets").exists());
}

#[test]
fn a_value_sealed_to_this_node_opens_for_the_program_it_names_alone() {
    let mut public = [0; delivery::KEY];
    public.copy_from_slice(&node().public_key().encode());
    let recipient = delivery::node_recipient(&public).unwrap();
    let seeds = delivery::Seeds {
        ephemeral: [1; delivery::KEY],
        file_key: [2; delivery::FILE_KEY],
        nonce: [3; delivery::PAYLOAD_NONCE],
    };
    let sealed = |program: &str| {
        let value = abi::encode(&(program.to_owned(), b"accounts".to_vec()));
        delivery::seal(recipient, &seeds, &value).unwrap()
    };
    let folder = tempfile::tempdir().unwrap();
    let open = |sealed| ask(folder.path(), SecretAsk::Open { sealed });
    let opened: Vec<u8> = abi::decode(&open(sealed("model")).unwrap()).unwrap();
    assert_eq!(opened, b"accounts");
    let theirs = open(sealed("other")).unwrap_err();
    assert_eq!(
        theirs.reason,
        abi::reason::UNAUTHORIZED,
        "{}",
        theirs.sentence
    );
    let garbled = open(b"not sealed".to_vec()).unwrap_err();
    assert_eq!(
        garbled.reason,
        abi::reason::INVALID_INPUT,
        "{}",
        garbled.sentence
    );
    assert!(
        !folder.path().join("secrets").exists(),
        "opening keeps nothing"
    );
}

#[test]
fn a_value_sealed_to_a_recipient_opens_with_its_key_alone() {
    let folder = tempfile::tempdir().unwrap();
    let device = delivery::Pending::from_seed([7; delivery::KEY]);
    let seal = SecretAsk::Seal {
        to: device.recipient().to_vec(),
        plain: b"answer".to_vec(),
    };
    let file: Vec<u8> = abi::decode(&ask(folder.path(), seal).unwrap()).unwrap();
    let other = delivery::Pending::from_seed([8; delivery::KEY]);
    assert!(other.accept(&file).is_err());
    assert_eq!(device.accept(&file).unwrap(), b"answer".to_vec());

    let short = SecretAsk::Seal {
        to: vec![1; 31],
        plain: Vec::new(),
    };
    let refused = ask(folder.path(), short).unwrap_err();
    assert_eq!(refused.reason, abi::reason::INVALID_INPUT);
}

#[test]
fn a_made_secret_is_made_once_and_every_later_making_answers_it() {
    let folder = tempfile::tempdir().unwrap();
    let make = |name: &str| SecretAsk::Make {
        name: name.into(),
        len: 32,
    };
    let first: Vec<u8> = abi::decode(&ask(folder.path(), make("exit-key")).unwrap()).unwrap();
    let again: Vec<u8> = abi::decode(&ask(folder.path(), make("exit-key")).unwrap()).unwrap();
    assert_eq!(first.len(), 32);
    assert_eq!(first, again);
    let other: Vec<u8> = abi::decode(&ask(folder.path(), make("hy2-key")).unwrap()).unwrap();
    assert_ne!(first, other);
    let put = SecretAsk::Put {
        name: "given".into(),
        value: b"owner's".to_vec(),
    };
    ask(folder.path(), put).unwrap();
    let given: Vec<u8> = abi::decode(&ask(folder.path(), make("given")).unwrap()).unwrap();
    assert_eq!(given, b"owner's");
    let left: Vec<String> = std::fs::read_dir(folder.path().join("secrets"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let mut left = left;
    left.sort();
    assert_eq!(left, ["exit-key", "given", "hy2-key"]);
}

#[test]
fn random_bytes_are_fresh_at_every_ask_and_kept_nowhere() {
    let folder = tempfile::tempdir().unwrap();
    let random = || -> Vec<u8> {
        abi::decode(&ask(folder.path(), SecretAsk::Random { len: 32 }).unwrap()).unwrap()
    };
    let first = random();
    let again = random();
    assert_eq!(first.len(), 32);
    assert_ne!(first, again);
    assert!(!folder.path().join("secrets").exists());
}

#[test]
fn a_signature_is_the_halo_key_over_the_placed_programs_own_view_statement() {
    let folder = tempfile::tempdir().unwrap();
    let sign = SecretAsk::Sign {
        purpose: "device-entry/v1".into(),
        message: vec![1, 2, 3],
    };
    let signature: Vec<u8> = abi::decode(&ask(folder.path(), sign).unwrap()).unwrap();
    let signature = Signature::decode(Copying(&signature[..])).unwrap();
    let key = node().public_key();
    let signs_for = |program: &str| {
        let statement = abi::view_sign::statement(program, "device-entry/v1", &[1, 2, 3]);
        key.verify(abi::view_sign::VIEW_SIGN.as_bytes(), &statement, &signature)
    };
    assert!(signs_for("model"));
    assert!(!signs_for("files"));
}

#[test]
fn a_value_sealed_for_a_name_the_program_had_before_a_rename_opens_for_it() {
    let mut public = [0; delivery::KEY];
    public.copy_from_slice(&node().public_key().encode());
    let recipient = delivery::node_recipient(&public).unwrap();
    let seeds = delivery::Seeds {
        ephemeral: [1; delivery::KEY],
        file_key: [2; delivery::FILE_KEY],
        nonce: [3; delivery::PAYLOAD_NONCE],
    };
    let sealed = |program: &str| {
        let value = abi::encode(&(program.to_owned(), b"key".to_vec()));
        delivery::seal(recipient, &seeds, &value).unwrap()
    };
    let renamed = super::NodeKey::new(&node(), "o/rank", &["rank".to_owned()]);
    for name in ["rank", "o/rank"] {
        let opened: Vec<u8> = abi::decode(&renamed.open(&sealed(name)).unwrap()).unwrap();
        assert_eq!(opened, b"key");
    }
    let theirs = renamed.open(&sealed("model")).unwrap_err();
    assert_eq!(
        theirs.reason,
        abi::reason::UNAUTHORIZED,
        "{}",
        theirs.sentence
    );
}

#[test]
fn a_key_is_made_once_and_answers_its_public_half_while_no_secret_ask_reads_its_seed() {
    let folder = tempfile::tempdir().unwrap();
    let key = |name: &str| -> Vec<u8> {
        let made = ask(folder.path(), SecretAsk::Key { name: name.into() }).unwrap();
        abi::decode(&made).unwrap()
    };
    let first = key("reader-185");
    assert_eq!(first.len(), 32);
    assert_eq!(key("reader-185"), first);
    assert_ne!(key("reader-186"), first);
    let get = SecretAsk::Get {
        name: "reader-185".into(),
    };
    let unread: Option<Vec<u8>> = abi::decode(&ask(folder.path(), get).unwrap()).unwrap();
    assert_eq!(unread, None);
    let hidden = ask(
        folder.path(),
        SecretAsk::Get {
            name: ".keys".into(),
        },
    );
    assert_eq!(hidden.unwrap_err().reason, abi::reason::INVALID_INPUT);
    let keys = folder.path().join("secrets").join(".keys");
    let kept = super::kept_key(&keys, "reader-185").unwrap();
    assert_eq!(kept.public_key().as_ref().to_vec(), first);
    let unknown = super::kept_key(&keys, "reader-187").unwrap_err();
    assert_eq!(unknown.reason, abi::reason::NOT_FOUND);
}
