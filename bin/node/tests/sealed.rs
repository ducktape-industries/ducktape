//! `ducktape seal`, `wallet recipient` and `open`, run as a person runs them: what one seals only its
//! node or its wallet opens, and the value stands in no argument and in no file others read.
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use abi::role::halo::{Bound, Sealed};
use commonware_codec::Encode as _;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use delivery::Seeds;

fn ducktape(workspace: &Path, args: &[&str], stdin: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ducktape"))
        .arg("--workspace")
        .arg(workspace)
        .args(args)
        .env("DUCKTAPE_PASSWORD", "correct horse")
        .env_remove("DUCKTAPE_USER_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(stdin);
    child.wait_with_output().unwrap()
}

fn said(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn why(output: Output) -> String {
    assert!(!output.status.success(), "{output:?}");
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn a_value_is_sealed_as_the_node_opens_it_and_a_trailing_line_break_is_told() {
    let home = tempfile::tempdir().unwrap();
    let node = PrivateKey::from_seed(5);
    let public = hex::encode(node.public_key());
    let sealed = ducktape(
        home.path(),
        &["seal", "model", &public, "15/key"],
        b"token\n",
    );
    assert!(String::from_utf8_lossy(&sealed.stderr).contains("line break"));
    let seed: [u8; delivery::KEY] = node.encode()[..].try_into().unwrap();
    let file = hex::decode(said(sealed)).unwrap();
    let inside: Sealed = abi::decode(&delivery::open_as_node(&seed, &file).unwrap()).unwrap();
    assert_eq!(inside.program, "model");
    let bound: Bound = abi::decode(&inside.value).unwrap();
    assert_eq!(bound.value_for("15/key"), Some(b"token\n".to_vec()));
    assert!(why(ducktape(home.path(), &["seal", "model", &public], b"")).contains("no value"));
}

#[test]
fn what_is_sealed_to_a_wallet_that_wallet_alone_opens() {
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| ducktape(home.path(), args, b"");
    said(run(&["wallet", "new", "ada"]));
    let recipient = said(run(&["wallet", "recipient"]));
    assert_eq!(said(run(&["wallet", "recipient"])), recipient);
    let key: [u8; delivery::KEY] = hex::decode(&recipient).unwrap().try_into().unwrap();
    let seeds = Seeds::of(&[9; Seeds::DRAWN]);
    let sealed = hex::encode(delivery::seal(key, &seeds, b"token").unwrap());
    assert_eq!(said(run(&["open", &sealed])), "token");

    let file = home.path().join("token");
    let to = file.to_str().unwrap();
    said(ducktape(
        home.path(),
        &["open", "--to", to],
        sealed.as_bytes(),
    ));
    assert_eq!(std::fs::read(&file).unwrap(), b"token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    why(run(&["open", &sealed, "--to", to]));

    said(run(&["wallet", "new", "bob"]));
    said(run(&["wallet", "use", "bob"]));
    assert_ne!(said(run(&["wallet", "recipient"])), recipient);
    assert!(why(run(&["open", &sealed])).contains("not sealed to this key"));
}
