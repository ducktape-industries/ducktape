//! A node starts its own program to keep each command its halo runs. On a Mac that file is named
//! `ducktape`, as the command lent to a shell is, and it carries that shell's env.
use std::process::Command;

const DUCKTAPE: &str = env!("CARGO_BIN_EXE_ducktape");
const WORKSPACE: &str = "DUCKTAPE_WORKSPACE";

#[test]
fn a_keeper_named_as_the_command_it_lends_keeps_its_command_to_its_end() {
    let folder = tempfile::tempdir().unwrap();
    let asks = folder.path().join("asks");
    std::fs::create_dir(&asks).unwrap();
    let handed = r#"exec 3>"$1/keeper.lock" 4<>"$1/stop"
exec "$0" keep "$1" answer -- /bin/sh -c 'echo kept; exit 7'"#;
    let keeper = Command::new("/bin/sh")
        .args(["-c", handed, DUCKTAPE])
        .arg(folder.path())
        .env(WORKSPACE, &asks)
        .output()
        .unwrap();
    let end = std::fs::read(folder.path().join("end"));
    let end = end.unwrap_or_else(|error| panic!("{error}: {keeper:?}"));
    let end: serde_json::Value = serde_json::from_slice(&end).unwrap();
    assert_eq!(end["Exited"]["code"], 7, "{end}");
    let said = std::fs::read_to_string(folder.path().join("stdout")).unwrap();
    assert_eq!(said, "kept\n");
}

#[test]
fn the_ducktape_lent_to_a_command_answers_its_own_verbs() {
    let folder = tempfile::tempdir().unwrap();
    let lent = folder.path().join("ducktape");
    std::os::unix::fs::symlink(DUCKTAPE, &lent).unwrap();
    let asked = Command::new(lent)
        .arg("left")
        .env(WORKSPACE, folder.path())
        .output()
        .unwrap();
    let said = String::from_utf8(asked.stderr).unwrap();
    let lent = said.starts_with("ducktape: the command's end cannot be waited on");
    assert!(lent, "{said}");
}
