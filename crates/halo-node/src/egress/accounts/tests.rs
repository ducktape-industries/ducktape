use super::*;
use node_home::Workspace;

async fn answer(station: &Station, asked: AccountsAsk) -> Result<AccountsAnswer, Refusal> {
    super::answer(station, Asker::Operator, asked).await
}

async fn member(station: &Station, asked: AccountsAsk) -> Result<AccountsAnswer, Refusal> {
    super::answer(station, Asker::Member(31), asked).await
}

async fn member_sealed(station: &Station, secret: &str) -> Sealed {
    let asked = member(station, AccountsAsk::Recipient).await;
    let Ok(AccountsAnswer::Recipient { recipient }) = asked else {
        panic!("{asked:?}");
    };
    sealed_to(recipient, secret)
}

fn add_at(name: &str, service: &str, base: &str, key: Sealed) -> AccountsAsk {
    AccountsAsk::AddKey {
        name: name.into(),
        service: service.into(),
        base: base.into(),
        header: "x-api-key".into(),
        key,
        headers: Vec::new(),
    }
}

async fn held_by(station: &Station, asker: Asker) -> (Vec<(String, Option<u64>)>, Asker, bool) {
    let asked = AccountsAsk::Held {
        after: None,
        limit: None,
    };
    let listed = super::answer(station, asker, asked).await;
    let Ok(AccountsAnswer::Held {
        accounts,
        asker,
        members_add,
        ..
    }) = listed
    else {
        panic!("{listed:?}");
    };
    let named = accounts
        .into_iter()
        .map(|account| (account.name, account.owner));
    (named.collect(), asker, members_add)
}

const GATEWAY: &str = "[services.model]\ngateway = true\n";

fn opened_station(text: &str) -> (tempfile::TempDir, Station) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    std::fs::write(workspace.dir().join("egress.toml"), text).unwrap();
    let station = Station::open(workspace).unwrap();
    (dir, station)
}

async fn recipient(station: &Station) -> [u8; 32] {
    let asked = answer(station, AccountsAsk::Recipient).await;
    let Ok(AccountsAnswer::Recipient { recipient }) = asked else {
        panic!("{asked:?}");
    };
    recipient
}

async fn sealed(station: &Station, secret: &str) -> Sealed {
    sealed_to(recipient(station).await, secret)
}

fn sealed_to(recipient: [u8; 32], secret: &str) -> Sealed {
    let seeds = delivery::Seeds {
        ephemeral: [4; 32],
        file_key: [5; 16],
        nonce: [6; 16],
    };
    let file = delivery::seal(recipient, &seeds, secret.as_bytes()).unwrap();
    Sealed {
        to: recipient,
        file,
    }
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
    let Ok(AccountsAnswer::Accounts { accounts, next }) = listed else {
        panic!("{listed:?}");
    };
    let names = accounts.into_iter().map(|account| account.name).collect();
    (names, next)
}

#[tokio::test]
async fn an_operator_adds_sealed_keys_lists_them_a_page_at_a_time_and_removes_one() {
    let (dir, station) = opened_station(GATEWAY);
    for name in ["b", "a", "c"] {
        let added = answer(
            &station,
            add(name, "model", sealed(&station, "sk-secret").await),
        )
        .await;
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
    let foreign = answer(&station, add("a", "model", sealed(&other, "sk").await)).await;
    assert_eq!(foreign.unwrap_err().reason, reason::INVALID_INPUT);
    answer(&station, add("a", "model", sealed(&station, "sk").await))
        .await
        .unwrap();
    let held = answer(&station, add("a", "model", sealed(&station, "sk").await)).await;
    assert_eq!(held.unwrap_err().reason, reason::ALREADY_EXISTS);
}

#[tokio::test]
async fn a_recipient_takes_one_secret_and_is_gone() {
    let (_dir, station) = opened_station(GATEWAY);
    let key = sealed(&station, "sk").await;
    answer(&station, add("a", "model", key.clone()))
        .await
        .unwrap();
    let again = answer(&station, add("b", "model", key)).await;
    assert_eq!(again.unwrap_err().reason, reason::INVALID_INPUT);
}

#[tokio::test]
async fn a_node_waits_on_one_recipient_and_asking_again_replaces_it() {
    let (_dir, station) = opened_station(GATEWAY);
    let first = recipient(&station).await;
    let second = recipient(&station).await;
    let replaced = answer(&station, add("a", "model", sealed_to(first, "sk"))).await;
    assert_eq!(replaced.unwrap_err().reason, reason::INVALID_INPUT);
    let added = answer(&station, add("a", "model", sealed_to(second, "sk"))).await;
    assert_eq!(added, Ok(AccountsAnswer::Added { name: "a".into() }));
}

#[tokio::test]
async fn a_key_refused_for_its_base_still_spends_its_recipient() {
    let (_dir, station) = opened_station(GATEWAY);
    let key = sealed(&station, "sk").await;
    let unbased = AccountsAsk::AddKey {
        name: "a".into(),
        service: "model".into(),
        base: "not a url".into(),
        header: "x-api-key".into(),
        key: key.clone(),
        headers: Vec::new(),
    };
    let refused = answer(&station, unbased).await;
    assert_eq!(refused.unwrap_err().reason, reason::INVALID_INPUT);
    let spent = answer(&station, add("a", "model", key)).await;
    assert_eq!(spent.unwrap_err().reason, reason::INVALID_INPUT);
}

#[test]
fn a_station_opened_on_a_workspace_with_the_retired_seal_key_removes_it() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    std::fs::write(workspace.dir().join("egress.toml"), GATEWAY).unwrap();
    let seal_key = workspace.dir().join("seal.key");
    std::fs::write(&seal_key, "00".repeat(32)).unwrap();
    Station::open(workspace).unwrap();
    assert!(!seal_key.exists());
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
        tokio::spawn(async move { station_accounts.caught(&login, None).await })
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
    answer(&station, add("a", &service, sealed(&station, "sk").await))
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

#[tokio::test]
async fn a_member_adds_to_its_own_service_or_to_the_operators_at_its_base_and_sees_only_its_own() {
    let (_dir, station) = opened_station(GATEWAY);
    answer(
        &station,
        add("company", "model", sealed(&station, "sk").await),
    )
    .await
    .unwrap();
    let key = member_sealed(&station, "m1").await;
    let own = add_at("mine", "model.31", "https://elsewhere.example", key);
    member(&station, own).await.unwrap();
    let key = member_sealed(&station, "m2").await;
    let joined = add_at("shared", "model", "https://api.example", key);
    member(&station, joined).await.unwrap();
    let key = member_sealed(&station, "m3").await;
    let elsewhere = add_at("stolen", "model", "https://evil.example", key);
    let refused = member(&station, elsewhere).await.unwrap_err();
    assert_eq!(refused.reason, reason::UNAUTHORIZED);
    let key = member_sealed(&station, "m4").await;
    let anothers = add_at("theirs", "model.32", "https://api.example", key);
    assert_eq!(
        member(&station, anothers).await.unwrap_err().reason,
        reason::UNAUTHORIZED
    );
    let (seen, asker, _) = held_by(&station, Asker::Member(31)).await;
    let mine = [
        ("mine".to_owned(), Some(31)),
        ("shared".to_owned(), Some(31)),
    ];
    assert_eq!((seen, asker), (mine.to_vec(), Asker::Member(31)));
    let (seen, asker, _) = held_by(&station, Asker::Operator).await;
    assert_eq!((seen.len(), asker), (3, Asker::Operator));
}

#[tokio::test]
async fn a_member_removes_only_its_own_and_only_the_operator_lets_members_add() {
    let (_dir, station) = opened_station(GATEWAY);
    answer(
        &station,
        add("company", "model", sealed(&station, "sk").await),
    )
    .await
    .unwrap();
    let key = member_sealed(&station, "m").await;
    let own = add_at("mine", "model.31", "https://api.example", key);
    member(&station, own).await.unwrap();
    let taken = member(
        &station,
        AccountsAsk::Remove {
            name: "company".into(),
        },
    )
    .await;
    assert_eq!(taken.unwrap_err().reason, reason::UNAUTHORIZED);
    member(
        &station,
        AccountsAsk::Remove {
            name: "mine".into(),
        },
    )
    .await
    .unwrap();
    let switched = member(&station, AccountsAsk::MembersAdd { add: true }).await;
    assert_eq!(switched.unwrap_err().reason, reason::UNAUTHORIZED);
    answer(&station, AccountsAsk::MembersAdd { add: true })
        .await
        .unwrap();
    let (_, _, members_add) = held_by(&station, Asker::Operator).await;
    assert!(members_add);
}

#[tokio::test]
async fn a_secret_sealed_to_one_askers_recipient_does_not_open_for_another() {
    let (_dir, station) = opened_station(GATEWAY);
    let operators = sealed(&station, "sk").await;
    let asked = add_at("mine", "model.31", "https://api.example", operators);
    let refused = member(&station, asked).await.unwrap_err();
    assert_eq!(refused.reason, reason::INVALID_INPUT);
}

fn member_facts(token_url: &str, redirect_uri: &str) -> String {
    format!(
        r#"{{"name": "plan", "service": "model.31", "base": "https://api.example",
        "header": "authorization", "prefix": "Bearer ",
        "authorize_url": "https://login.example/authorize",
        "token_url": "{token_url}", "client_id": "client",
        "redirect_uri": "{redirect_uri}"}}"#
    )
}

fn redirect_of(url: &str) -> String {
    let begun = Url::parse(url).unwrap();
    begun
        .query_pairs()
        .find(|(name, _)| name == "redirect_uri")
        .map(|(_, value)| value.into_owned())
        .unwrap()
}

#[tokio::test]
async fn a_members_account_reaches_no_private_address_and_the_operators_may() {
    let (_dir, station) = opened_station(GATEWAY);
    let key = member_sealed(&station, "m").await;
    let inside = add_at("mine", "model.31", "http://10.0.0.7:8080", key);
    let refused = member(&station, inside).await.unwrap_err();
    assert_eq!(refused.reason, reason::UNAUTHORIZED);
    let facts = member_facts("http://[::1]:9/token", "https://login.example/callback");
    let refused = member(&station, AccountsAsk::BeginLogin { facts })
        .await
        .unwrap_err();
    assert_eq!(refused.reason, reason::UNAUTHORIZED);
    let facts = member_facts("http://127.0.0.1:9/token", "https://login.example/callback");
    answer(&station, AccountsAsk::BeginLogin { facts })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_member_signs_in_by_pasting_and_a_new_sign_in_ends_its_earlier_one() {
    let (_dir, station) = opened_station(GATEWAY);
    let asked = || AccountsAsk::BeginLogin {
        facts: member_facts(
            "https://login.example/token",
            "http://localhost:1455/auth/callback",
        ),
    };
    let Ok(AccountsAnswer::Begun { login: first, url }) = member(&station, asked()).await else {
        panic!("a member's sign-in begins");
    };
    assert_eq!(redirect_of(&url), "http://localhost:1455/auth/callback");
    let Ok(AccountsAnswer::Begun { login: second, .. }) = member(&station, asked()).await else {
        panic!("a member's second sign-in begins");
    };
    assert_ne!(first, second);
    let ended = member(&station, AccountsAsk::Caught { login: first }).await;
    assert_eq!(ended.unwrap_err().reason, reason::NOT_FOUND);
}
