use super::*;

fn head(target: &str, accept: Option<&str>) -> Head {
    let headers = accept
        .map(|accepted| vec![("accept".to_owned(), accepted.to_owned())])
        .unwrap_or_default();
    Head {
        method: Method::Post,
        target: target.to_owned(),
        headers,
    }
}

fn turn(target: Target) -> Vec<u8> {
    let request = Request {
        model: "claude-test".into(),
        max_tokens: 64,
        target,
        ..Request::default()
    };
    serde_json::to_vec(&request).unwrap()
}

#[test]
fn the_service_name_says_the_provider_and_the_path_the_ask() {
    let asking = Asking::of("openai.work", &head(TURN, None), &turn(Target::Unpinned)).unwrap();
    assert_eq!(
        (asking.provider, &asking.ask),
        (Provider::Codex, &Ask::Turn)
    );
    let listed = Asking::of("anthropic", &head(LISTED, None), b"").unwrap();
    assert_eq!(listed.ask, Ask::Models);
    let model = Asking::of("anthropic", &head("/models/claude-x", None), b"").unwrap();
    let named = Ask::Model {
        name: "claude-x".into(),
    };
    assert_eq!(model.ask, named);
    let unnamed = Asking::of("model", &head(TURN, None), &turn(Target::Unpinned));
    assert!(unnamed.is_err());
    let elsewhere = Asking::of("anthropic", &head("/v1/messages", None), b"{}");
    assert!(elsewhere.is_err());
}

#[test]
fn the_requests_target_picks_the_account() {
    let pinned = Target::Pinned {
        service: "anthropic".into(),
        account: "a".into(),
    };
    let asking = Asking::of("anthropic", &head(TURN, None), &turn(pinned)).unwrap();
    assert_eq!(asking.pin(), Pin::Only("a".into()));
    let preferred = Target::Preferred {
        service: "anthropic".into(),
        account: "b".into(),
    };
    let asking = Asking::of("anthropic", &head(TURN, None), &turn(preferred)).unwrap();
    assert_eq!(asking.pin(), Pin::Prefer("b".into()));
}

#[test]
fn a_turn_is_spelled_in_the_providers_wire() {
    let asking = Asking::of("anthropic", &head(TURN, None), &turn(Target::Unpinned)).unwrap();
    let spelled = asking.spelled().unwrap();
    assert_eq!(spelled.head.target, "/v1/messages");
    assert!(spelled.streams);
    let body: serde_json::Value = serde_json::from_slice(&spelled.body).unwrap();
    assert_eq!(body["system"][0]["text"], adapt::CLAUDE_AGENT_IDENTITY);
}
