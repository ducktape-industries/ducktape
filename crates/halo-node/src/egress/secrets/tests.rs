use abi::reason;
use abi::role::egress::SecretAsk;

use super::Secrets;

fn got(answer: Vec<u8>) -> Option<Vec<u8>> {
    abi::decode(&answer).unwrap()
}

#[tokio::test]
async fn a_put_secret_is_got_back_and_an_unput_one_is_none() {
    let home = tempfile::tempdir().unwrap();
    let secrets = Secrets::at(home.path());
    let get = |name: &str| SecretAsk::Get {
        name: name.to_owned(),
    };
    assert_eq!(got(secrets.asked("models", get("a")).await.unwrap()), None);
    let put = SecretAsk::Put {
        name: "a".to_owned(),
        value: b"token".to_vec(),
    };
    secrets.asked("models", put).await.unwrap();
    let read = got(secrets.asked("models", get("a")).await.unwrap());
    assert_eq!(read, Some(b"token".to_vec()));
    assert_eq!(got(secrets.asked("codex", get("a")).await.unwrap()), None);
}

#[cfg(unix)]
#[tokio::test]
async fn a_put_secret_is_its_owners_alone() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = tempfile::tempdir().unwrap();
    let secrets = Secrets::at(home.path());
    let put = SecretAsk::Put {
        name: "a".to_owned(),
        value: b"token".to_vec(),
    };
    secrets.asked("models", put).await.unwrap();
    let path = home.path().join("service-secrets/models/a");
    let mode = std::fs::metadata(path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[tokio::test]
async fn a_name_that_leaves_its_folder_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let secrets = Secrets::at(home.path());
    for name in ["../a", ".a", "", "a/b"] {
        let get = SecretAsk::Get {
            name: name.to_owned(),
        };
        let refused = secrets.asked("models", get).await.unwrap_err();
        assert_eq!(refused.reason, reason::INVALID_INPUT, "{name}");
    }
    let get = SecretAsk::Get {
        name: "a".to_owned(),
    };
    let refused = secrets.asked("..", get).await.unwrap_err();
    assert_eq!(refused.reason, reason::INVALID_INPUT);
}
