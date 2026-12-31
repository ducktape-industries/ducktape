use std::collections::BTreeSet;

use commonware_codec::Encode as _;
use commonware_cryptography::Signer as _;
use tokio::io::AsyncReadExt as _;

use super::*;

fn mailbox() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().join("asks");
    folder_made(&at).unwrap();
    (dir, at)
}

fn secret_in(dir: &Path) -> PathBuf {
    let secret = dir.join("secret");
    std::fs::write(&secret, "key").unwrap();
    secret
}

#[test]
fn a_commands_asks_folder_is_in_its_kept_folder_and_opened_to_it_for_writing_there_alone() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("kept").join("7");
    std::fs::create_dir_all(&folder).unwrap();
    let asking = Asking::made(dir.path(), &folder).unwrap();
    assert_eq!(asking.at(), folder.join(FOLDER));
    let within = asking.opened(Within::default());
    assert_eq!(within.write, vec![folder.join(FOLDER)]);
    for name in ["ducktape", "git-remote-duck"] {
        let shown = std::fs::read_link(folder.join(FOLDER).join(name)).unwrap();
        assert_eq!(shown, asking.image.program);
    }
}

#[test]
fn no_verb_lent_to_a_command_is_a_word_a_halo_starts_its_own_program_with() {
    let lent: BTreeSet<&str> = (USAGE.split(" | "))
        .map(|line| line.split(' ').nth(1).unwrap())
        .collect();
    assert_eq!(
        lent,
        BTreeSet::from([
            "blob", "call", "end", "left", "logs", "query", "relay", "seal"
        ])
    );
    assert!(lent.is_disjoint(&BTreeSet::from(crate::CHILD_VERBS)));
}

#[test]
fn a_node_started_from_a_command_is_not_taken_for_the_ducktape_lent_to_it() {
    let asks = Path::new("/ws/halo/kept/7/asks");
    for lent in ["ducktape", "/ws/halo/kept/7/asks/ducktape"] {
        assert!(is_lent(Path::new(lent), asks), "{lent}");
    }
    let nodes = [
        "./ducktape-linux-x86_64",
        "./ducktape",
        "/ws/bin/ducktape",
        "/ws/core/running/25e65a6d/ducktape",
    ];
    for node in nodes {
        assert!(!is_lent(Path::new(node), asks), "{node}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_command_keeps_the_ducktape_it_was_lent_when_a_later_start_clears_its_halos_images() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("kept").join("7");
    std::fs::create_dir_all(&folder).unwrap();
    let asking = Asking::made(dir.path(), &folder).unwrap();
    std::fs::remove_dir_all(dir.path().join("images")).unwrap();
    let lent = std::fs::metadata(asking.at().join(NAME)).unwrap();
    assert!(lent.is_file());
    let within = asking.opened(Within::default());
    assert!(within.read.contains(&folder.join(keep::IMAGE)));
}

#[tokio::test]
async fn an_ask_written_whole_is_heard_and_its_answer_reaches_the_command_that_waits() {
    let (dir, at) = mailbox();
    let _running = heard_while_running(dir.path()).unwrap();
    let asks = Asks::opened(&at).unwrap();
    let asking = at.clone();
    let command = tokio::task::spawn_blocking(move || {
        let asked = Asked::Query {
            program: "files".to_owned(),
            query: json!("head"),
        };
        asked_at(&asking, &asked)
    });
    let (ask, body) = heard(&asks).await;
    let body: Value = serde_json::from_slice(&body).unwrap();
    let query = json!({ "query": { "program": "files", "query": "head" } });
    assert_eq!(body, query);
    answered(&at, &ask, br#"{"answered":{"height":7}}"#)
        .await
        .unwrap();
    assert_eq!(command.await.unwrap(), Ok(json!({ "height": 7 })));
    assert!(!at.join(named(&ask, ASK)).exists());
    assert!(!at.join(named(&ask, ANSWER)).exists());
}

#[tokio::test]
async fn what_earlier_commands_left_is_asked_of_the_halo_and_no_program_hears_it() {
    let (dir, at) = mailbox();
    let _running = heard_while_running(dir.path()).unwrap();
    let asks = Asks::opened(&at).unwrap();
    let asking = at.clone();
    let command = tokio::task::spawn_blocking(move || {
        let words = ["left".to_owned()];
        let left = asked_at(&asking, &Asked::read(&words).unwrap());
        let words = ["query", "files", "\"head\""].map(str::to_owned);
        (left, asked_at(&asking, &Asked::read(&words).unwrap()))
    });
    let Heard::OfHalo { ask, asked } = asks.next(&[]).await.unwrap() else {
        panic!("a program heard what the halo answers");
    };
    assert_eq!(asked, OfHalo::Left);
    let answer = earlier(None, None, dir.path(), &BTreeSet::new());
    answered_here(&at, &ask, answer).await.unwrap();
    let (ask, body) = heard(&asks).await;
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert!(body.get("query").is_some());
    answered(&at, &ask, br#"{"answered":7}"#).await.unwrap();
    let (left, head) = command.await.unwrap();
    assert!(left.unwrap_err().contains("not confined"));
    assert_eq!(head, Ok(json!(7)));
}

#[test]
fn a_process_is_ended_by_its_id_at_once_only_where_that_is_asked() {
    let read = |words: &[&str]| {
        let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        Asked::read(&words).map(|asked| asked.body())
    };
    let end = |now| json!({ "end": { "pid": 7, "now": now } });
    assert_eq!(read(&["end", "7"]), Ok(end(false)));
    assert_eq!(read(&["end", "7", "--now"]), Ok(end(true)));
    assert!(
        read(&["end", "node"])
            .unwrap_err()
            .contains("no process id")
    );
}

#[tokio::test]
async fn the_halos_own_log_is_asked_of_the_halo_and_printed_line_by_line() {
    let (dir, at) = mailbox();
    let _running = heard_while_running(dir.path()).unwrap();
    let asks = Asks::opened(&at).unwrap();
    let asking = at.clone();
    let command = tokio::task::spawn_blocking(move || {
        let words = |count: &[&str]| -> Vec<String> {
            let logs = std::iter::once(&"logs").chain(count);
            logs.map(|word| (*word).to_owned()).collect()
        };
        (told(&asking, &words(&["2"])), told(&asking, &words(&[])))
    });
    for newest in [2, LOG_LINES] {
        let Heard::OfHalo { ask, asked } = asks.next(&[]).await.unwrap() else {
            panic!("a program heard what the halo answers");
        };
        assert_eq!(asked, OfHalo::Logs { newest });
        let lines = Ok(json!("INFO first\nWARN \"second\""));
        answered_here(&at, &ask, lines).await.unwrap();
    }
    let lines = Ok("INFO first\nWARN \"second\"".to_owned());
    assert_eq!(command.await.unwrap(), (lines.clone(), lines));
}

#[tokio::test]
async fn a_refused_answer_reaches_the_command_as_its_refusal() {
    let (dir, at) = mailbox();
    let _running = heard_while_running(dir.path()).unwrap();
    let asks = Asks::opened(&at).unwrap();
    let asking = at.clone();
    let command = tokio::task::spawn_blocking(move || {
        let asked = Asked::Call {
            program: "identity".to_owned(),
            op: json!({ "set_manager": {} }),
        };
        asked_at(&asking, &asked)
    });
    let (ask, _) = heard(&asks).await;
    answered(&at, &ask, br#"{"refused":"no"}"#).await.unwrap();
    assert_eq!(command.await.unwrap(), Err("no".to_owned()));
}

fn head_asked(at: &Path) -> tokio::task::JoinHandle<Result<Value, String>> {
    let at = at.to_owned();
    let asked = Asked::Query {
        program: "files".to_owned(),
        query: json!("head"),
    };
    tokio::task::spawn_blocking(move || asked_at(&at, &asked))
}

async fn heard(asks: &Asks) -> (String, Vec<u8>) {
    heard_beside(asks, &[]).await
}

async fn heard_beside(asks: &Asks, held: &[String]) -> (String, Vec<u8>) {
    let heard = asks.next(held).await.unwrap();
    let Heard::OfProgram(ApprovedAsk { ask, body }) = heard else {
        panic!("no ask of a program was heard");
    };
    (ask, body)
}

#[tokio::test]
async fn lines_are_asked_as_they_come_and_each_answer_is_told_as_it_comes() {
    let (_dir, at) = mailbox();
    let asks = Asks::opened(&at).unwrap();
    let (told, mut answers) = tokio::sync::mpsc::unbounded_channel();
    let asking = at.clone();
    let relaying = tokio::task::spawn_blocking(move || {
        let lines = "{\"id\":1}\n\n{\"id\":2}\nnobody answers this\n";
        relayed(&asking, lines.as_bytes(), |answer| {
            told.send(answer).unwrap()
        })
    });
    let mut held = Vec::new();
    for line in ["{\"id\":1}", "{\"id\":2}", "nobody answers this"] {
        let (ask, body) = heard_beside(&asks, &held).await;
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body, json!({ "line": line }));
        held.push(ask);
    }
    let answer = async |place: usize, answer: Value| {
        answered_here(&at, &held[place], Ok(answer)).await.unwrap();
    };
    answer(1, json!({ "second": true })).await;
    assert_eq!(answers.recv().await, Some(json!({ "second": true })));
    answer(2, Value::Null).await;
    answer(0, json!({ "first": true })).await;
    assert_eq!(answers.recv().await, Some(json!({ "first": true })));
    assert_eq!(relaying.await.unwrap(), Ok(()));
    assert_eq!(answers.recv().await, None);
}

#[tokio::test]
async fn asks_are_heard_in_the_order_they_were_made_by_a_halo_started_since_too() {
    const ASKS: u8 = 32;
    let (_dir, at) = mailbox();
    for place in 0..ASKS {
        let token = after_every_ask(&at).unwrap();
        written(&at, &token, &json!(place)).unwrap();
    }
    let mut order = Vec::new();
    for _ in 0..ASKS {
        let asks = Asks::opened(&at).unwrap();
        let (ask, body) = heard(&asks).await;
        assert_eq!(heard(&asks).await.0, ask);
        answered(&at, &ask, b"{}").await.unwrap();
        order.push(serde_json::from_slice::<u8>(&body).unwrap());
    }
    assert_eq!(order, (0..ASKS).collect::<Vec<_>>());
}

#[tokio::test]
async fn a_caller_that_holds_asks_already_hears_the_first_it_does_not_hold() {
    let (_dir, at) = mailbox();
    let mut made = Vec::new();
    for place in 0..3u8 {
        let token = after_every_ask(&at).unwrap();
        written(&at, &token, &json!(place)).unwrap();
        made.push(token);
    }
    let asks = Asks::opened(&at).unwrap();
    let mut held = Vec::new();
    for token in &made {
        let (ask, _) = heard_beside(&asks, &held).await;
        assert_eq!(&ask, token);
        held.push(ask);
    }
    answered(&at, &made[1], b"{}").await.unwrap();
    assert_eq!(heard(&asks).await.0, made[0]);
}

#[tokio::test]
async fn an_asker_waits_on_while_its_command_runs_whatever_becomes_of_the_halo() {
    let (dir, at) = mailbox();
    let _running = heard_while_running(dir.path()).unwrap();
    let asks = Asks::opened(&at).unwrap();
    let asker = head_asked(&at);
    let (ask, _) = heard(&asks).await;
    drop(asks);
    let restarted = Asks::opened(&at).unwrap();
    assert_eq!(heard(&restarted).await.0, ask);
    answered(&at, &ask, br#"{"answered":7}"#).await.unwrap();
    assert_eq!(asker.await.unwrap(), Ok(json!(7)));
}

#[tokio::test]
async fn an_asker_ends_with_the_command_it_was_asked_in_and_takes_its_ask_with_it() {
    let (dir, at) = mailbox();
    let running = heard_while_running(dir.path()).unwrap();
    let asks = Asks::opened(&at).unwrap();
    let asker = head_asked(&at);
    let (ask, _) = heard(&asks).await;
    drop(running);
    let ended = asker.await.unwrap().unwrap_err();
    assert!(ended.contains("has ended"), "{ended}");
    assert!(!at.join(named(&ask, ASK)).exists());
    assert!(!at.join(named(&ask, ANSWER)).exists());
}

#[test]
fn an_ask_in_a_folder_no_keeper_holds_is_refused_before_it_is_made() {
    let (_dir, at) = mailbox();
    let asked = Asked::Query {
        program: "files".to_owned(),
        query: json!("head"),
    };
    let refused = asked_at(&at, &asked).unwrap_err();
    assert!(refused.contains("cannot be waited on"), "{refused}");
    assert_eq!(pending(&at, &[]).unwrap(), None);
}

#[tokio::test]
async fn an_ask_that_is_a_link_is_never_read_and_one_beside_it_is() {
    let (dir, at) = mailbox();
    let secret = secret_in(dir.path());
    std::os::unix::fs::symlink(&secret, at.join(named("aa", ASK))).unwrap();
    std::fs::write(at.join(named("bb", ASK)), "{}").unwrap();
    let asks = Asks::opened(&at).unwrap();
    assert_eq!(heard(&asks).await, ("bb".to_owned(), b"{}".to_vec()));
    assert!(std::fs::symlink_metadata(at.join(named("aa", ASK))).is_err());
}

#[tokio::test]
async fn an_answer_to_an_asker_that_left_is_dropped_with_its_ask() {
    let (_dir, at) = mailbox();
    fifo(&at.join(named("dd", ANSWER))).unwrap();
    std::fs::write(at.join(named("dd", ASK)), "{}").unwrap();
    answered(&at, "dd", b"{}").await.unwrap();
    assert!(!at.join(named("dd", ASK)).exists());
    let refused = answered(&at, "../dd", b"{}").await.unwrap_err();
    assert_eq!(refused.reason, reason::INVALID_INPUT);
}

#[tokio::test]
async fn an_asker_that_leaves_in_the_middle_of_its_answer_is_dropped_with_its_ask() {
    let (_dir, at) = mailbox();
    let waiting = Waiting::opened(&at.join(named("ee", ANSWER))).unwrap();
    std::fs::write(at.join(named("ee", ASK)), "{}").unwrap();
    let mut asker = pipe::Receiver::from_file(waiting.0).unwrap();
    let longer_than_a_pipe_holds = vec![0; 4 << 20];
    let mut its_length = [0; 8];
    let answering = answered(&at, "ee", &longer_than_a_pipe_holds);
    tokio::pin!(answering);
    tokio::select! {
        ended = &mut answering => panic!("the answer ended before its asker left: {ended:?}"),
        read = asker.read_exact(&mut its_length) => { read.unwrap(); }
    }
    drop(asker);
    answering.await.unwrap();
    assert!(!at.join(named("ee", ASK)).exists());
}

#[test]
fn a_put_copied_in_as_a_plain_file_is_taken_whole() {
    let (dir, at) = mailbox();
    let staged = at.join(named("cc", PUT));
    std::fs::write(&staged, "bytes").unwrap();
    let into = dir.path().join(BLOBS).join("cc");
    let (entry, size, path) = taken(&staged, &into, "any").unwrap();
    assert_eq!((entry.kind.as_str(), size), ("any", 5));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "bytes");
    assert_eq!(std::fs::read_to_string(&staged).unwrap(), "bytes");
    let again = taken(&staged, &into, "any").unwrap();
    assert_eq!(again.1, 5);
}

#[test]
fn a_put_copied_in_as_a_link_is_refused_and_not_kept() {
    let (dir, at) = mailbox();
    let secret = secret_in(dir.path());
    let staged = at.join(named("cc", PUT));
    std::os::unix::fs::symlink(&secret, &staged).unwrap();
    let into = dir.path().join(BLOBS).join("cc");
    assert!(taken(&staged, &into, "any").is_err());
    assert!(std::fs::symlink_metadata(&into).is_err());
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "key");
}

#[test]
fn a_value_is_sealed_in_the_command_and_asks_nobody() {
    let node = commonware_cryptography::ed25519::PrivateKey::from_seed(5);
    let public = hex::encode(node.public_key());
    let words = |text: &str| text.split(' ').map(str::to_owned).collect::<Vec<_>>();
    let asked = words(&format!("model {public} 15/key"));
    let file = hex::decode(sealed(&asked, &b"token"[..]).unwrap()).unwrap();
    let seed: [u8; delivery::KEY] = node.encode()[..].try_into().unwrap();
    let opened = delivery::open_as_node(&seed, &file).unwrap();
    let inside: abi::role::halo::Sealed = abi::decode(&opened).unwrap();
    assert_eq!(inside.program, "model");
    assert_eq!(
        sealed(&words("model"), &b"token"[..]),
        Err(USAGE.to_owned())
    );
}

#[test]
fn each_ask_names_its_program_and_what_it_asks_and_anything_else_is_its_usage() {
    let words = |text: &str| text.split(' ').map(str::to_owned).collect::<Vec<_>>();
    let call = Asked::read(&words(r#"call chat {"join":{}}"#)).unwrap();
    let said = json!({ "call": { "program": "chat", "op": { "join": {} } } });
    assert_eq!(call.body(), said);
    let put = Asked::read(&words("blob put web dist.tar")).unwrap();
    assert_eq!(put.body(), json!({ "blob_put": { "kind": "web" } }));
    assert_eq!(
        Asked::read(&words("call chat")).err(),
        Some(USAGE.to_owned())
    );
    assert!(Asked::read(&words("query chat not-json")).is_err());
}
