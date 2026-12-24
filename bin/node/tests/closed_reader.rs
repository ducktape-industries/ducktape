//! A command whose reader has gone, as `ducktape … | head` leaves it, ends and says nothing of it.
use std::process::Command;

#[test]
fn a_command_ends_in_silence_once_its_reader_has_closed() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let ended = Command::new(env!("CARGO_BIN_EXE_ducktape"))
        .arg("version")
        .stdout(writer)
        .output()
        .unwrap();
    assert!(ended.status.success(), "{ended:?}");
    assert_eq!(String::from_utf8(ended.stderr).unwrap(), "");
}
