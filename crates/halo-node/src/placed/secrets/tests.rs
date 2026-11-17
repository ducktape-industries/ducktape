use std::os::unix::fs::PermissionsExt as _;

use abi::role::halo::SecretAsk;
use commonware_codec::Encode as _;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;

fn node() -> PrivateKey {
    PrivateKey::from_seed(5)
}

fn ask(folder: &std::path::Path, ask: SecretAsk) -> Result<Vec<u8>, abi::Refusal> {
    let opener = super::Opener::new(&node(), "model");
    super::answered(&folder.join(super::SECRETS), &opener, ask)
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
