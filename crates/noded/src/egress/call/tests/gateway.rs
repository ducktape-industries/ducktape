use std::collections::BTreeSet;
use std::sync::Arc;

use axum::http::StatusCode;
use model_gateway::{Account, Auth, Gateway};

use super::*;

async fn limited_or_seen(uri: Uri, headers: HeaderMap) -> (StatusCode, String) {
    let limited = uri.path().starts_with("/limited");
    let status = if limited {
        StatusCode::TOO_MANY_REQUESTS
    } else {
        StatusCode::OK
    };
    let seen = [
        "x-api-key",
        "anthropic-beta",
        "x-gateway-prefer",
        "x-gateway-account",
    ]
    .map(|name| header(&headers, name))
    .join(" ");
    (status, format!("{} {seen}", uri.path()))
}

async fn accounts_base() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().fallback(any(limited_or_seen));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

fn keyed(name: &str, base: String) -> Account {
    Account {
        name: name.into(),
        service: "model".into(),
        base,
        auth: Auth::Key {
            header: "x-api-key".into(),
            value: format!("key-{name}"),
        },
        headers: vec![("anthropic-beta".into(), "oauth".into())],
    }
}

fn holding(test: &str, accounts: Vec<Account>) -> Serving {
    let file = format!("noded-{test}-{}.json", std::process::id());
    let path = std::env::temp_dir().join(file);
    let _ = std::fs::remove_file(&path);
    let gateway = Gateway::open(path).unwrap();
    for account in accounts {
        gateway.add(account).unwrap();
    }
    let mut config = config("http://127.0.0.1:1", Reach::Public);
    config.gateway = BTreeSet::from(["model".to_owned()]);
    let mut serving = served(config);
    serving.gateway = Arc::new(gateway);
    serving
}

async fn two_accounts(test: &str) -> Serving {
    let base = accounts_base().await;
    let limited = keyed("a", format!("{base}/limited"));
    let open = keyed("b", format!("{base}/api"));
    holding(test, vec![limited, open])
}

#[tokio::test]
async fn a_limited_account_falls_over_to_the_next_with_its_own_credential_and_the_answer_names_it()
{
    let serving = two_accounts("falls-over").await;
    let headers = vec![("x-gateway-prefer", "a"), ("anthropic-beta", "compact")];
    let request = post("model", "/v1/messages", headers);
    let response = output(ask(&serving, &request, b"{}").await);
    assert_eq!(response.status, 200);
    assert!(
        response
            .headers
            .contains(&("x-gateway-account".into(), "b".into()))
    );
    assert!(
        response
            .headers
            .contains(&("x-gateway-pool".into(), "a, b".into()))
    );
    assert_eq!(text(response), "/api/v1/messages key-b compact, oauth - -");
}

#[tokio::test]
async fn a_pinned_call_answers_its_accounts_own_limit_and_an_account_not_held_fails() {
    let serving = two_accounts("pinned").await;
    let pinned = post("model", "/v1/messages", vec![("x-gateway-account", "a")]);
    let response = output(ask(&serving, &pinned, b"{}").await);
    assert_eq!(response.status, 429);
    assert!(
        response
            .headers
            .contains(&("x-gateway-account".into(), "a".into()))
    );
    assert_eq!(text(response), "/limited/v1/messages key-a oauth - -");
    let unheld = post("model", "/v1/messages", vec![("x-gateway-account", "c")]);
    let failed = ask(&serving, &unheld, b"{}").await;
    let holds_none =
        matches!(&failed, Answer::Failed(reason) if reason.contains("holds no account"));
    assert!(holds_none, "{failed:?}");
}

#[tokio::test]
async fn an_account_held_serves_its_service_with_no_gateway_in_egress_toml() {
    let mut serving = two_accounts("held").await;
    serving.config.gateway.clear();
    let request = post("model", "/v1/messages", vec![("x-gateway-account", "b")]);
    let response = output(ask(&serving, &request, b"{}").await);
    assert_eq!(response.status, 200);
    assert!(serving.served().contains(&"model".to_owned()));
}

#[tokio::test]
async fn a_gateway_answers_harness_alone() {
    let serving = two_accounts("harness-alone").await;
    let request = post("model", "/v1/messages", vec![("x-gateway-account", "b")]);
    let other = Caller {
        program: "elsewhere",
        ..CALLER
    };
    let unstreamed = |data| panic!("a whole request streamed {data:?}");
    let called = answer(
        &serving,
        &other,
        &request,
        &Delivery::Whole,
        b"{}".to_vec(),
        &mut Unretried,
        unstreamed,
    )
    .await;
    let refused = matches!(
        &called,
        Called::Whole(Answer::Failed(reason)) if reason.contains("harness's requests only")
    );
    assert!(refused, "{called:?}");
}
