//! A browser login: the node makes the PKCE verifier and state and keeps them, the person signs in
//! wherever they are and pastes back the code, `code#state` or the whole redirect URL, and the node
//! trades it for the grant, reading any header an account needs from its ID token's claims.
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::grant::{self, Exchange};
use crate::{Account, Auth, Grant, Refused};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginFacts {
    pub name: String,
    pub service: String,
    pub base: String,
    pub header: String,
    pub prefix: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub claims: Vec<(String, String)>,
    pub authorize_url: String,
    pub token_url: String,
    pub client_id: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    pub redirect_uri: String,
    #[serde(default)]
    pub form: bool,
    #[serde(default)]
    pub params: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Begun {
    pub login: String,
    pub url: String,
}

pub(crate) struct Waiting {
    facts: LoginFacts,
    verifier: String,
    state: String,
}

fn random() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

pub(crate) fn begin(facts: LoginFacts) -> Result<(Begun, Waiting), Refused> {
    let verifier = random();
    let state = random();
    let mut url = url::Url::parse(&facts.authorize_url)
        .map_err(|error| Refused::Mismatched(format!("the authorize URL: {error}")))?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("response_type", "code");
        query.append_pair("client_id", &facts.client_id);
        query.append_pair("redirect_uri", &facts.redirect_uri);
        query.append_pair("code_challenge", &challenge(&verifier));
        query.append_pair("code_challenge_method", "S256");
        query.append_pair("state", &state);
        let scoped = !facts.scopes.is_empty();
        if scoped {
            query.append_pair("scope", &facts.scopes.join(" "));
        }
        for (name, value) in &facts.params {
            query.append_pair(name, value);
        }
    }
    let begun = Begun {
        login: random(),
        url: url.to_string(),
    };
    Ok((
        begun,
        Waiting {
            facts,
            verifier,
            state,
        },
    ))
}

pub(crate) fn pasted_parts(pasted: &str) -> (String, Option<String>) {
    let pasted = pasted.trim();
    if let Ok(url) = url::Url::parse(pasted) {
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        let named = |wanted: &str| {
            pairs
                .iter()
                .find(|(name, _)| name == wanted)
                .map(|(_, value)| value.clone())
        };
        if let Some(code) = named("code") {
            return (code, named("state"));
        }
    }
    match pasted.split_once('#') {
        Some((code, state)) => (code.to_owned(), Some(state.to_owned())),
        None => (pasted.to_owned(), None),
    }
}

pub(crate) async fn finish(
    waiting: Waiting,
    pasted: &str,
    exchange: &impl Exchange,
    now_ms: u64,
) -> Result<Account, Refused> {
    let (code, state) = pasted_parts(pasted);
    let another_login = state.as_ref().is_some_and(|state| *state != waiting.state);
    if another_login {
        return Err(Refused::Mismatched(
            "the pasted code belongs to another login".into(),
        ));
    }
    let facts = waiting.facts;
    let fields = vec![
        ("grant_type".to_owned(), "authorization_code".to_owned()),
        ("code".to_owned(), code),
        ("redirect_uri".to_owned(), facts.redirect_uri.clone()),
        ("client_id".to_owned(), facts.client_id.clone()),
        ("code_verifier".to_owned(), waiting.verifier),
        ("state".to_owned(), waiting.state),
    ];
    let tokens = grant::tokens(exchange, &facts.token_url, facts.form, &fields).await?;
    let refresh = tokens
        .refresh_token
        .clone()
        .ok_or_else(|| Refused::Grant("the provider granted no refresh token".into()))?;
    let mut headers = facts.headers.clone();
    for (header, pointer) in &facts.claims {
        let claimed = tokens
            .id_token
            .as_deref()
            .and_then(|token| claim(token, pointer));
        let value =
            claimed.ok_or_else(|| Refused::Grant(format!("the ID token names no {pointer}")))?;
        headers.push((header.clone(), value));
    }
    let grant = Grant {
        header: facts.header,
        prefix: facts.prefix,
        expires_at: grant::expires_at(&tokens, now_ms),
        access: tokens.access_token,
        refresh,
        token_url: facts.token_url,
        client_id: facts.client_id,
        form: facts.form,
    };
    Ok(Account {
        name: facts.name,
        service: facts.service,
        base: facts.base,
        auth: Auth::Grant(grant),
        headers,
        owner: None,
        needs_login: false,
    })
}

pub(crate) fn claim(token: &str, pointer: &str) -> Option<String> {
    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let found = claims.pointer(pointer)?;
    Some(match found.as_str() {
        Some(text) => text.to_owned(),
        None => found.to_string(),
    })
}
