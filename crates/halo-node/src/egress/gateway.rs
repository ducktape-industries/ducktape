//! A service this node serves from its own model accounts: each call goes to an account's base
//! with its credential, a refused grant is refreshed once, and a limited account falls over to the
//! next unless the call is pinned to it.
use std::sync::Arc;

use abi::role::egress::http::Head;
use model_gateway::{Exchange, Exchanged, Gateway};
use url::Url;

use crate::egress::call::{Blocks, Caller, DEADLINE, HEARD, end_to_end, join, merged_into, send};
use crate::egress::station::Serving;
use crate::egress::traffic::Incoming;

mod harness_wire;

use harness_wire::Asking;

const HARNESS: &str = "harness";
const UNAUTHORIZED: u16 = 401;
const LIMITED: u16 = 429;

pub(crate) struct Tokens<'a>(pub &'a reqwest::Client);

impl Exchange for Tokens<'_> {
    async fn post(
        &self,
        url: &str,
        form: bool,
        fields: &[(String, String)],
    ) -> Result<Exchanged, String> {
        let request = self.0.post(url);
        let request = match form {
            true => request.form(fields),
            false => {
                let object: serde_json::Map<String, serde_json::Value> = fields
                    .iter()
                    .map(|(name, value)| (name.clone(), serde_json::Value::String(value.clone())))
                    .collect();
                request.json(&object)
            }
        };
        let response = request.send().await.map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let body = response.bytes().await.map_err(|error| error.to_string())?;
        Ok(Exchanged {
            status,
            body: body.to_vec(),
        })
    }
}

pub(super) fn now_ms() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as u64)
}

pub(super) async fn to_gateway(
    serving: &Serving,
    caller: &Caller<'_>,
    name: &str,
    head: &Head,
    body: bytes::Bytes,
    resumed: Option<u64>,
    blocks: &mut impl Blocks,
) -> Result<Incoming, String> {
    head.check_path().map_err(|refusal| refusal.sentence)?;
    let from_harness = caller.program == HARNESS;
    if !from_harness {
        return Err(format!(
            "{name} answers harness's requests only, and this one is {}'s",
            caller.program
        ));
    }
    let asking = match Asking::of(name, head, &body) {
        Ok(asking) => asking,
        Err(failure) => return Ok(harness_wire::refused(400, &failure)),
    };
    if let Some(known) = asking.known() {
        return Ok(known);
    }
    let spelled = match asking.spelled() {
        Ok(spelled) => spelled,
        Err(failure) => return Ok(harness_wire::refused(400, &failure)),
    };
    let gateway = &serving.gateway;
    let candidates = gateway.candidates(name, &asking.pin());
    let Some(last) = candidates.len().checked_sub(1) else {
        return Err(format!("this node holds no account that serves {name}"));
    };
    let pool: Vec<String> = gateway
        .pool(name)
        .iter()
        .map(|label| label.to_string())
        .collect();
    for (at, account) in candidates.iter().enumerate() {
        let asked = Asked {
            serving,
            caller,
            name,
            head: &spelled.head,
            body: &spelled.body,
            resumed,
            account,
        };
        let another_left = at < last;
        let lapsed = |sent: &Result<Incoming, String>| {
            sent.is_err() && another_left && gateway.needs_login(account)
        };
        let sent = asked.send(blocks, false).await;
        if lapsed(&sent) {
            continue;
        }
        let mut incoming = sent?;
        let refused_credential = incoming.status().as_u16() == UNAUTHORIZED;
        if refused_credential {
            let sent = asked.send(blocks, true).await;
            if lapsed(&sent) {
                continue;
            }
            incoming = sent?;
        }
        let limited = incoming.status().as_u16() == LIMITED;
        let falls_over = limited && another_left;
        if falls_over {
            continue;
        }
        return Ok(asking.answered(incoming, &spelled, account, pool).await);
    }
    Err(format!("no account that serves {name} answered"))
}

struct Asked<'a> {
    serving: &'a Serving,
    caller: &'a Caller<'a>,
    name: &'a str,
    head: &'a Head,
    body: &'a bytes::Bytes,
    resumed: Option<u64>,
    account: &'a str,
}

impl Asked<'_> {
    async fn send(&self, blocks: &mut impl Blocks, stale: bool) -> Result<Incoming, String> {
        let Serving {
            clients,
            traffic,
            gateway,
            ..
        } = self.serving;
        let owner = gateway
            .owner(self.account)
            .map_err(|refused| refused.to_string())?;
        let client = clients.for_owner(owner);
        let tokens = Tokens(client);
        let reached = gateway.reach(self.account, &tokens, now_ms(), stale).await;
        let (base, credential) = reached.map_err(|refused| refused.to_string())?;
        let base =
            Url::parse(&base).map_err(|error| format!("{}'s base: {error}", self.account))?;
        let url = join(&base, &self.head.target)?;
        let asked = self.head.headers.to_vec();
        let headers = merged_into(asked, credential)
            .into_iter()
            .chain(self.caller.headers())
            .chain(
                self.resumed
                    .map(|heard| (HEARD.to_owned(), heard.to_string())),
            )
            .collect();
        let headers = end_to_end(headers)
            .into_iter()
            .filter(|(name, _)| !name.eq_ignore_ascii_case(DEADLINE))
            .collect();
        send(
            client,
            self.head,
            url,
            headers,
            self.body.clone(),
            blocks,
            traffic.service(self.name),
        )
        .await
    }
}

pub(crate) fn opened(
    workspace: &node_home::Workspace,
) -> Result<Arc<Gateway>, model_gateway::Refused> {
    let path = workspace.dir().join("model-accounts.json");
    Gateway::open(path).map(Arc::new)
}

#[cfg(test)]
pub(crate) fn holding_none() -> Arc<Gateway> {
    let path = std::env::temp_dir().join("ducktape-no-model-accounts.json");
    Arc::new(Gateway::open(path).expect("no accounts file reads as none"))
}
