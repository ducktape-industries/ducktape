// A dialogue with a kept command from both ends: what the halo writes the command reads whole and in
// turn, and what it says is read as it comes, again from any byte, across halos and past its end.
use std::io::Read as _;
use std::os::fd::OwnedFd;
use std::process::Command;
use std::thread::JoinHandle;

use super::super::compute::keep::Keeping;
use super::*;

fn kept(folder: &Path, argv: &[&str]) -> JoinHandle<()> {
    let handed = keep::handed(folder).unwrap();
    made(folder).unwrap();
    let mut run = Command::new(argv[0]);
    run.args(&argv[1..]);
    let (mut started, report) = io::pipe().unwrap();
    let report = Some(OwnedFd::from(report));
    let folder = folder.to_owned();
    let keeper = std::thread::spawn(move || {
        keep::kept(&folder, &Keeping::Dialogue, vec![run], handed, report).unwrap();
    });
    started.read_to_end(&mut Vec::new()).unwrap();
    keeper
}

#[tokio::test]
async fn a_command_is_written_to_and_read_as_it_speaks_by_one_halo_after_another() {
    let dir = tempfile::tempdir().unwrap();
    let keeper = kept(dir.path(), &["/bin/cat"]);
    let first = Dialogue::opened(dir.path()).unwrap();
    first.write(b"one\n".to_vec()).await.unwrap();
    assert_eq!(first.said(0).await.unwrap(), b"one\n");
    drop(first);
    let next = Dialogue::opened(dir.path()).unwrap();
    assert_eq!(next.said(0).await.unwrap(), b"one\n");
    next.write(b"two\n".to_vec()).await.unwrap();
    assert_eq!(next.said(4).await.unwrap(), b"two\n");
    assert!(next.past(8).await.unwrap().is_empty());
    keep::stop(dir.path()).unwrap();
    keeper.join().unwrap();
    assert_eq!(next.past(0).await.unwrap(), b"one\ntwo\n");
    let unread = next.write(b"three\n".to_vec()).await;
    assert!(
        unread.is_err(),
        "nothing reads a command's input once it is gone"
    );
}

#[tokio::test]
async fn what_is_there_is_read_while_another_waits_for_what_comes() {
    let dir = tempfile::tempdir().unwrap();
    let keeper = kept(dir.path(), &["/bin/cat"]);
    let dialogue = Dialogue::opened(dir.path()).unwrap();
    dialogue.write(b"one\n".to_vec()).await.unwrap();
    assert_eq!(dialogue.said(0).await.unwrap(), b"one\n");
    let meanwhile = async {
        tokio::task::yield_now().await;
        while dialogue.told.try_lock().is_ok() {
            tokio::task::yield_now().await;
        }
        assert_eq!(dialogue.said(0).await.unwrap(), b"one\n");
        dialogue.write(b"two\n".to_vec()).await.unwrap();
    };
    let (waited, ()) = tokio::join!(dialogue.said(4), meanwhile);
    assert_eq!(waited.unwrap(), b"two\n");
    keep::stop(dir.path()).unwrap();
    keeper.join().unwrap();
}

#[tokio::test]
async fn what_is_written_at_once_is_read_whole_and_one_after_the_other() {
    const EACH: usize = 1 << 20;
    let dir = tempfile::tempdir().unwrap();
    let keeper = kept(dir.path(), &["/bin/cat"]);
    let dialogue = Dialogue::opened(dir.path()).unwrap();
    let (one, other) = tokio::join!(
        dialogue.write(vec![b'a'; EACH]),
        dialogue.write(vec![b'b'; EACH])
    );
    one.and(other).unwrap();
    let mut said = Vec::new();
    while said.len() < 2 * EACH {
        said.extend(dialogue.said(said.len() as u64).await.unwrap());
    }
    keep::stop(dir.path()).unwrap();
    keeper.join().unwrap();
    let turns = said.chunk_by(|one, next| one == next).map(<[u8]>::len);
    assert_eq!(turns.collect::<Vec<_>>(), [EACH, EACH]);
}

#[tokio::test]
async fn what_a_command_said_last_is_read_once_it_ended_and_its_errors_lie_apart() {
    let dir = tempfile::tempdir().unwrap();
    let speaks = ["/bin/sh", "-c", "printf last; echo err >&2; exit 3"];
    kept(dir.path(), &speaks).join().unwrap();
    let dialogue = Dialogue::opened(dir.path()).unwrap();
    assert_eq!(dialogue.said(0).await.unwrap(), b"last");
    let (out, err) = keep::answered(dir.path()).unwrap();
    assert_eq!((out.as_slice(), err.as_slice()), (&b""[..], &b"err\n"[..]));
}
