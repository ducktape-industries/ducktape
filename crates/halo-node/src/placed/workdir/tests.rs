// A workdir's reach: inside the placement's folder with Workdir alone, its secrets left out and no
// link leading out of it, and anywhere once the placement grants Shell.
use std::os::unix::fs::symlink;

use super::*;

fn folder() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn read_at(dir: &Path, reach: Reach, path: &str) -> Result<Contents, Refusal> {
    let ask = WorkdirAsk::Read { path: path.into() };
    answered(dir, reach, 1, ask).map(|answer| abi::decode(&answer).unwrap())
}

#[test]
fn a_path_inside_the_folder_is_written_and_read() {
    let dir = folder();
    let write = WorkdirAsk::Write {
        path: "a/b.txt".into(),
        bytes: b"hi".to_vec(),
    };
    answered(dir.path(), Reach::Folder, 1, write).unwrap();
    let read = read_at(dir.path(), Reach::Folder, "./a/b.txt").unwrap();
    assert_eq!(read.bytes, b"hi".to_vec());
}

#[test]
fn a_path_that_leaves_the_folder_or_enters_its_secrets_is_refused_without_shell() {
    let dir = folder();
    for path in [
        "/etc/hostname",
        "../x",
        "a/../../x",
        "secrets/key",
        "./secrets/key",
    ] {
        let refused = read_at(dir.path(), Reach::Folder, path).unwrap_err();
        assert_eq!(refused.reason, reason::UNAUTHORIZED, "{path}");
    }
}

#[test]
fn a_link_leading_out_of_the_folder_is_refused_without_shell() {
    let dir = folder();
    let away = folder();
    fs::write(away.path().join("x"), b"far").unwrap();
    symlink(away.path(), dir.path().join("out")).unwrap();
    let refused = read_at(dir.path(), Reach::Folder, "out/x").unwrap_err();
    assert_eq!(refused.reason, reason::UNAUTHORIZED);
    let write = WorkdirAsk::Write {
        path: "out/y".into(),
        bytes: Vec::new(),
    };
    let refused = answered(dir.path(), Reach::Folder, 1, write).unwrap_err();
    assert_eq!(refused.reason, reason::UNAUTHORIZED);
    assert!(!away.path().join("y").exists());
}

#[test]
fn shell_reaches_a_path_outside_the_folder() {
    let dir = folder();
    let away = folder();
    fs::write(away.path().join("x"), b"far").unwrap();
    let path = away.path().join("x").display().to_string();
    let read = read_at(dir.path(), Reach::Anywhere, &path).unwrap();
    assert_eq!(read.bytes, b"far".to_vec());
}

#[test]
fn a_walk_of_the_folder_leaves_its_secrets_out() {
    let dir = folder();
    fs::create_dir_all(dir.path().join(SECRETS)).unwrap();
    fs::write(dir.path().join(SECRETS).join("key"), b"k").unwrap();
    fs::write(dir.path().join("kept"), b"v").unwrap();
    let walk = WorkdirAsk::Walk {
        path: None,
        glob: None,
        after: None,
        limit: 10,
    };
    let answer = answered(dir.path(), Reach::Folder, 1, walk).unwrap();
    let walked: Walked = abi::decode(&answer).unwrap();
    let paths: Vec<String> = walked.files.into_iter().map(|found| found.path).collect();
    assert_eq!(paths, vec![dir.path().join("kept").display().to_string()]);
}

#[test]
fn shell_is_the_grant_that_reaches_anywhere() {
    assert_eq!(Reach::of(&[Capability::Workdir]), Reach::Folder);
    assert_eq!(
        Reach::of(&[Capability::Workdir, Capability::Shell]),
        Reach::Anywhere
    );
}
