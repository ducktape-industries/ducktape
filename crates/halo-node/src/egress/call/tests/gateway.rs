use std::collections::BTreeSet;
use std::sync::Arc;

use axum::http::StatusCode;
use model_gateway::{Account, Auth, Gateway};
use model_wire::{Request, TURN, Target};
use serde_json::json;

use super::*;

const SERVICE: &str = "anthropic";

async fn limited_or_seen(uri: Uri, headers: HeaderMap) -> (StatusCode, String) {
    let limited = uri.path().starts_with("/limited");
    if limited {
        let refusal =
            json!({"type": "error", "error": {"type": "rate_limit_error", "message": "limited"}});
        return (StatusCode::TOO_MANY_REQUESTS, refusal.to_string());
    }
    let seen = ["x-api-key", "anthropic-beta"]
        .map(|name| header(&headers, name))
        .join(" ");
    (
        StatusCode::OK,
        answered_with(&format!("{} {seen}", uri.path())),
    )
}

fn answered_with(text: &str) -> String {
    let events = [
        json!({"type": "message_start", "message": {"model": "claude-test", "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ];
    let event = |event: &serde_json::Value| {
        let kind = event["type"].as_str().unwrap_or_default();
        format!("event: {kind}\ndata: {event}\n\n")
    };
    events.iter().map(event).collect()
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
        service: SERVICE.into(),
        base,
        auth: Auth::Key {
            header: "x-api-key".into(),
            value: format!("key-{name}"),
        },
        headers: vec![("anthropic-beta".into(), "oauth".into())],
        owner: None,
        needs_login: false,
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
    config.gateway = BTreeSet::from([SERVICE.to_owned()]);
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

fn asked(target: Target) -> Vec<u8> {
    let request = Request {
        model: "claude-test".into(),
        max_tokens: 64,
        target,
        ..Request::default()
    };
    serde_json::to_vec(&request).unwrap()
}

fn pinned(account: &str) -> Target {
    Target::Pinned {
        service: SERVICE.into(),
        account: account.into(),
    }
}

#[tokio::test]
async fn a_limited_account_falls_over_to_the_next_with_its_own_credential_and_the_answer_names_it()
{
    let serving = two_accounts("falls-over").await;
    let preferred = Target::Preferred {
        service: SERVICE.into(),
        account: "a".into(),
    };
    let request = post(SERVICE, TURN, Vec::new());
    let response = output(ask(&serving, &request, &asked(preferred)).await);
    assert_eq!(response.status, 200);
    let named = |name: &str, value: &str| response.headers.contains(&(name.into(), value.into()));
    assert!(named("x-harness-account", "b"), "{:?}", response.headers);
    assert!(named("x-harness-pool", "a, b"), "{:?}", response.headers);
    let said = text(response);
    assert!(said.contains("/api/v1/messages key-b oauth"), "{said}");
}

#[tokio::test]
async fn a_pinned_call_answers_its_accounts_own_limit_and_an_account_not_held_fails() {
    let serving = two_accounts("pinned").await;
    let request = post(SERVICE, TURN, Vec::new());
    let response = output(ask(&serving, &request, &asked(pinned("a"))).await);
    assert_eq!(response.status, 429);
    let names_a = response
        .headers
        .contains(&("x-harness-account".into(), "a".into()));
    assert!(names_a, "{:?}", response.headers);
    let failed = ask(&serving, &request, &asked(pinned("c"))).await;
    let holds_none =
        matches!(&failed, Answer::Failed(reason) if reason.contains("holds no account"));
    assert!(holds_none, "{failed:?}");
}

#[tokio::test]
async fn an_account_held_serves_its_service_with_no_gateway_in_egress_toml() {
    let mut serving = two_accounts("held").await;
    serving.config.gateway.clear();
    let request = post(SERVICE, TURN, Vec::new());
    let response = output(ask(&serving, &request, &asked(pinned("b"))).await);
    assert_eq!(response.status, 200);
    assert!(serving.served().contains(&SERVICE.to_owned()));
}

#[tokio::test]
async fn a_request_that_is_not_the_harness_wire_is_refused_before_any_account_is_asked() {
    let serving = two_accounts("not-the-wire").await;
    let request = post(SERVICE, "/v1/messages", Vec::new());
    let response = output(ask(&serving, &request, b"{}").await);
    assert_eq!(response.status, 400);
}

#[tokio::test]
async fn a_gateway_answers_harness_alone() {
    let serving = two_accounts("harness-alone").await;
    let request = post(SERVICE, TURN, Vec::new());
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
        asked(pinned("b")),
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
