use std::collections::BTreeSet;

use abi::role::egress::{
    Contents, Ended, ProcessAsk, SecretAsk, Started, Stopped, Waited, Walked, WorkdirAsk,
};

use super::{Local, Settings};

const SERVICE: &str = "harness-extension-local";

async fn set_up(home: &std::path::Path) -> (Local, std::path::PathBuf) {
    let dir = home.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let local = Local::at(home);
    let settings = Settings {
        dir: dir.clone(),
        manager: 7,
        agents: vec![8],
    };
    local.set(SERVICE, Some(&settings)).await.unwrap();
    (local, dir)
}

async fn process<T: borsh::BorshDeserialize>(local: &Local, id: u64, ask: ProcessAsk) -> T {
    let answer = local
        .process(SERVICE, id, &abi::encode(&ask))
        .await
        .unwrap();
    abi::decode(&answer).unwrap()
}

async fn workdir<T: borsh::BorshDeserialize>(local: &Local, ask: WorkdirAsk) -> T {
    let answer = local.workdir(SERVICE, 1, &abi::encode(&ask)).await.unwrap();
    abi::decode(&answer).unwrap()
}

fn bash(command: &str) -> Vec<String> {
    vec!["bash".to_owned(), "-c".to_owned(), command.to_owned()]
}

#[tokio::test]
async fn settings_read_back_list_the_service_and_are_not_the_endpoints_to_write() {
    let home = tempfile::tempdir().unwrap();
    let (local, dir) = set_up(home.path()).await;
    let read = local.settings(SERVICE).await.unwrap().unwrap();
    assert_eq!(read.dir, dir);
    assert_eq!(local.served(), [SERVICE]);
    let put = SecretAsk::Put {
        name: "settings".to_owned(),
        value: b"{}".to_vec(),
    };
    assert!(local.secret(SERVICE, put).await.is_err());
    local.set(SERVICE, None).await.unwrap();
    assert!(local.settings(SERVICE).await.unwrap().is_none());
    assert!(local.served().is_empty());
}

#[tokio::test]
async fn a_request_runs_once_until_egress_lets_it_go() {
    let home = tempfile::tempdir().unwrap();
    let local = Local::at(home.path());
    local.take(4).await.unwrap();
    let restarted = Local::at(home.path());
    assert!(restarted.take(4).await.is_err());
    restarted.assigned(BTreeSet::from([4]));
    restarted.take(5).await.unwrap();
    assert!(Local::at(home.path()).take(4).await.is_err());
    restarted.assigned(BTreeSet::new());
    restarted.take(6).await.unwrap();
    let again = Local::at(home.path());
    again.take(4).await.unwrap();
}

#[tokio::test]
async fn a_command_runs_in_the_folder_and_answers_its_output() {
    let home = tempfile::tempdir().unwrap();
    let (local, dir) = set_up(home.path()).await;
    let ended: Ended = process(&local, 1, ProcessAsk::Run { argv: bash("pwd") }).await;
    let said = String::from_utf8(ended.stdout).unwrap();
    assert_eq!(
        said.trim(),
        dir.canonicalize().unwrap().display().to_string()
    );
    assert_eq!(ended.exit_code, Some(0));
}

#[tokio::test]
async fn a_started_command_is_waited_on_and_a_stopped_one_is_killed() {
    let home = tempfile::tempdir().unwrap();
    let (local, _) = set_up(home.path()).await;
    let start = ProcessAsk::Start {
        argv: bash("echo out"),
        background: false,
    };
    let started: Started = process(&local, 2, start).await;
    assert_eq!(started.id, 2);
    let next = ProcessAsk::Next {
        id: 2,
        every_ms: None,
    };
    let Waited::Ended(ended) = process(&local, 2, next).await else {
        panic!("a command waited on without beats ends");
    };
    assert_eq!(ended.stdout, b"out\n");
    let long = ProcessAsk::Start {
        argv: bash("exec sleep 600"),
        background: true,
    };
    let started: Started = process(&local, 3, long).await;
    assert!(started.log.is_some());
    let stopped: Option<Stopped> = process(&local, 9, ProcessAsk::Stop { id: 3 }).await;
    let stopped = stopped.unwrap();
    assert!(stopped.stopped);
    assert_eq!(stopped.signal, Some(9));
    let unknown: Option<Stopped> = process(&local, 9, ProcessAsk::Stop { id: 40 }).await;
    assert!(unknown.is_none());
}

#[tokio::test]
async fn a_written_file_reads_back_and_the_walk_pages_what_is_not_ignored() {
    let home = tempfile::tempdir().unwrap();
    let (local, dir) = set_up(home.path()).await;
    std::process::Command::new("git")
        .arg("init")
        .arg("-q")
        .current_dir(&dir)
        .status()
        .unwrap();
    std::fs::write(dir.join(".gitignore"), "skipped.txt\n").unwrap();
    for name in ["a.txt", "b.txt", "skipped.txt"] {
        let write = WorkdirAsk::Write {
            path: name.to_owned(),
            bytes: name.as_bytes().to_vec(),
        };
        let _: String = workdir(&local, write).await;
    }
    let read = WorkdirAsk::Read {
        path: "a.txt".to_owned(),
    };
    let contents: Contents = workdir(&local, read).await;
    assert_eq!(contents.bytes, b"a.txt");
    let walk = |after| WorkdirAsk::Walk {
        path: None,
        glob: None,
        after,
        limit: 1,
    };
    let first: Walked = workdir(&local, walk(None)).await;
    assert!(first.files[0].path.ends_with("a.txt"));
    let second: Walked = workdir(&local, walk(first.next)).await;
    assert!(second.files[0].path.ends_with("b.txt"));
    assert_eq!(second.next, None);
}
