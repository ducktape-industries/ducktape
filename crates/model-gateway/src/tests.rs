use std::sync::Mutex;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::grant::{Exchange, Exchanged};
use crate::login::{challenge, pasted_parts};
use crate::{Account, Auth, Gateway, Grant, LoginFacts, Pin, Refused};

type Asked = (String, Vec<(String, String)>);

struct Provider {
    asked: Mutex<Vec<Asked>>,
    answers: Mutex<Vec<Exchanged>>,
}

impl Provider {
    fn answering(bodies: Vec<serde_json::Value>) -> Provider {
        let answers = bodies.into_iter().rev().map(|body| Exchanged {
            status: 200,
            body: body.to_string().into_bytes(),
        });
        Provider {
            asked: Mutex::new(Vec::new()),
            answers: Mutex::new(answers.collect()),
        }
    }

    fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }
}

impl Exchange for Provider {
    async fn post(
        &self,
        url: &str,
        _form: bool,
        fields: &[(String, String)],
    ) -> Result<Exchanged, String> {
        self.asked
            .lock()
            .unwrap()
            .push((url.to_owned(), fields.to_vec()));
        self.answers
            .lock()
            .unwrap()
            .pop()
            .ok_or_else(|| "no answer".to_owned())
    }
}

fn field(fields: &[(String, String)], name: &str) -> String {
    fields
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
        .unwrap()
}

fn gateway() -> (tempfile::TempDir, Gateway) {
    let dir = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(dir.path().join("model-accounts.json")).unwrap();
    (dir, gateway)
}

fn keyed(name: &str, service: &str) -> Account {
    Account {
        name: name.into(),
        service: service.into(),
        base: "https://api.example.com".into(),
        auth: Auth::Key {
            header: "x-api-key".into(),
            value: format!("key-{name}"),
        },
        headers: Vec::new(),
        owner: None,
        needs_login: false,
    }
}

fn granted(expires_at: u64) -> Account {
    Account {
        name: "sub".into(),
        service: "model".into(),
        base: "https://api.example.com".into(),
        auth: Auth::Grant(Grant {
            header: "authorization".into(),
            prefix: "Bearer ".into(),
            access: "old-access".into(),
            expires_at,
            refresh: "old-refresh".into(),
            token_url: "https://auth.example.com/token".into(),
            client_id: "client".into(),
            form: false,
        }),
        headers: vec![("extra".into(), "yes".into())],
        owner: None,
        needs_login: false,
    }
}

fn facts() -> LoginFacts {
    LoginFacts {
        name: "me".into(),
        service: "model".into(),
        base: "https://api.example.com".into(),
        header: "authorization".into(),
        prefix: "Bearer ".into(),
        headers: Vec::new(),
        claims: vec![("account-id".into(), "/auth/account".into())],
        authorize_url: "https://auth.example.com/authorize".into(),
        token_url: "https://auth.example.com/token".into(),
        client_id: "client".into(),
        scopes: vec!["models".into()],
        redirect_uri: "http://localhost:1455/callback".into(),
        form: true,
        params: Vec::new(),
    }
}

fn id_token(claims: serde_json::Value) -> String {
    format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims.to_string()))
}

#[test]
fn a_pin_names_one_account_and_a_preference_puts_its_account_first() {
    let (_dir, gateway) = gateway();
    for (name, service) in [("a", "model"), ("b", "model"), ("c", "other")] {
        gateway.add(keyed(name, service)).unwrap();
    }
    assert_eq!(gateway.candidates("model", &Pin::Any), ["a", "b"]);
    assert_eq!(gateway.candidates("model", &Pin::Only("b".into())), ["b"]);
    assert_eq!(
        gateway.candidates("model", &Pin::Prefer("b".into())),
        ["b", "a"]
    );
    assert!(
        gateway
            .candidates("model", &Pin::Only("c".into()))
            .is_empty()
    );
}

#[test]
fn accounts_outlive_the_gateway_and_a_name_is_held_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model-accounts.json");
    Gateway::open(path.clone())
        .unwrap()
        .add(keyed("a", "model"))
        .unwrap();
    let reopened = Gateway::open(path.clone()).unwrap();
    assert_eq!(reopened.pool("model"), ["a"]);
    assert!(matches!(
        reopened.add(keyed("a", "model")),
        Err(Refused::Held(_))
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[tokio::test]
async fn a_key_is_sent_as_its_header_without_asking_anyone() {
    let (_dir, gateway) = gateway();
    gateway.add(keyed("a", "model")).unwrap();
    let provider = Provider::answering(Vec::new());
    let (base, headers) = gateway.reach("a", &provider, 0, false).await.unwrap();
    assert_eq!(base, "https://api.example.com");
    assert_eq!(headers, [("x-api-key".to_owned(), "key-a".to_owned())]);
    assert!(provider.asked().is_empty());
}

#[tokio::test]
async fn a_grant_near_its_expiry_is_refreshed_and_its_rotated_token_kept() {
    let (dir, gateway) = gateway();
    gateway.add(granted(30_000)).unwrap();
    let fresh = serde_json::json!({ "access_token": "new-access", "refresh_token": "new-refresh", "expires_in": 3600 });
    let provider = Provider::answering(vec![fresh]);
    let (_, headers) = gateway.reach("sub", &provider, 0, false).await.unwrap();
    assert!(headers.contains(&("authorization".to_owned(), "Bearer new-access".to_owned())));
    assert!(headers.contains(&("extra".to_owned(), "yes".to_owned())));
    let asked = provider.asked();
    assert_eq!(field(&asked[0].1, "refresh_token"), "old-refresh");
    assert!(asked[0].1.iter().all(|(key, _)| key != "scope"));
    let reopened = Gateway::open(dir.path().join("model-accounts.json")).unwrap();
    let Auth::Grant(kept) = reopened.account("sub").unwrap().auth else {
        panic!()
    };
    assert_eq!(
        (kept.refresh.as_str(), kept.expires_at),
        ("new-refresh", 3_600_000)
    );
}

#[tokio::test]
async fn a_kept_grant_that_names_its_login_scopes_refreshes_without_asking_for_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model-accounts.json");
    let mut kept = serde_json::to_value([granted(0)]).unwrap();
    let scopes = ["org:create_api_key", "user:profile", "user:inference"];
    kept[0]["auth"]["grant"]["scopes"] = serde_json::json!(scopes);
    std::fs::write(&path, kept.to_string()).unwrap();
    let gateway = Gateway::open(path).unwrap();
    let fresh = serde_json::json!({ "access_token": "new-access", "expires_in": 3600 });
    let provider = Provider::answering(vec![fresh]);
    let (_, headers) = gateway.reach("sub", &provider, 0, false).await.unwrap();
    assert!(headers.contains(&("authorization".to_owned(), "Bearer new-access".to_owned())));
    let asked = provider.asked();
    assert!(asked[0].1.iter().all(|(key, _)| key != "scope"));
}

#[tokio::test]
async fn a_fresh_grant_is_refreshed_only_when_the_provider_refused_it() {
    let (_dir, gateway) = gateway();
    gateway.add(granted(10_000_000)).unwrap();
    let fresh = serde_json::json!({ "access_token": "again" });
    let provider = Provider::answering(vec![fresh]);
    let (_, headers) = gateway.reach("sub", &provider, 0, false).await.unwrap();
    assert!(headers.contains(&("authorization".to_owned(), "Bearer old-access".to_owned())));
    let (_, headers) = gateway.reach("sub", &provider, 0, true).await.unwrap();
    assert!(headers.contains(&("authorization".to_owned(), "Bearer again".to_owned())));
    let Auth::Grant(kept) = gateway.account("sub").unwrap().auth else {
        panic!()
    };
    assert_eq!(kept.refresh, "old-refresh");
}

#[tokio::test]
async fn a_login_trades_the_pasted_redirect_for_a_grant_with_its_claimed_headers() {
    let (_dir, gateway) = gateway();
    let begun = gateway.begin_login(facts(), None).unwrap();
    let url = url::Url::parse(&begun.url).unwrap();
    let query: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    let state = field(&query, "state");
    assert_eq!(field(&query, "code_challenge_method"), "S256");
    let tokens = serde_json::json!({
        "access_token": "access",
        "refresh_token": "refresh",
        "expires_in": 60,
        "id_token": id_token(serde_json::json!({ "auth": { "account": "acct-1" } })),
    });
    let provider = Provider::answering(vec![tokens]);
    let pasted = format!("http://localhost:1455/callback?code=the-code&state={state}");
    let name = gateway
        .finish_login(&begun.login, &pasted, &provider, 1_000, None)
        .await
        .unwrap();
    assert_eq!(name, "me");
    let asked = provider.asked();
    let verifier = field(&asked[0].1, "code_verifier");
    assert_eq!(challenge(&verifier), field(&query, "code_challenge"));
    assert_eq!(field(&asked[0].1, "code"), "the-code");
    let account = gateway.account("me").unwrap();
    assert_eq!(
        account.headers,
        [("account-id".to_owned(), "acct-1".to_owned())]
    );
    assert!(matches!(
        gateway
            .finish_login(&begun.login, &pasted, &provider, 1_000, None)
            .await,
        Err(Refused::NoLogin(_))
    ));
}

#[tokio::test]
async fn a_code_pasted_from_another_login_is_refused_before_the_provider_is_asked() {
    let (_dir, gateway) = gateway();
    let begun = gateway.begin_login(facts(), None).unwrap();
    let provider = Provider::answering(Vec::new());
    let refused = gateway
        .finish_login(&begun.login, "code#not-this-state", &provider, 0, None)
        .await;
    assert!(matches!(refused, Err(Refused::Mismatched(_))));
    assert!(provider.asked().is_empty());
}

#[test]
fn a_pasted_code_reads_as_a_redirect_a_code_and_state_or_a_bare_code() {
    assert_eq!(
        pasted_parts("https://x/cb?code=c&state=s"),
        ("c".into(), Some("s".into()))
    );
    assert_eq!(pasted_parts(" c#s "), ("c".into(), Some("s".into())));
    assert_eq!(pasted_parts("c"), ("c".into(), None));
}

#[tokio::test]
async fn a_grant_the_provider_refuses_leaves_the_pool_until_its_owner_signs_in_again() {
    let (_dir, gateway) = gateway();
    gateway.add(keyed("key", "model")).unwrap();
    gateway
        .add(Account {
            owner: Some(5),
            ..granted(0)
        })
        .unwrap();
    assert_eq!(gateway.pool("model"), ["key", "sub"]);
    let provider = Provider {
        asked: Mutex::new(Vec::new()),
        answers: Mutex::new(vec![Exchanged {
            status: 400,
            body: b"{\"error\":\"invalid_grant\"}".to_vec(),
        }]),
    };
    let reached = gateway.reach("sub", &provider, 0, false).await;
    assert!(matches!(reached, Err(Refused::Lapsed(_))));
    assert_eq!(gateway.pool("model"), ["key"]);
    assert!(gateway.needs_login("sub"));
    let others = LoginFacts {
        name: "sub".into(),
        ..facts()
    };
    assert!(matches!(
        gateway.begin_login(others.clone(), Some(6)),
        Err(Refused::Held(_))
    ));
    assert!(gateway.begin_login(others, Some(5)).is_ok());
}

#[tokio::test]
async fn a_login_is_finished_only_by_whoever_began_it() {
    let (_dir, gateway) = gateway();
    let begun = gateway.begin_login(facts(), Some(5)).unwrap();
    let provider = Provider::answering(Vec::new());
    let refused = gateway
        .finish_login(&begun.login, "code", &provider, 0, Some(6))
        .await;
    assert!(matches!(refused, Err(Refused::NoLogin(_))));
    let refused = gateway
        .finish_login(&begun.login, "code#not-this-state", &provider, 0, Some(5))
        .await;
    assert!(matches!(refused, Err(Refused::Mismatched(_))));
}

#[test]
fn whether_members_may_add_accounts_outlives_the_gateway() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model-accounts.json");
    let gateway = Gateway::open(path.clone()).unwrap();
    assert!(!gateway.members_add());
    gateway.set_members_add(true).unwrap();
    assert!(Gateway::open(path).unwrap().members_add());
}

#[tokio::test]
async fn an_askers_new_login_ends_its_earlier_one_and_no_one_elses() {
    let (_dir, gateway) = gateway();
    let earlier = gateway.begin_login(facts(), Some(5)).unwrap();
    let operators = gateway.begin_login(facts(), None).unwrap();
    gateway.begin_login(facts(), Some(5)).unwrap();
    let provider = Provider::answering(Vec::new());
    let ended = gateway
        .finish_login(&earlier.login, "code", &provider, 0, Some(5))
        .await;
    assert!(matches!(ended, Err(Refused::NoLogin(_))));
    let kept = gateway
        .finish_login(&operators.login, "code#not-this-state", &provider, 0, None)
        .await;
    assert!(matches!(kept, Err(Refused::Mismatched(_))));
}
