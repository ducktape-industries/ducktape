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
    let shown = std::fs::symlink_metadata(folder.join(FOLDER).join(NAME)).unwrap();
    assert!(shown.file_type().is_symlink());
}

#[tokio::test]
async fn an_ask_written_whole_is_heard_and_its_answer_reaches_the_command_that_waits() {
    let (_dir, at) = mailbox();
    let asks = Asks::opened(&at).unwrap();
    let asking = at.clone();
    let command = tokio::task::spawn_blocking(move || {
        let asked = Asked::Query {
            program: "files".to_owned(),
            query: json!("head"),
        };
        asked_at(&asking, &asked)
    });
    let Waited::Asked { ask, body } = asks.next().await.unwrap() else {
        panic!("no ask was heard");
    };
    let body: Value = serde_json::from_slice(&body).unwrap();
    let query = json!({ "query": { "program": "files", "query": "head" } });
    assert_eq!(body, query);
    answered(&at, &ask, br#"{"answered":{"height":7}}"#)
        .await
        .unwrap();
    assert_eq!(command.await.unwrap(), Ok(r#"{"height":7}"#.to_owned()));
    assert!(!at.join(named(&ask, ASK)).exists());
    assert!(!at.join(named(&ask, ANSWER)).exists());
}

#[tokio::test]
async fn a_refused_answer_reaches_the_command_as_its_refusal() {
    let (_dir, at) = mailbox();
    let asks = Asks::opened(&at).unwrap();
    let asking = at.clone();
    let command = tokio::task::spawn_blocking(move || {
        let asked = Asked::Call {
            program: "identity".to_owned(),
            op: json!({ "set_manager": {} }),
        };
        asked_at(&asking, &asked)
    });
    let Waited::Asked { ask, .. } = asks.next().await.unwrap() else {
        panic!("no ask was heard");
    };
    answered(&at, &ask, br#"{"refused":"no"}"#).await.unwrap();
    assert_eq!(command.await.unwrap(), Err("no".to_owned()));
}

#[tokio::test]
async fn an_ask_that_is_a_link_is_never_read_and_one_beside_it_is() {
    let (dir, at) = mailbox();
    let secret = secret_in(dir.path());
    std::os::unix::fs::symlink(&secret, at.join(named("aa", ASK))).unwrap();
    std::fs::write(at.join(named("bb", ASK)), "{}").unwrap();
    let asks = Asks::opened(&at).unwrap();
    let heard = asks.next().await.unwrap();
    let beside = Waited::Asked {
        ask: "bb".to_owned(),
        body: b"{}".to_vec(),
    };
    assert_eq!(heard, beside);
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
