use super::*;
use noded::Workspace;

const GATEWAY: &str = "[services.model]\ngateway = true\n";

fn opened_station(text: &str) -> (tempfile::TempDir, Station) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    std::fs::write(workspace.dir().join("egress.toml"), text).unwrap();
    let station = Station::open(workspace).unwrap();
    (dir, station)
}

fn sealed(station: &Station, secret: &str) -> Sealed {
    let (from, text) =
        node_seal::seal(station.accounts().seal.public(), secret.as_bytes()).unwrap();
    Sealed { from, text }
}

fn add(name: &str, service: &str, key: Sealed) -> AccountsAsk {
    AccountsAsk::AddKey {
        name: name.into(),
        service: service.into(),
        base: "https://api.example".into(),
        header: "x-api-key".into(),
        key,
        headers: Vec::new(),
    }
}

async fn page(station: &Station, after: Option<String>) -> (Vec<String>, Option<String>) {
    let listed = answer(
        station,
        AccountsAsk::List {
            after,
            limit: Some(2),
        },
    )
    .await;
    let Ok(AccountsAnswer::Accounts {
        accounts,
        next,
        seal,
    }) = listed
    else {
        panic!("{listed:?}");
    };
    assert_eq!(seal, station.accounts().seal.public());
    let names = accounts.into_iter().map(|account| account.name).collect();
    (names, next)
}

#[tokio::test]
async fn an_operator_adds_sealed_keys_lists_them_a_page_at_a_time_and_removes_one() {
    let (dir, station) = opened_station(GATEWAY);
    for name in ["b", "a", "c"] {
        let added = answer(&station, add(name, "model", sealed(&station, "sk-secret"))).await;
        assert_eq!(added, Ok(AccountsAnswer::Added { name: name.into() }));
    }
    let kept = std::fs::read_to_string(dir.path().join("model-accounts.json")).unwrap();
    assert!(kept.contains("sk-secret"));
    let (first, next) = page(&station, None).await;
    assert_eq!(first, ["a", "b"]);
    assert_eq!(next.as_deref(), Some("b"));
    assert_eq!(page(&station, next).await, (vec!["c".to_owned()], None));
    let removed = answer(&station, AccountsAsk::Remove { name: "b".into() }).await;
    assert_eq!(removed, Ok(AccountsAnswer::Removed { name: "b".into() }));
    assert_eq!(page(&station, None).await.0, ["a", "c"]);
}

#[tokio::test]
async fn a_key_sealed_to_another_node_or_a_name_held_is_refused() {
    let (_dir, station) = opened_station(GATEWAY);
    let (_elsewhere, other) = opened_station(GATEWAY);
    let foreign = answer(&station, add("a", "model", sealed(&other, "sk"))).await;
    assert_eq!(foreign.unwrap_err().reason, reason::INVALID_INPUT);
    answer(&station, add("a", "model", sealed(&station, "sk")))
        .await
        .unwrap();
    let held = answer(&station, add("a", "model", sealed(&station, "sk"))).await;
    assert_eq!(held.unwrap_err().reason, reason::ALREADY_EXISTS);
}

#[tokio::test]
async fn a_login_begins_at_the_providers_authorize_url_from_the_facts_it_is_given() {
    let (_dir, station) = opened_station(GATEWAY);
    let facts = r#"{"name": "plan", "service": "model", "base": "https://api.example",
        "header": "authorization", "prefix": "Bearer ",
        "authorize_url": "https://login.example/authorize",
        "token_url": "https://login.example/token", "client_id": "client",
        "redirect_uri": "https://login.example/callback"}"#;
    let asked = AccountsAsk::BeginLogin {
        facts: facts.to_owned(),
    };
    let begun = answer(&station, asked).await;
    let Ok(AccountsAnswer::Begun { url, .. }) = begun else {
        panic!("{begun:?}");
    };
    assert!(url.starts_with("https://login.example/authorize?"), "{url}");
    let unread = AccountsAsk::BeginLogin {
        facts: "{}".to_owned(),
    };
    let refused = answer(&station, unread).await.unwrap_err();
    assert_eq!(refused.reason, reason::INVALID_INPUT);
}

#[tokio::test]
async fn a_login_to_a_loopback_address_is_caught_there_and_caught_answers_its_end() {
    let (_dir, station) = opened_station(GATEWAY);
    let facts = r#"{"name": "plan", "service": "model", "base": "https://api.example",
        "header": "authorization", "prefix": "Bearer ",
        "authorize_url": "https://login.example/authorize",
        "token_url": "http://127.0.0.1:9/token", "client_id": "client",
        "redirect_uri": "http://localhost:0/callback"}"#;
    let asked = AccountsAsk::BeginLogin {
        facts: facts.to_owned(),
    };
    let Ok(AccountsAnswer::Begun { login, url }) = answer(&station, asked).await else {
        panic!("a login begins");
    };
    let begun = Url::parse(&url).unwrap();
    let redirect = begun
        .query_pairs()
        .find(|(name, _)| name == "redirect_uri")
        .map(|(_, value)| value.into_owned())
        .unwrap();
    let redirect = Url::parse(&redirect).unwrap();
    let port = redirect.port().unwrap();
    assert_ne!(port, 0, "{redirect}");
    let waiting = {
        let station_accounts = station.accounts();
        let login = login.clone();
        tokio::spawn(async move { station_accounts.caught(&login).await })
    };
    let back = format!("http://127.0.0.1:{port}/callback?error=access_denied");
    let page = reqwest::get(back).await.unwrap().text().await.unwrap();
    assert!(page.contains("did not finish"), "{page}");
    let ended = waiting.await.unwrap().unwrap_err();
    assert_eq!(ended.reason, reason::UNAUTHORIZED);
    let unknown = answer(
        &station,
        AccountsAsk::Caught {
            login: "none".into(),
        },
    )
    .await;
    assert_eq!(unknown.unwrap_err().reason, reason::NOT_FOUND);
}

#[tokio::test]
async fn an_account_turns_its_service_on_with_no_egress_toml_naming_it_and_off_once_removed() {
    let (_dir, station) = opened_station("");
    let mut told = station.subscribe();
    let service = "anthropic.18".to_owned();
    assert!(!station.current().served().contains(&service));
    answer(&station, add("a", &service, sealed(&station, "sk")))
        .await
        .unwrap();
    assert!(told.has_changed().unwrap(), "the desk hears the change");
    told.borrow_and_update();
    assert!(station.current().served().contains(&service));
    answer(&station, AccountsAsk::Remove { name: "a".into() })
        .await
        .unwrap();
    assert!(told.has_changed().unwrap(), "the desk hears the change");
    assert!(!station.current().served().contains(&service));
}
