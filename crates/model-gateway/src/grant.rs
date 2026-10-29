//! An OAuth2 grant kept fresh: a refresh-token grant posted to the token URL, its rotated refresh
//! token kept, a minute before the access token expires or when the provider refused it.
use serde::Deserialize;

use crate::{Grant, Refused};

const AHEAD_MS: u64 = 60_000;

pub struct Exchanged {
    pub status: u16,
    pub body: Vec<u8>,
}

pub trait Exchange {
    fn post(
        &self,
        url: &str,
        form: bool,
        fields: &[(String, String)],
    ) -> impl std::future::Future<Output = Result<Exchanged, String>>;
}

#[derive(Deserialize)]
pub(crate) struct Tokens {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub id_token: Option<String>,
}

pub(crate) fn expiring(grant: &Grant, now_ms: u64) -> bool {
    grant.expires_at <= now_ms.saturating_add(AHEAD_MS)
}

pub(crate) async fn tokens(
    exchange: &impl Exchange,
    url: &str,
    form: bool,
    fields: &[(String, String)],
) -> Result<Tokens, Refused> {
    let answered = exchange
        .post(url, form, fields)
        .await
        .map_err(Refused::Grant)?;
    if answered.status != 200 {
        let words = String::from_utf8_lossy(&answered.body);
        let words: String = words.chars().take(300).collect();
        return Err(Refused::Grant(format!(
            "{} answered {}: {words}",
            url, answered.status
        )));
    }
    serde_json::from_slice(&answered.body).map_err(|error| Refused::Grant(error.to_string()))
}

pub(crate) fn expires_at(tokens: &Tokens, now_ms: u64) -> u64 {
    let lasts_ms = tokens.expires_in.unwrap_or(3600).saturating_mul(1000);
    now_ms.saturating_add(lasts_ms)
}

pub(crate) async fn refreshed(
    grant: &Grant,
    exchange: &impl Exchange,
    now_ms: u64,
) -> Result<Grant, Refused> {
    let mut fields = vec![
        ("grant_type".to_owned(), "refresh_token".to_owned()),
        ("refresh_token".to_owned(), grant.refresh.clone()),
        ("client_id".to_owned(), grant.client_id.clone()),
    ];
    let scoped = !grant.scopes.is_empty();
    if scoped {
        fields.push(("scope".to_owned(), grant.scopes.join(" ")));
    }
    let tokens = tokens(exchange, &grant.token_url, grant.form, &fields).await?;
    Ok(Grant {
        expires_at: expires_at(&tokens, now_ms),
        refresh: tokens
            .refresh_token
            .clone()
            .unwrap_or_else(|| grant.refresh.clone()),
        access: tokens.access_token,
        ..grant.clone()
    })
}
