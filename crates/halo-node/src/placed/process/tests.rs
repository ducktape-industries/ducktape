use abi::role::halo::{Approved, ApprovedPlace, KeptFiles, Opened, Step};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::future::BoxFuture;
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::Digest as _;

use super::*;
use crate::placed::beyond::tests::seen_at;
use crate::placed::blobs::{Blobs, no_room};
use crate::placed::opening::Opening;
use crate::placed::tenancy::Tenancy;

fn ready() -> Readiness {
    Readiness {
        runs: Ok(Ready::default()),
        shells: Ok(()),
    }
}

fn has(powers: &[Capability]) -> Given {
    Given {
        powers: powers.to_vec(),
        ..Given::default()
    }
}

/// A placement whose computer's owner lets it run commands as the owner and those approved.
fn place(dir: &Path, home: &Path) -> PlaceNow {
    let given = has(&[Capability::Shell, Capability::Command]);
    PlaceNow {
        tenancy: Arc::new(Tenancy::new(&given)),
        written: tokio::sync::watch::channel(Default::default()).1,
        dir: dir.to_owned(),
        home: home.to_owned(),
    }
}

/// These slots of a halo at `home`, on a computer where nothing opened is written.
fn all_of<'a>(home: &'a Path, slots: &'a [Judged]) -> Whom<'a> {
    Whom {
        home,
        written: Written::default(),
        slots,
    }
}

fn confining(placement: PlacementId) -> (Arc<Confining>, Driving) {
    let name = format!("run-{placement}");
    let first = Heard::Phase(Phase::Placing);
    Confining::began(placement, name, PathBuf::from("log"), first)
}

fn kept_files(line: &str) -> KeptFiles {
    KeptFiles {
        outcome: abi::role::halo::RunOutcome::Passed,
        exit_code: Some(0),
        line: line.to_owned(),
        tail: String::new(),
        files: Vec::new(),
        outputs: Vec::new(),
        unpacked: Vec::new(),
    }
}

fn talk() -> Talk {
    Talk {
        client: node_client::Client::new("http://127.0.0.1:9"),
        own_api: crate::attached::OwnApi::new(
            ([127, 0, 0, 1], 9).into(),
            Arc::new(Lender::new(PrivateKey::from_seed(0), "/halo".into())),
            || None,
        ),
        blobs: Blobs::kept_in(Path::new("unbegun"), no_room),
        key: PrivateKey::from_seed(0),
        placing: None,
        heads: tokio::sync::watch::channel(None).1,
    }
}

fn steps_of(steps: Vec<Step>) -> Steps {
    Steps {
        name: "a".into(),
        read: Vec::new(),
        toolchains: Vec::new(),
        connect: None,
        lines: Vec::new(),
        places: Vec::new(),
        steps,
        keep: Vec::new(),
    }
}

fn run_kept_at(runs: &Path, name: &str) -> PathBuf {
    let folder = runs.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let steps = Steps {
        name: name.into(),
        ..steps_of(Vec::new())
    };
    confined_run::recorded(&folder, &steps, &[]).unwrap();
    folder
}

/// What a computer's owner approved the program acp to start there as agy.
#[derive(Default)]
struct Row(Mutex<Option<Rows>>);

impl Row {
    fn says(&self, approved: Option<Approved>) {
        self.holds(approved.map(|approved| rows(&approved, None)));
    }

    fn holds(&self, rows: Option<Rows>) {
        *self.0.lock().unwrap() = rows;
    }
}

fn rows(approved: &Approved, place: Option<ApprovedPlace>) -> Rows {
    Rows {
        row: abi::encode(approved),
        place: place.map(|place| abi::encode(&Open::of(&place))),
    }
}

impl Approvals for Row {
    fn read<'a>(
        &'a self,
        program: &'a str,
        command: &'a str,
        _: u64,
    ) -> BoxFuture<'a, Result<Option<Rows>, String>> {
        let rows = self.0.lock().unwrap().clone();
        let is_its_own = (program, command) == ("acp", "agy");
        Box::pin(std::future::ready(Ok(rows.filter(|_| is_its_own))))
    }
}

fn agy(file: &Path, folder: &Path) -> Approved {
    Approved {
        file: file.display().to_string(),
        words: Vec::new(),
        parts: None,
        sha256: None,
        folder: folder.display().to_string(),
        connect: vec![443],
        by: 18,
    }
}

fn command_folder(dir: &Path, id: u64, name: Option<&str>) -> PathBuf {
    let folder = dir.join(KEPT).join(id.to_string());
    std::fs::create_dir_all(&folder).unwrap();
    let record = Record {
        id,
        name: name.map(str::to_owned),
        scope: None,
        log: None,
        asks: None,
        approval: None,
        whole: false,
    };
    recorded_as(&folder, &record).unwrap();
    folder
}

fn command_kept(
    dir: &Path,
    id: u64,
    name: Option<&str>,
    argv: &[&str],
) -> std::thread::JoinHandle<()> {
    let folder = command_folder(dir, id, name);
    let handed = keep::handed(&folder).unwrap();
    let mut run = std::process::Command::new(argv[0]);
    run.args(&argv[1..]);
    std::thread::spawn(move || {
        let _ = keep::kept(&folder, &Keeping::Answered, vec![run], handed, None);
    })
}

#[cfg(target_os = "linux")]
#[test]
fn a_commands_keeper_enters_the_run_cpus_though_the_halo_confines_no_run() {
    let first = node_home::cpus::usable().unwrap()[0];
    let runs = CpuList::of(vec![first]);
    let unconfined = Readiness {
        runs: Err("bwrap is not on this computer's PATH".to_owned()),
        shells: Ok(()),
    };
    let processes = Processes::new(unconfined, Some(runs.clone()));
    let mut keeper = std::process::Command::new("/opt/halo/bin/halo");
    keep::entering(&mut keeper, &processes.runs());
    let words: Vec<&OsStr> = keeper.get_args().take(4).collect();
    assert_eq!(words, ["enter", "--cpus", &first.to_string(), "--"]);
}

#[tokio::test]
async fn a_command_kept_here_is_found_again_by_a_halo_started_since_and_stopped_by_it() {
    let dir = tempfile::tempdir().unwrap();
    let keeper = command_kept(dir.path(), 7, Some("9-1"), &["/bin/sleep", "100000"]);
    let processes = Processes::new(ready(), None);
    processes
        .commands_found("workspace", 1, dir.path())
        .await
        .unwrap();
    let held = processes.held_named("workspace", 1, dir.path(), talk(), "9-1");
    let found = held.await.unwrap().unwrap();
    assert_eq!((found.id, found.log), (7, None));
    let unknown = processes.held_named("workspace", 1, dir.path(), talk(), "9-2");
    assert!(unknown.await.unwrap().is_none());
    let numbered = processes.numbered(dir.path()).unwrap();
    assert!(numbered > 7, "a new command is numbered past the kept ones");
    let told = Told::default();
    for scope in [Some(dir.path()), Some(Path::new("/w/22"))] {
        let refused = processes.next("workspace", awaited(found.id, Some(0)), scope, &told);
        assert_eq!(refused.await.unwrap_err().reason, reason::NOT_FOUND);
        let stopped = processes.stop("workspace", found.id, scope, &told);
        assert!(stopped.await.is_none());
    }
    let stopped = processes.stop("workspace", found.id, None, &told);
    assert!(stopped.await.unwrap().stopped);
    keeper.join().unwrap();
    assert!(dir.path().join(KEPT).join("7").exists());
    processes.let_go_told(told);
    assert!(!dir.path().join(KEPT).join("7").exists());
    let told = Told::default();
    let gone = processes.next("workspace", awaited(found.id, Some(0)), None, &told);
    assert_eq!(gone.await.unwrap_err().reason, reason::NOT_FOUND);
}

#[tokio::test]
async fn an_unnamed_command_that_ends_answers_its_output_and_errors_apart_and_leaves_no_folder() {
    let dir = tempfile::tempdir().unwrap();
    let speaks = ["/bin/sh", "-c", "echo out; echo err >&2; exit 3"];
    let keeper = command_kept(dir.path(), 3, None, &speaks);
    let processes = Processes::new(ready(), None);
    processes
        .commands_found("workspace", 1, dir.path())
        .await
        .unwrap();
    let told = Told::default();
    let waited = processes.next("workspace", awaited(3, None), None, &told);
    let waited = waited.await.unwrap();
    keeper.join().unwrap();
    let ended = Ended {
        exit_code: Some(3),
        signal: None,
        stdout: b"out\n".to_vec(),
        stderr: b"err\n".to_vec(),
    };
    assert_eq!(waited, Waited::Ended(ended));
    processes.handed(told, &Told::default());
    assert!(!dir.path().join(KEPT).join("3").exists());
}

#[tokio::test]
async fn an_end_answered_to_an_ask_its_program_was_not_handed_is_answered_again() {
    let dir = tempfile::tempdir().unwrap();
    let kept = |id: u64| dir.path().join(KEPT).join(id.to_string());
    for (id, name) in [(3, Some("9-1")), (4, None)] {
        let keeper = command_kept(dir.path(), id, name, &["/bin/sh", "-c", "exit 3"]);
        keeper.join().unwrap();
    }
    let processes = Processes::new(ready(), None);
    processes
        .commands_found("workspace", 1, dir.path())
        .await
        .unwrap();
    let mut answers = Vec::new();
    for id in [3, 4] {
        let unhanded = Told::default();
        let waited = processes.next("workspace", awaited(id, None), None, &unhanded);
        answers.push(waited.await.unwrap());
    }
    assert!(processes.commands().free("workspace", "9-1").is_err());
    assert!(kept(3).exists());
    assert!(kept(4).exists());
    let run = Told::default();
    for (id, answer) in [3, 4].into_iter().zip(answers) {
        let told = Told::default();
        let waited = processes.next("workspace", awaited(id, None), None, &told);
        assert_eq!(waited.await.unwrap(), answer);
        processes.handed(told, &run);
    }
    assert!(kept(3).exists());
    assert!(!kept(4).exists());
    processes.let_go_told(run);
    assert!(!kept(3).exists());
}

#[tokio::test]
async fn a_halo_keeps_every_running_command_and_clears_an_end_no_one_read_since_the_last_start() {
    let dir = tempfile::tempdir().unwrap();
    let running = dir.path().join(KEPT).join("4");
    let keeper = command_kept(dir.path(), 4, None, &["/bin/sleep", "100000"]);
    std::fs::write(running.join(SEEN), []).unwrap();
    let unread_end = command_folder(dir.path(), 5, None);
    std::fs::write(unread_end.join(SEEN), []).unwrap();
    let new_end = command_folder(dir.path(), 6, Some("8-1"));
    let unread = dir.path().join(KEPT).join("8");
    std::fs::create_dir_all(&unread).unwrap();
    let processes = Processes::new(ready(), None);
    processes
        .commands_found("workspace", 1, dir.path())
        .await
        .unwrap();
    assert!(
        running.exists(),
        "a running command is kept however many starts saw it"
    );
    assert!(
        !unread_end.exists(),
        "an end no one read since the last start goes"
    );
    assert!(
        new_end.join(SEEN).exists(),
        "an end is kept through one start"
    );
    assert!(!unread.exists(), "a folder whose record does not read goes");
    let held: Vec<u64> = (processes.commands().runs.keys())
        .map(|(_, id)| *id)
        .collect();
    assert_eq!(held, [4, 6]);
    assert_eq!(processes.numbered(dir.path()).unwrap(), 7);
    let since = command_folder(dir.path(), 9, None);
    processes
        .commands_found("workspace", 1, dir.path())
        .await
        .unwrap();
    assert!(
        !since.join(SEEN).exists(),
        "a command started since is not marked"
    );
    let told = Told::default();
    let stopped = processes.stop("workspace", 4, None, &told);
    assert!(stopped.await.unwrap().stopped);
    keeper.join().unwrap();
}

#[tokio::test]
async fn a_command_starts_only_as_the_file_its_computers_owner_approved() {
    let (dir, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (apps, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (file, folder) = (apps.path().join("agy"), work.path().join("neon"));
    std::fs::write(&file, b"agy").unwrap();
    let row = Row::default();
    let slot = Slot {
        service: "acp",
        placement: 1,
        place: &place(dir.path(), home.path()),
        logs: dir.path(),
        approvals: &row,
        beyond: &seen_at(&[]),
    };
    let processes = Processes::new(ready(), None);
    let told = Told::default();
    let started = async || {
        let start = ProcessAsk::StartApproved {
            name: "9-1".into(),
            command: "agy".into(),
        };
        let answer = processes.asked(slot, talk(), start, &told).await;
        answer.map(|answer| abi::decode::<ApprovedStart>(&answer).unwrap())
    };
    let sum = |bytes: &[u8]| <[u8; 32]>::from(sha2::Sha256::digest(bytes));
    assert_eq!(started().await, Ok(ApprovedStart::Unapproved));
    let another = |bytes| ApprovedStart::Another { sha256: sum(bytes) };
    row.says(Some(agy(&file, &folder)));
    assert_eq!(started().await, Ok(another(b"agy")));
    assert!(
        !folder.exists(),
        "a command that does not start makes nothing"
    );
    let approved = |folder: &Path| Approved {
        sha256: Some(sum(b"agy")),
        ..agy(&file, folder)
    };
    row.says(Some(approved(&folder)));
    std::fs::write(&file, b"agy, updated").unwrap();
    assert_eq!(started().await, Ok(another(b"agy, updated")));
    std::fs::write(&file, b"agy").unwrap();
    for held in [apps.path(), dir.path(), home.path()] {
        row.says(Some(approved(held)));
        let refused = started().await.unwrap_err();
        assert_eq!(refused.reason, reason::INVALID_INPUT, "{refused}");
    }
    assert!(!dir.path().join(KEPT).exists());
}

/// Keeps a dialogue with cat in `folder`, whose keeper has started it by now.
fn begun(folder: &Path) -> std::thread::JoinHandle<()> {
    let folder = folder.to_owned();
    let handed = keep::handed(&folder).unwrap();
    super::super::dialogue::made(&folder).unwrap();
    let (mut started, report) = std::io::pipe().unwrap();
    let report = Some(std::os::fd::OwnedFd::from(report));
    let run = std::process::Command::new("/bin/cat");
    let keeper = std::thread::spawn(move || {
        let _ = keep::kept(&folder, &Keeping::Dialogue, vec![run], handed, report);
    });
    std::io::Read::read_to_end(&mut started, &mut Vec::new()).unwrap();
    keeper
}

fn approved_kept(dir: &Path, approved: &Approved) -> std::thread::JoinHandle<()> {
    let folder = command_folder(dir, 7, Some("9-1"));
    let approval = Approval {
        command: "agy".into(),
        rows: rows(approved, None),
    };
    let record = Record {
        approval: Some(approval),
        ..recorded(&folder).unwrap()
    };
    recorded_as(&folder, &record).unwrap();
    begun(&folder)
}

#[tokio::test]
async fn an_approved_command_is_talked_with_across_halos_until_its_approval_is_another() {
    let dir = tempfile::tempdir().unwrap();
    let approved = agy(Path::new("/bin/cat"), Path::new("/w/neon"));
    let row = Row::default();
    row.says(Some(approved.clone()));
    let slot = Slot {
        service: "acp",
        placement: 1,
        place: &place(dir.path(), dir.path()),
        logs: dir.path(),
        approvals: &row,
        beyond: &seen_at(&[]),
    };
    let judged = |commands| {
        let approved = has(&[Capability::Command]);
        [Judged {
            program: "acp".into(),
            dir: dir.path().to_owned(),
            given: if commands { approved } else { has(&[]) },
        }]
    };
    let narrower = Approved {
        connect: Vec::new(),
        ..approved.clone()
    };
    let nas = ApprovedPlace {
        ip: [192, 168, 1, 9],
        port: 22,
    };
    let withdrawn = [
        (None, true),
        (Some(rows(&narrower, None)), true),
        (Some(rows(&approved, Some(nas))), true),
        (Some(rows(&approved, None)), false),
    ];
    for (now, commands) in withdrawn {
        row.says(Some(approved.clone()));
        let keeper = approved_kept(dir.path(), &approved);
        let processes = Processes::new(ready(), None);
        let told = Told::default();
        let asked = |ask| processes.asked(slot, talk(), ask, &told);
        let held = asked(ProcessAsk::Held { name: "9-1".into() })
            .await
            .unwrap();
        let held: Option<Started> = abi::decode(&held).unwrap();
        let id = held.unwrap().id;
        let bytes = b"hello\n".to_vec();
        asked(ProcessAsk::WriteApproved { id, bytes })
            .await
            .unwrap();
        let said = async |from| {
            let said = asked(ProcessAsk::ReadApproved { id, from }).await.unwrap();
            abi::decode::<ApprovedSaid>(&said).unwrap()
        };
        assert_eq!(said(0).await, ApprovedSaid::Output(b"hello\n".to_vec()));
        let standing = judged(true);
        let stands = processes.no_longer_let_stopped(5, all_of(dir.path(), &standing), &row);
        stands.await.unwrap();
        assert!(keep::running(&dir.path().join(KEPT).join("7")));
        row.holds(now);
        let moved = judged(commands);
        let left = processes.no_longer_let_stopped(6, all_of(dir.path(), &moved), &row);
        left.await.unwrap();
        let ended = ApprovedSaid::Ended {
            exit_code: None,
            signal: Some(9),
            stderr: Vec::new(),
        };
        assert_eq!(said(6).await, ended);
        keeper.join().unwrap();
        processes.let_go_told(told);
        assert!(!dir.path().join(KEPT).join("7").exists());
    }
}

#[tokio::test]
async fn an_approved_command_asks_its_program_and_nothing_of_the_halo() {
    let dir = tempfile::tempdir().unwrap();
    let approved = agy(Path::new("/bin/cat"), Path::new("/w/neon"));
    let folder = command_folder(dir.path(), 7, None);
    let at = folder.join("asks");
    asks::folder_made(&at).unwrap();
    let keeper = approved_kept(dir.path(), &approved);
    let record = Record {
        asks: Some(at.clone()),
        ..recorded(&folder).unwrap()
    };
    recorded_as(&folder, &record).unwrap();
    let slot = Slot {
        service: "acp",
        placement: 1,
        place: &place(dir.path(), dir.path()),
        logs: dir.path(),
        approvals: &Row::default(),
        beyond: &seen_at(&[]),
    };
    let processes = Processes::new(ready(), None);
    let told = Told::default();
    let asked = |ask| processes.asked(slot, talk(), ask, &told);
    let heard = async |held| {
        let heard = asked(ProcessAsk::HearApproved { id: 7, held }).await;
        abi::decode::<Option<ApprovedAsk>>(&heard.unwrap()).unwrap()
    };
    let asking = tokio::task::spawn_blocking(move || {
        let words = |line: &str| line.split(' ').map(str::to_owned).collect::<Vec<_>>();
        (
            asks::told(&at, &words("logs")),
            asks::told(&at, &words("query files \"head\"")),
        )
    });
    let ApprovedAsk { ask, body } = heard(Vec::new()).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(body.get("query").is_some(), "{body}");
    let answer = br#"{"answered":7}"#.to_vec();
    let answer = ProcessAsk::AnswerApproved { id: 7, ask, answer };
    asked(answer).await.unwrap();
    let (logs, head) = asking.await.unwrap();
    let why = logs.unwrap_err();
    assert!(why.contains("asks its program alone"), "{why}");
    assert_eq!(head, Ok("7".to_owned()));
    keep::stop(&folder).unwrap();
    assert_eq!(heard(Vec::new()).await, None);
    let ended = ProcessAsk::ReadApproved { id: 7, from: 0 };
    let ended = abi::decode(&asked(ended).await.unwrap()).unwrap();
    assert!(matches!(ended, ApprovedSaid::Ended { .. }));
    keeper.join().unwrap();
}

#[tokio::test]
async fn judging_approvals_leaves_what_ended_to_the_halo_its_program_asks() {
    let dir = tempfile::tempdir().unwrap();
    let keeper = command_kept(dir.path(), 7, Some("9-1"), &["/bin/echo", "done"]);
    keeper.join().unwrap();
    let judged = [Judged {
        program: "workspace".into(),
        dir: dir.path().to_owned(),
        given: has(&[]),
    }];
    let approvals = Row::default();
    for height in [5, 6] {
        let started_since = Processes::new(ready(), None);
        let whom = all_of(dir.path(), &judged);
        let stands = started_since.no_longer_let_stopped(height, whom, &approvals);
        stands.await.unwrap();
    }
    let slot = Slot {
        service: "workspace",
        placement: 1,
        place: &place(dir.path(), dir.path()),
        logs: dir.path(),
        approvals: &approvals,
        beyond: &seen_at(&[]),
    };
    let (processes, told) = (Processes::new(ready(), None), Told::default());
    let held = ProcessAsk::Held { name: "9-1".into() };
    let held = processes.asked(slot, talk(), held, &told).await.unwrap();
    let held: Option<Started> = abi::decode(&held).unwrap();
    assert_eq!(held.map(|started| started.id), Some(7));
}

#[tokio::test]
async fn a_slot_that_does_not_read_keeps_no_other_slots_withdrawn_command_running() {
    let (unread, dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(unread.path().join(KEPT), "no folder").unwrap();
    let approved = agy(Path::new("/bin/cat"), Path::new("/w/neon"));
    let keeper = approved_kept(dir.path(), &approved);
    let judged = |program: &str, dir: &Path| Judged {
        program: program.into(),
        dir: dir.to_owned(),
        given: has(&[Capability::Command]),
    };
    let slots = [
        judged("workspace", unread.path()),
        judged("acp", dir.path()),
    ];
    let processes = Processes::new(ready(), None);
    let withdrawn = Row::default();
    let left = processes.no_longer_let_stopped(5, all_of(dir.path(), &slots), &withdrawn);
    let why = left.await.unwrap_err();
    assert!(why.contains("workspace"), "{why}");
    keeper.join().unwrap();
}

#[tokio::test]
async fn a_further_address_is_told_to_what_runs_led_beyond_and_what_cannot_hear_it_is_stopped() {
    let root = tempfile::tempdir().unwrap();
    let slots = ["ducktape-industries/acp", "workspace"].map(|program| root.path().join(program));
    let [acp, workspace] = &slots;
    let (led, deaf) = (command_folder(acp, 7, None), command_folder(acp, 8, None));
    let unled = command_folder(workspace, 7, None);
    beyond::made(&led).unwrap();
    let keepers = [&led, &deaf, &unled].map(|folder| begun(folder));
    std::fs::create_dir(deaf.join(beyond::FURTHER)).unwrap();
    let processes = Processes::new(ready(), None);
    let router = seen_at(&["8.8.4.4"]);
    let told = processes.closed_to_the_running(slots.into(), &router);
    let why = told.await.unwrap_err();
    let [heard, stopped, left] = keepers;
    stopped.join().unwrap();
    assert!(why.contains(&*deaf.to_string_lossy()), "{why}");
    let further = beyond::heard_while_running(&led).unwrap().unwrap();
    let mut said = [0; 4096];
    let read = std::io::Read::read(&mut &further, &mut said).unwrap();
    let mut said = said[..read].chunks(4);
    assert!(said.any(|ip| ip == [8, 8, 4, 4]));
    for (folder, keeper) in [(led, heard), (unled, left)] {
        assert!(keep::running(&folder));
        keep::stop(&folder).unwrap();
        keeper.join().unwrap();
    }
}

#[tokio::test]
async fn a_command_started_under_no_approval_is_not_written_to() {
    let dir = tempfile::tempdir().unwrap();
    let keeper = command_kept(dir.path(), 7, None, &["/bin/sleep", "100000"]);
    let slot = Slot {
        service: "workspace",
        placement: 1,
        place: &place(dir.path(), dir.path()),
        logs: dir.path(),
        approvals: &Row::default(),
        beyond: &seen_at(&[]),
    };
    let processes = Processes::new(ready(), None);
    let told = Told::default();
    let bytes = b"rm\n".to_vec();
    let write = ProcessAsk::WriteApproved { id: 7, bytes };
    let refused = processes.asked(slot, talk(), write, &told).await;
    assert_eq!(refused.unwrap_err().reason, reason::INVALID_INPUT);
    processes.stop("workspace", 7, None, &told).await.unwrap();
    keeper.join().unwrap();
}

#[test]
fn a_kept_name_is_one_plain_folder_name() {
    assert_eq!(component("16389-4564060").unwrap(), "16389-4564060");
    for name in ["", "..", "a/b", "/a", "."] {
        let refused = component(name).unwrap_err();
        assert_eq!(refused.reason, reason::INVALID_INPUT, "{name}");
    }
}

#[test]
fn letting_a_placement_go_drops_the_confined_runs_it_started_and_keeps_the_others() {
    let processes = Processes::new(ready(), None);
    let (gone, gone_driving) = confining(1);
    let (kept, kept_driving) = confining(2);
    processes.confining().insert(("compute".into(), 1), gone);
    processes.confining().insert(("compute".into(), 2), kept);
    processes.let_go(&BTreeSet::from([2]));
    assert_eq!(*gone_driving.stopped.borrow(), Ending::Dropped);
    assert_eq!(*kept_driving.stopped.borrow(), Ending::Running);
    let left: Vec<u64> = processes
        .confining()
        .runs
        .keys()
        .map(|(_, id)| *id)
        .collect();
    assert_eq!(left, [2]);
}

#[test]
fn a_confined_run_outlives_its_slots_code_and_is_found_again_by_its_name() {
    let processes = Processes::new(ready(), None);
    let (run, driving) = confining(1);
    processes.confining().insert(("compute".into(), 7), run);
    processes.let_go(&BTreeSet::from([1]));
    assert_eq!(*driving.stopped.borrow(), Ending::Running);
    let held = processes.held("compute", "run-1").unwrap();
    assert_eq!((held.id, held.log), (7, Some("log".to_owned())));
    assert!(processes.held("compute", "run-2").is_none());
    assert!(processes.held("files", "run-1").is_none());
}

#[test]
fn a_run_let_go_or_ended_is_held_by_its_name_no_more() {
    let processes = Processes::new(ready(), None);
    let (gone, _gone_stop) = confining(1);
    let (ended, _ended_stop) = confining(2);
    processes.confining().insert(("compute".into(), 1), gone);
    processes.confining().insert(("compute".into(), 2), ended);
    processes.let_go(&BTreeSet::from([2]));
    processes.confining().remove(&("compute".into(), 2));
    assert!(processes.held("compute", "run-1").is_none());
    assert!(processes.held("compute", "run-2").is_none());
    assert!(processes.confining().named.is_empty());
}

#[test]
fn a_run_asked_to_stop_is_stopped_once_and_not_after_it_is_over() {
    let (run, driving) = confining(1);
    assert!(confined_stop(&run).stopped);
    assert!(!confined_stop(&run).stopped);
    run.end(Ending::Dropped);
    assert_eq!(*driving.stopped.borrow(), Ending::Dropped);
    let (over, driving) = confining(2);
    driving.said.send_replace(Heard::Kept(kept_files("over")));
    assert!(!confined_stop(&over).stopped);
    assert_eq!(*driving.stopped.borrow(), Ending::Running);
}

#[test]
fn a_name_already_confined_is_refused_to_a_second_run_of_the_same_program() {
    let processes = Processes::new(ready(), None);
    let (run, _stop) = confining(1);
    processes.confining().insert(("compute".into(), 7), run);
    let refused = processes.confining().free("compute", "run-1");
    let refused = refused.err().unwrap();
    assert_eq!(refused.reason, reason::WRONG_STATE);
    assert!(processes.confining().free("files", "run-1").is_ok());
    assert!(processes.confining().free("compute", "run-2").is_ok());
}

#[tokio::test]
async fn a_name_whose_end_was_told_starts_again_and_the_told_one_is_let_go_alone() {
    let processes = Processes::new(ready(), None);
    let (run, driving) = confining(1);
    processes.confining().insert(("compute".into(), 7), run);
    driving.said.send_replace(Heard::Kept(kept_files("first")));
    let (answered, told) = (Told::default(), Told::default());
    let first = processes.waited("compute", awaited(7, None), &answered);
    assert_eq!(first.await.unwrap(), Waited::KeptFiles(kept_files("first")));
    processes.handed(answered, &told);
    let replaced = processes.confining().free("compute", "run-1").unwrap();
    assert!(replaced.is_some());
    let (again, _driving) = confining(1);
    processes.confining().insert(("compute".into(), 8), again);
    processes.let_go_told(told);
    let held = processes.held("compute", "run-1").map(|held| held.id);
    assert_eq!(held, Some(8));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_confined_runs_end_is_told_to_each_that_asks_until_one_that_ended_well_was_told() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(COMPUTE);
    let folder = run_kept_at(&root.join("runs"), "7-1");
    confined_run::end_recorded(&folder, &kept_files("exit code 0")).unwrap();
    for halo in ["the one that ran it", "one started since"] {
        let processes = Processes::new(ready(), None);
        let opened = processes
            .cache_with_kept_runs("compute", &root, Cache::copying)
            .await;
        assert!(opened.is_ok(), "{halo}");
        let taken = processes.taken_up("compute", 1, dir.path(), talk(), "7-1");
        let id = taken.await.unwrap().expect(halo).id;
        let end = Waited::KeptFiles(kept_files("exit code 0"));
        let refused = Told::default();
        let first = processes.waited("compute", awaited(id, None), &refused);
        assert_eq!(first.await.unwrap(), end);
        assert!(folder.exists());
        let ended_well = Told::default();
        let again = processes.waited("compute", awaited(id, None), &ended_well);
        assert_eq!(again.await.unwrap(), end);
        if halo == "one started since" {
            processes.let_go_told(ended_well);
            assert!(!folder.exists());
            assert!(processes.held("compute", "7-1").is_none());
        }
    }
}

#[test]
fn a_run_over_as_its_placement_goes_takes_its_folder_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("runs").join("7-1");
    confined_run::end_recorded(&folder, &kept_files("exit code 0")).unwrap();
    let processes = Processes::new(ready(), None);
    let first = Heard::Kept(kept_files("exit code 0"));
    let (run, _) = Confining::began(1, "7-1".to_owned(), folder.join("log"), first);
    processes.confining().insert(("compute".into(), 7), run);
    processes.let_go(&BTreeSet::new());
    assert!(!folder.exists());
}

#[tokio::test]
async fn a_named_commands_end_is_told_to_each_that_asks_and_outlives_a_start_once_claimed() {
    let dir = tempfile::tempdir().unwrap();
    let speaks = ["/bin/sh", "-c", "echo out; exit 3"];
    command_kept(dir.path(), 3, Some("9-1"), &speaks)
        .join()
        .unwrap();
    let ended = Waited::Ended(Ended {
        exit_code: Some(3),
        signal: None,
        stdout: b"out\n".to_vec(),
        stderr: Vec::new(),
    });
    let folder = dir.path().join(KEPT).join("3");
    for last in [false, false, true] {
        let processes = Processes::new(ready(), None);
        processes
            .commands_found("workspace", 1, dir.path())
            .await
            .unwrap();
        let held = processes.held_named("workspace", 1, dir.path(), talk(), "9-1");
        assert_eq!(held.await.unwrap().map(|held| held.id), Some(3));
        let told = Told::default();
        for _ in 0..2 {
            let waited = processes.next("workspace", awaited(3, None), None, &told);
            assert_eq!(waited.await.unwrap(), ended);
        }
        assert!(
            folder.exists(),
            "an end told is kept until a run ended well"
        );
        if last {
            processes.let_go_told(told);
            assert!(!folder.exists());
        }
    }
}

#[tokio::test]
async fn a_halo_finds_the_runs_kept_in_their_folders_once_and_clears_what_no_one_claimed() {
    let processes = Processes::new(ready(), None);
    let root = tempfile::tempdir().unwrap();
    let runs = root.path().join("runs");
    let kept = run_kept_at(&runs, "7-1");
    let unclaimed = run_kept_at(&runs, "7-2");
    std::fs::write(unclaimed.join(UNCLAIMED), []).unwrap();
    let unread = runs.join("7-3");
    std::fs::create_dir_all(unread.join("work")).unwrap();
    let opened = processes
        .cache_with_kept_runs("compute", root.path(), Cache::copying)
        .await;
    assert!(opened.is_ok());
    assert!(
        kept.join(UNCLAIMED).exists(),
        "a run found waits for its name"
    );
    assert!(
        !unclaimed.exists(),
        "a run no one claimed since the last start goes"
    );
    assert!(!unread.exists(), "a folder whose ask does not read goes");
    let since = runs.join("8-1");
    std::fs::create_dir_all(&since).unwrap();
    let reopened = processes
        .cache_with_kept_runs("compute", root.path(), Cache::copying)
        .await;
    assert!(reopened.is_ok());
    assert!(since.exists(), "a run started since keeps its folder");
}

fn counted(cgroup: &Path, cpu_us: u64) {
    std::fs::create_dir_all(cgroup).unwrap();
    std::fs::write(cgroup.join("cpu.stat"), format!("usage_usec {cpu_us}\n")).unwrap();
}

fn grouped(group: &Path) -> Readiness {
    let runs = Ready {
        keepers: Some(group.to_owned()),
        ..Ready::default()
    };
    Readiness {
        runs: Ok(runs),
        shells: Ok(()),
    }
}

#[tokio::test]
async fn what_is_in_use_is_all_the_halo_started_and_the_runs_of_the_program_that_asks_alone() {
    let dir = tempfile::tempdir().unwrap();
    let group = dir.path().join("group");
    counted(&group, 900);
    let processes = Processes::new(grouped(&group), None);
    let root = dir.path().join(COMPUTE);
    let opened = processes
        .cache_with_kept_runs("compute", &root, Cache::copying)
        .await;
    assert!(opened.is_ok());
    let _driving = [("compute", 1, 40), ("transcripts", 2, 70)].map(|(service, id, cpu_us)| {
        let name = format!("7-{id}");
        let leaf = group.join(id.to_string());
        counted(&leaf, cpu_us);
        let folder = root.join("runs").join(&name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("cgroup"), leaf.to_str().unwrap()).unwrap();
        let first = Heard::Phase(Phase::Running);
        let (run, driving) = Confining::began(7, name, folder.join("log"), first);
        processes.confining().insert((service.to_owned(), id), run);
        driving
    });
    let in_use = processes.in_use("compute", dir.path()).await.unwrap();
    assert_eq!((in_use.cpu_us, in_use.memory), (Some(900), None));
    assert_eq!(in_use.disk, Some(0));
    assert!(in_use.disk_room.is_some() && in_use.disk_free.is_some());
    let runs: Vec<Option<RunInUse>> = in_use.runs.iter().map(Open::read).collect();
    let run = RunInUse {
        name: "7-1".to_owned(),
        cpu_us: Some(40),
        ..RunInUse::default()
    };
    assert_eq!(runs, [Some(run)]);
}

#[tokio::test]
async fn all_a_halo_starts_is_held_to_what_the_owner_lends_and_no_more_than_that_can_be_lent() {
    let dir = tempfile::tempdir().unwrap();
    let group = dir.path().join("group");
    std::fs::create_dir(&group).unwrap();
    let limit = group.join("cpu.max");
    std::fs::write(&limit, "max 100000\n").unwrap();
    let run_cpus = CpuList::parse("0-1").unwrap();
    let processes = Processes::new(grouped(&group), Some(run_cpus));
    let most = processes.most(dir.path(), &BTreeSet::new()).await;
    assert_eq!((most.cpu, most.memory), (Some(200), None));
    assert!(most.disk.is_some());
    let half = Share {
        cpu: Some(50),
        ..Share::default()
    };
    processes.lend(half).await;
    assert_eq!(std::fs::read_to_string(&limit).unwrap(), "50000 100000");
    processes.lend(Share::default()).await;
    assert_eq!(std::fs::read_to_string(&limit).unwrap(), "max");
    let unconfined = Readiness {
        runs: Err("this system confines nothing".to_owned()),
        shells: Ok(()),
    };
    let most = Processes::new(unconfined, None)
        .most(dir.path(), &BTreeSet::new())
        .await;
    assert_eq!(most, Share::default());
}

#[test]
fn the_disk_for_builds_is_the_one_their_caches_lie_on_and_counts_once() {
    let home = tempfile::tempdir().unwrap();
    let placed = ["compute", "transcripts"].map(|name| home.path().join(name));
    let dirs = BTreeSet::from(placed.clone());
    let whole = disk::space(home.path()).unwrap().unwrap().total;
    assert_eq!(cache_in(&placed[0]), None);
    assert_eq!(disk_for_builds(home.path(), &dirs), Some(whole));
    let caches = placed.each_ref().map(|dir| dir.join(COMPUTE).join(CACHE));
    for cache in &caches {
        std::fs::create_dir_all(cache).unwrap();
    }
    assert_eq!(cache_in(&placed[0]).as_ref(), Some(&caches[0]));
    let gone = home.path().join("gone");
    assert_eq!(disk_for_builds(&gone, &dirs), Some(whole));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_kept_in_its_folder_is_taken_up_by_its_name_once_and_held_from_then_on() {
    let processes = Processes::new(ready(), None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(COMPUTE);
    let folder = run_kept_at(&root.join("runs"), "7-1");
    let opened = processes
        .cache_with_kept_runs("compute", &root, Cache::copying)
        .await;
    assert!(opened.is_ok());
    let taken = processes.taken_up("compute", 1, dir.path(), talk(), "7-1");
    let taken = taken.await.unwrap().unwrap();
    assert_eq!(taken.log, Some(folder.join("log").display().to_string()));
    assert!(!folder.join(UNCLAIMED).exists());
    let again = processes.held_named("compute", 1, dir.path(), talk(), "7-1");
    assert_eq!(again.await.unwrap().map(|held| held.id), Some(taken.id));
    let unknown = processes.held_named("compute", 1, dir.path(), talk(), "7-2");
    assert!(unknown.await.unwrap().is_none());
}

#[derive(Clone)]
struct Gate {
    at: PathBuf,
    opens: Arc<AtomicU64>,
    entered: tokio::sync::mpsc::UnboundedSender<()>,
    released: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
}

impl Gate {
    fn opener(&self) -> impl FnOnce() -> Result<Cache, String> + Send + 'static {
        let gate = self.clone();
        move || {
            gate.opens.fetch_add(1, Ordering::Relaxed);
            let _ = gate.entered.send(());
            let released = gate.released.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = released.recv();
            Cache::copying(&gate.at, &[])
        }
    }
}

async fn status_answered() -> String {
    tokio::spawn(async { "ok".to_owned() }).await.unwrap()
}

#[tokio::test]
async fn status_answers_while_a_burst_of_runs_waits_on_the_cache_one_of_them_opens() {
    let processes = Processes::new(ready(), None);
    let root = tempfile::tempdir().unwrap();
    let (entered, mut opening) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = std::sync::mpsc::channel();
    let gate = Gate {
        at: root.path().join("cache"),
        opens: Arc::new(AtomicU64::new(0)),
        entered,
        released: Arc::new(Mutex::new(released)),
    };
    let burst: Vec<_> = (0..8)
        .map(|_| {
            let processes = processes.clone();
            let open = gate.opener();
            tokio::spawn(async move { processes.cache("compute", open).await })
        })
        .collect();
    opening.recv().await.unwrap();
    assert_eq!(status_answered().await, "ok");
    assert!(burst.iter().all(|run| !run.is_finished()));
    release.send(()).unwrap();
    let mut caches = Vec::new();
    for run in burst {
        caches.push(run.await.unwrap().unwrap());
    }
    assert!(caches.iter().all(|cache| Arc::ptr_eq(cache, &caches[0])));
    assert_eq!(gate.opens.load(Ordering::Relaxed), 1);
}

#[test]
fn ids_count_on_from_the_last_one_given_in_the_folder_whatever_halo_gave_it() {
    let dir = tempfile::tempdir().unwrap();
    command_folder(dir.path(), 4, None);
    assert_eq!(
        Processes::new(ready(), None).numbered(dir.path()).unwrap(),
        5
    );
    std::fs::remove_dir_all(dir.path().join(KEPT)).unwrap();
    assert_eq!(
        Processes::new(ready(), None).numbered(dir.path()).unwrap(),
        6
    );
}

#[tokio::test]
async fn letting_a_placement_go_stops_and_clears_the_commands_it_started_and_keeps_the_others() {
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gone = command_kept(dir.path(), 1, None, &["/bin/sleep", "100000"]);
    let stays = command_kept(other.path(), 2, None, &["/bin/sleep", "100000"]);
    let processes = Processes::new(ready(), None);
    processes
        .commands_found("workspace", 1, dir.path())
        .await
        .unwrap();
    processes
        .commands_found("shell", 2, other.path())
        .await
        .unwrap();
    for clearing in processes.let_go(&BTreeSet::from([2])) {
        clearing.await.unwrap();
    }
    gone.join().unwrap();
    assert!(!dir.path().join(KEPT).join("1").exists());
    let held: Vec<Key> = processes.commands().runs.keys().cloned().collect();
    assert_eq!(held, [("shell".to_owned(), 2)]);
    let told = Told::default();
    let stopped = processes.stop("shell", 2, None, &told);
    assert!(stopped.await.unwrap().stopped);
    stays.join().unwrap();
}

#[tokio::test]
async fn a_halo_stops_and_clears_what_unplaced_folders_kept_first_then_what_leaves_since() {
    let root = tempfile::tempdir().unwrap();
    let owner = root.path().join("ducktape-industries");
    let (left, stays) = (owner.join("left"), owner.join("stays"));
    for slot in [&left, &stays] {
        std::fs::create_dir_all(slot).unwrap();
        std::fs::write(slot.join(NUMBERED), "2").unwrap();
    }
    let running = command_kept(&left, 1, None, &["/bin/sleep", "100000"]);
    let run = run_kept_at(&left.join(COMPUTE).join("runs"), "r-1");
    let kept = command_folder(&stays, 2, None);
    let logs = tempfile::tempdir().unwrap();
    let old = logs.path().join("1796");
    let own = logs.path().join("ducktape-industries").join("stays");
    for folder in [&old, &own] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let processes = Processes::new(ready(), None);
    let placed = BTreeSet::from([stays.clone()]);
    let first = processes.unplaced_cleared(root.path(), logs.path(), placed);
    for clearing in first.await.unwrap() {
        clearing.await.unwrap();
    }
    running.join().unwrap();
    assert!(!left.join(KEPT).join("1").exists() && !run.exists());
    assert!(kept.exists(), "a placed folder keeps what it kept");
    assert!(!old.exists(), "logs that name no placement's folder go");
    assert!(own.exists(), "a placement's own logs stay");
    let since = processes
        .unplaced_cleared(root.path(), logs.path(), BTreeSet::new())
        .await
        .unwrap();
    for clearing in since {
        clearing.await.unwrap();
    }
    assert!(!kept.exists(), "a folder that leaves since is cleared");
}

#[tokio::test]
async fn a_command_found_again_hears_the_ask_left_in_its_asks_folder() {
    let dir = tempfile::tempdir().unwrap();
    let folder = command_folder(dir.path(), 8, Some("9-3"));
    let at = folder.join("asks");
    asks::folder_made(&at).unwrap();
    let record = Record {
        id: 8,
        name: Some("9-3".to_owned()),
        scope: None,
        log: None,
        asks: Some(at.clone()),
        approval: None,
        whole: false,
    };
    recorded_as(&folder, &record).unwrap();
    std::fs::write(at.join("ab.ask"), "{}").unwrap();
    let handed = keep::handed(&folder).unwrap();
    let mut run = std::process::Command::new("/bin/sleep");
    run.arg("100000");
    let kept_at = folder.clone();
    let keeper = std::thread::spawn(move || {
        let _ = keep::kept(&kept_at, &Keeping::Answered, vec![run], handed, None);
    });
    let processes = Processes::new(ready(), None);
    processes
        .commands_found("workspace", 1, dir.path())
        .await
        .unwrap();
    let heard = processes
        .next("workspace", awaited(8, None), None, &Told::default())
        .await
        .unwrap();
    let asked = Waited::Asked {
        ask: "ab".to_owned(),
        body: b"{}".to_vec(),
    };
    assert_eq!(heard, asked);
    let told = Told::default();
    let stopped = processes.stop("workspace", 8, None, &told);
    assert!(stopped.await.unwrap().stopped);
    keeper.join().unwrap();
}

/// The command 8, found by a halo that did not start it and running for as long as the last one stands.
async fn found_asking(dir: &Path, scope: Option<PathBuf>) -> (Processes, PathBuf, impl Sized) {
    let folder = command_folder(dir, 8, None);
    let at = folder.join("asks");
    asks::folder_made(&at).unwrap();
    let record = Record {
        id: 8,
        name: None,
        scope,
        log: None,
        asks: Some(at.clone()),
        approval: None,
        whole: false,
    };
    recorded_as(&folder, &record).unwrap();
    let handed = keep::handed(&folder).unwrap();
    let running = asks::heard_while_running(&folder).unwrap();
    let processes = Processes::new(ready(), None);
    let found = processes.commands_found("workspace", 1, dir).await;
    found.unwrap();
    (processes, at, (handed, running))
}

#[tokio::test]
async fn the_halos_own_log_is_told_to_an_owners_command_even_while_the_start_of_one_is_stuck() {
    let dir = tempfile::tempdir().unwrap();
    let (processes, at, _running) = found_asking(dir.path(), None).await;
    let _stuck = processes.0.starting.lock().await;
    for (reads_the_log, says) in [(true, "keeps no log"), (false, "run as the owner")] {
        let (at, words) = (at.clone(), ["logs".to_owned()]);
        let asking = tokio::task::spawn_blocking(move || asks::told(&at, &words));
        let told = Told::default();
        let awaited = Awaited {
            reads_the_log,
            ..awaited(8, None)
        };
        let answer = tokio::select! {
            answer = asking => answer.unwrap(),
            waited = processes.next("workspace", awaited, None, &told) => {
                panic!("its program heard {waited:?}")
            }
        };
        let why = answer.unwrap_err();
        assert!(why.contains(says), "{why}");
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_command_hears_what_those_the_halo_no_longer_runs_left_and_nothing_of_one_it_runs() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("21");
    let (processes, at, _running) = found_asking(dir.path(), Some(home.clone())).await;
    let mut started = [7, 8].map(|id: u64| {
        let asks = dir.path().join(KEPT).join(id.to_string()).join("asks");
        let mut sleeper = std::process::Command::new("sleep");
        sleeper.arg("600").env("HOME", &home).env_remove("TMPDIR");
        sleeper.env("DUCKTAPE_WORKSPACE", asks).spawn().unwrap()
    });
    let words = ["left".to_owned()];
    let asking = tokio::task::spawn_blocking(move || asks::told(&at, &words));
    let told = Told::default();
    let left = tokio::select! {
        left = asking => left.unwrap().unwrap(),
        waited = processes.next("workspace", awaited(8, None), Some(&home), &told) => {
            panic!("its program heard {waited:?}")
        }
    };
    let left: serde_json::Value = serde_json::from_str(&left).unwrap();
    let its = serde_json::json!({ "pid": started[0].id(), "command": "sleep 600" });
    assert_eq!(left, serde_json::json!({ "left": [its] }));
    for sleeper in &mut started {
        sleeper.kill().unwrap();
        sleeper.wait().unwrap();
    }
}

#[test]
fn process_takes_names_each_ask_this_halo_answers_and_not_the_retired_confined_one() {
    let scope = || Scope {
        folder: "21".into(),
        opened: Vec::new(),
    };
    let argv = || vec!["sh".to_owned()];
    let asks = [
        ProcessAsk::Run { argv: argv() },
        ProcessAsk::Start {
            argv: argv(),
            background: false,
        },
        ProcessAsk::Next {
            id: 1,
            every_ms: None,
        },
        ProcessAsk::Stop { id: 1 },
        ProcessAsk::NextFiles {
            id: 1,
            every_ms: None,
        },
        ProcessAsk::RunWithin {
            scope: scope(),
            argv: argv(),
        },
        ProcessAsk::StartWithin {
            scope: scope(),
            argv: argv(),
            background: false,
        },
        ProcessAsk::NextWithin {
            scope: scope(),
            id: 1,
            every_ms: None,
        },
        ProcessAsk::StopWithin {
            scope: scope(),
            id: 1,
        },
        ProcessAsk::Held { name: "a".into() },
        ProcessAsk::StartKept {
            name: "a".into(),
            scope: None,
            argv: argv(),
            background: false,
        },
        ProcessAsk::StartAsking {
            name: "a".into(),
            scope: None,
            argv: argv(),
        },
        ProcessAsk::Answer {
            scope: None,
            id: 1,
            ask: "a".into(),
            answer: Vec::new(),
        },
        ProcessAsk::PutAsked {
            scope: None,
            id: 1,
            ask: "a".into(),
            kind: "a".into(),
        },
        ProcessAsk::Steps(steps_of(Vec::new())),
        ProcessAsk::RunIn {
            env: an_env(),
            argv: vec!["a".into()],
        },
        ProcessAsk::KeptIn {
            env: an_env(),
            name: "a".into(),
            argv: vec!["a".into()],
            background: false,
        },
        ProcessAsk::AskingIn {
            env: an_env(),
            name: "a".into(),
            argv: vec!["a".into()],
        },
        ProcessAsk::AnswerIn {
            env: an_env(),
            id: 1,
            ask: "a".into(),
            answer: Vec::new(),
        },
        ProcessAsk::PutAskedIn {
            env: an_env(),
            id: 1,
            ask: "a".into(),
            kind: "a".into(),
        },
        ProcessAsk::NextIn {
            env: an_env(),
            id: 1,
            every_ms: None,
        },
        ProcessAsk::StopIn {
            env: an_env(),
            id: 1,
        },
        ProcessAsk::NextBeside {
            env: an_env(),
            id: 1,
            every_ms: None,
            held: vec!["a".into()],
        },
        ProcessAsk::StartApproved {
            name: "a".into(),
            command: "a".into(),
        },
        ProcessAsk::WriteApproved {
            id: 1,
            bytes: Vec::new(),
        },
        ProcessAsk::ReadApproved { id: 1, from: 0 },
        ProcessAsk::HearApproved {
            id: 1,
            held: Vec::new(),
        },
        ProcessAsk::AnswerApproved {
            id: 1,
            ask: "a".into(),
            answer: Vec::new(),
        },
        ProcessAsk::Used,
        ProcessAsk::StepsThatRead {
            steps: steps_of(Vec::new()),
            reads: Vec::new(),
        },
    ];
    let tags: Vec<u8> = asks.iter().map(|ask| abi::encode(ask)[0]).collect();
    assert_eq!(tags, TAKES);
}

fn an_env() -> Env {
    Env {
        scope: Scope {
            folder: "21".into(),
            opened: Vec::new(),
        },
        isolation: Isolation::Full { connect: vec![443] },
    }
}

#[test]
fn an_old_shell_ask_is_read_as_the_env_it_meant_and_a_new_one_as_it_says() {
    let scope = Scope {
        folder: "21".into(),
        opened: Vec::new(),
    };
    let ls = || vec!["ls".to_owned()];
    let within = ProcessAsk::RunWithin {
        scope: scope.clone(),
        argv: ls(),
    };
    let folder = Env {
        scope: scope.clone(),
        isolation: Isolation::Folder,
    };
    let run = Verb::Run { argv: ls() };
    assert_eq!(asked_as(within), in_env(folder, run));
    let unscoped = ProcessAsk::StartKept {
        name: "a".into(),
        scope: None,
        argv: ls(),
        background: true,
    };
    let kept_unconfined = kept(Some("a".into()), ls(), true, Carrying::Nothing);
    assert_eq!(
        asked_as(unscoped),
        in_env(placements_own(), kept_unconfined)
    );
    let plain = ProcessAsk::Run { argv: ls() };
    let run = Verb::Run { argv: ls() };
    assert_eq!(asked_as(plain), in_env(placements_own(), run));
    let next = ProcessAsk::NextIn {
        env: an_env(),
        id: 7,
        every_ms: None,
    };
    let waited = Verb::Next(awaited(7, None));
    assert_eq!(asked_as(next), in_env(an_env(), waited));
    assert_eq!(
        asked_as(ProcessAsk::Stop { id: 7 }),
        AskedAs::Stop { id: 7 }
    );
}

#[tokio::test]
async fn a_run_says_of_each_step_what_it_reads_and_an_old_ask_means_everything() {
    let step = || Step {
        argv: vec!["true".into()],
        env: Vec::new(),
        workdir: None,
        toolchain: None,
        lines: Vec::new(),
        lend: Vec::new(),
    };
    let steps = steps_of(vec![step(), step()]);
    let everything = AskedAs::Steps {
        steps: steps.clone(),
        reads: vec![Reads::Everything, Reads::Everything],
    };
    assert_eq!(asked_as(ProcessAsk::Steps(steps.clone())), everything);
    let dir = tempfile::tempdir().unwrap();
    let slot = Slot {
        service: "compute",
        placement: 1,
        place: &place(dir.path(), dir.path()),
        logs: dir.path(),
        approvals: &Row::default(),
        beyond: &seen_at(&[]),
    };
    let of_one_step = ProcessAsk::StepsThatRead {
        steps,
        reads: vec![Reads::Nothing],
    };
    let processes = Processes::new(ready(), None);
    let told = Told::default();
    let refused = processes.asked(slot, talk(), of_one_step, &told);
    assert_eq!(refused.await.unwrap_err().reason, reason::INVALID_INPUT);
}

#[tokio::test]
async fn what_goes_on_ends_once_its_computers_owner_gives_no_longer_what_it_has_open() {
    let (dir, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let [ours, theirs] = ["ours", "theirs"].map(|name| {
        let folder = std::fs::canonicalize(home.path()).unwrap().join(name);
        std::fs::create_dir(&folder).unwrap();
        folder
    });
    let given = |powers: &[Capability], folders: &[&PathBuf]| Given {
        folders: (folders.iter())
            .map(|path| Opened {
                path: path.display().to_string(),
                writable: false,
            })
            .collect(),
        ..has(powers)
    };
    let shown = |path: &Path| {
        let given = given(&[Capability::Confined], &[&ours, &theirs]);
        let place = Place {
            given: &given,
            written: &Default::default(),
            dir: dir.path(),
            home: home.path(),
        };
        let opened = Opening::of(&place).unwrap().opened(path, false).unwrap();
        vec![opened.unwrap().leads_to]
    };
    let sleeps = |id, shown: Option<Shown>| {
        let folder = command_folder(dir.path(), id, None);
        if let Some(shown) = shown {
            shown.kept(&folder).unwrap();
        }
        (
            folder,
            command_kept(dir.path(), id, None, &["/bin/sleep", "100000"]),
        )
    };
    let in_ours = sleeps(7, Some(Shown::in_an_env(shown(&ours))));
    let in_theirs = sleeps(8, Some(Shown::in_an_env(shown(&theirs))));
    let from_before = sleeps(9, None);
    let run = dir.path().join(COMPUTE).join(RUNS).join("9-1");
    std::fs::create_dir_all(&run).unwrap();
    Shown::of_a_run(shown(&ours)).kept(&run).unwrap();
    let handed = keep::handed(&run).unwrap();
    let steps = {
        let run = run.clone();
        let mut sleep = std::process::Command::new("/bin/sleep");
        sleep.arg("100000");
        std::thread::spawn(move || {
            let _ = keep::kept(&run, &Keeping::Answered, vec![sleep], handed, None);
        })
    };
    while !keep::running(&run)
        || [&in_ours, &in_theirs, &from_before]
            .iter()
            .any(|(folder, _)| !keep::running(folder))
    {
        std::thread::yield_now();
    }
    let processes = Processes::new(ready(), None);
    let holds = async |given: Given| {
        let judged = [Judged {
            program: "workspace".into(),
            dir: dir.path().to_owned(),
            given,
        }];
        let row = Row::default();
        let judged = processes.no_longer_let_stopped(5, all_of(home.path(), &judged), &row);
        judged.await.unwrap();
    };
    let both = [Capability::Confined, Capability::Process];
    holds(given(&both, &[&ours])).await;
    in_theirs.1.join().unwrap();
    from_before.1.join().unwrap();
    assert!(keep::running(&in_ours.0) && keep::running(&run));
    holds(given(&[Capability::Process], &[&ours])).await;
    in_ours.1.join().unwrap();
    assert!(keep::running(&run));
    holds(given(&[Capability::Process], &[])).await;
    steps.join().unwrap();
}

#[tokio::test]
async fn a_command_run_whole_is_stopped_by_the_halo_that_finds_it_since_nobody_waits_for_its_end() {
    let dir = tempfile::tempdir().unwrap();
    let keeper = command_kept(dir.path(), 7, None, &["/bin/sleep", "100000"]);
    let folder = dir.path().join(KEPT).join("7");
    let record = Record {
        whole: true,
        ..recorded(&folder).unwrap()
    };
    recorded_as(&folder, &record).unwrap();
    while !keep::running(&folder) {
        std::thread::yield_now();
    }
    let processes = Processes::new(ready(), None);
    let found = processes.commands_found("workspace", 1, dir.path());
    found.await.unwrap();
    keeper.join().unwrap();
    assert!(processes.commands().runs.is_empty());
    while folder.exists() {
        std::thread::yield_now();
    }
}
