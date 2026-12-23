// The new device's side of the app's "add another device", with this machine's git key as the
// device: it shows a code and the key's fingerprint and puts the request on the network.

use std::time::Duration;

use abi::kernel::identity::{Admission, CONSENT_NAMESPACE, Consent};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use futures::{Stream, StreamExt as _};
use keyscheme::KeyScheme;
use node_client::wire::{Change, Head};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::node::Node;

pub const AUTH_PAGE: &str = "https://auth.ducktape.industries/";

const APPROVAL_WAIT: Duration = Duration::from_secs(300);

const POLL: Duration = Duration::from_millis(1500);

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

pub fn new_code() -> String {
    let bits: u64 = rand::random::<u64>() >> 24;
    let chars: String = (0..8)
        .map(|nth| ALPHABET[((bits >> (35 - nth * 5)) & 31) as usize] as char)
        .collect();
    format!("{}-{}", &chars[..4], &chars[4..])
}

pub fn fingerprint(key: &[u8]) -> String {
    let hex = hex::encode_upper(&Sha256::digest(key)[..4]);
    format!("{} {}", &hex[..4], &hex[4..])
}

pub fn slot(page: &str, code: &str, side: &str) -> Result<String, String> {
    let mut hash = Sha256::new();
    hash.update(b"ducktape:link:v1\0");
    hash.update(side.as_bytes());
    hash.update(b"\0");
    hash.update(code.replace('-', "").as_bytes());
    let mut url = reqwest::Url::parse(page)
        .map_err(|error| format!("the auth host address {page} is unusable: {error}"))?;
    url.set_path(&format!("/r/{}", B64.encode(hash.finalize())));
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.into())
}

pub async fn post(http: &reqwest::Client, url: &str, json: &str) -> Result<(), String> {
    let reply = http
        .post(url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!("result={}", url_encode(json)))
        .send()
        .await
        .map_err(|error| format!("{url}: {}", crate::with_causes(&error)))?;
    match reply.status().is_success() {
        true => Ok(()),
        false => Err(format!(
            "the relay refused the message ({})",
            reply.status()
        )),
    }
}

pub async fn take(http: &reqwest::Client, url: &str) -> Result<Option<String>, String> {
    let reply = http
        .get(url)
        .send()
        .await
        .map_err(|error| format!("{url}: {}", crate::with_causes(&error)))?;
    match reply.status() {
        reqwest::StatusCode::OK => reply
            .text()
            .await
            .map(Some)
            .map_err(|error| format!("{url}: {}", crate::with_causes(&error))),
        reqwest::StatusCode::NO_CONTENT => Ok(None),
        status => Err(format!("the relay refused ({status})")),
    }
}

fn url_encode(value: &str) -> String {
    value
        .bytes()
        .map(
            |byte| match byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                true => (byte as char).to_string(),
                false => format!("%{byte:02X}"),
            },
        )
        .collect()
}

pub async fn account_of(node: &Node, key: Vec<u8>) -> Result<Option<u64>, String> {
    let reply: Value = node
        .told(node.identity(), &of_key(&key))
        .await
        .map_err(|failure| failure.to_string())?;
    match reply.get("number") {
        Some(account) => Ok(account.as_u64()),
        None => Err(format!("identity answered {reply}")),
    }
}

pub fn label() -> String {
    let host = std::process::Command::new("hostname")
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|host| !host.is_empty());
    match host {
        Some(host) => format!("git ({host})"),
        None => "git".into(),
    }
}

pub async fn join(node: &Node, page: &str, code: &str, label: &str) -> Result<u64, String> {
    let http = node.http();
    let request = serde_json::json!({
        "v": 1,
        "network": node.network(),
        "key": hex::encode(node.key()),
        "scheme": node.signer().scheme(),
    });
    post(http, &slot(page, code, "request")?, &request.to_string()).await?;
    let answer = slot(page, code, "consent")?;
    let deadline = tokio::time::Instant::now() + APPROVAL_WAIT;
    let json = loop {
        if let Some(json) = take(http, &answer).await? {
            break json;
        }
        if tokio::time::Instant::now() > deadline {
            return Err("no device approved in 300 s; log in again for a new code".into());
        }
        tokio::time::sleep(POLL).await;
    };
    let consent = parse_consent(&json)?;
    let account = consent.account;
    node.land(
        node.identity(),
        &add_key(label, node.signer().scheme(), &consent),
    )
    .await
    .map_err(|failure| format!("identity refused the key: {failure}"))?;
    Ok(account)
}

/// What a manager pastes, and the block time identity takes it until, so the login waits as long.
pub struct KeyRequest {
    pub line: String,
    expires_at: u64,
}

pub async fn agent_request(node: &Node, agent: u64, label: &str) -> Result<KeyRequest, String> {
    let public = node.key();
    let reply: Value = node
        .told(node.identity(), &generation_of(&public))
        .await
        .map_err(|failure| failure.to_string())?;
    let generation = reply["generation"]
        .as_u64()
        .ok_or("identity answered no generation")?;
    let heads = node.heads().await;
    let mut heads = heads.map_err(|error| crate::with_causes(&error))?;
    let chain_time = heard(heads.next().await)?.time;
    let expires_at = chain_time + APPROVAL_WAIT.as_millis() as u64;
    let add = key_request(
        node.network(),
        node.signer(),
        generation,
        agent,
        label,
        expires_at,
    );
    let add = node
        .encoded(node.identity(), &add)
        .await
        .map_err(|failure| failure.to_string())?;
    Ok(KeyRequest {
        line: hex::encode(add),
        expires_at,
    })
}

fn key_request(
    network: &str,
    key: &dyn keyscheme::Signer,
    generation: u64,
    agent: u64,
    label: &str,
    expires_at: u64,
) -> Value {
    let (scheme, public) = (key.scheme(), key.public_key());
    let admission = Admission {
        network: network.as_bytes().to_vec(),
        scheme: scheme.scheme(),
        key: public.clone(),
        generation,
        account: agent,
        expires_at,
    };
    let proof = key.sign(CONSENT_NAMESPACE, &admission.preimage());
    let consent = Consent {
        key: public,
        account: agent,
        expires_at,
        proof,
    };
    add_key(label, scheme, &consent)
}

fn of_key(key: &[u8]) -> Value {
    json!({ "of_key": { "key": abi::hex(key) } })
}

fn generation_of(key: &[u8]) -> Value {
    json!({ "generation": { "key": abi::hex(key) } })
}

pub fn remove_key(account: u64, key: &[u8]) -> Value {
    json!({ "remove_key": { "account": account, "key": abi::hex(key) } })
}

fn add_key(label: &str, scheme: KeyScheme, consent: &Consent) -> Value {
    json!({ "add_key": {
        "scheme": scheme,
        "label": label,
        "consent": {
            "key": abi::hex(&consent.key),
            "account": consent.account,
            "expires_at": consent.expires_at,
            "proof": abi::hex(&consent.proof),
        },
    }})
}

pub async fn await_account(node: &Node, account: u64, request: &KeyRequest) -> Result<(), String> {
    let changes = node.changes(node.identity()).await;
    let changes = changes.map_err(|error| crate::with_causes(&error))?;
    let heads = node.heads().await;
    let heads = heads.map_err(|error| crate::with_causes(&error))?;
    let holder = || account_of(node, node.key());
    joined(holder, changes, heads, account, request.expires_at).await
}

async fn joined<Asked>(
    holder: impl Fn() -> Asked,
    mut changes: impl Stream<Item = node_client::Result<Change>> + Unpin,
    mut heads: impl Stream<Item = node_client::Result<Head>> + Unpin,
    account: u64,
    expires_at: u64,
) -> Result<(), String>
where
    Asked: Future<Output = Result<Option<u64>, String>>,
{
    let mut expired = false;
    loop {
        match holder().await? {
            Some(held) if held == account => return Ok(()),
            Some(other) => return Err(format!("the key went onto account {other}, not {account}")),
            None if expired => {
                return Err(
                    "the key request did not land in 300 s; log in again for a new one".into(),
                );
            }
            None => expired = passed(&mut changes, &mut heads, expires_at).await?,
        }
    }
}

async fn passed(
    changes: &mut (impl Stream<Item = node_client::Result<Change>> + Unpin),
    heads: &mut (impl Stream<Item = node_client::Result<Head>> + Unpin),
    expires_at: u64,
) -> Result<bool, String> {
    loop {
        tokio::select! {
            change = changes.next() => return heard(change).map(|_| false),
            head = heads.next() => {
                if heard(head)?.time > expires_at {
                    return Ok(true);
                }
            }
        }
    }
}

fn heard<T>(said: Option<node_client::Result<T>>) -> Result<T, String> {
    said.ok_or("the node closed the connection; log in again")?
        .map_err(|error| crate::with_causes(&error))
}

fn parse_consent(json: &str) -> Result<Consent, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|_| "the other device's answer is unreadable")?;
    let hex = |field: &str| {
        value[field]
            .as_str()
            .and_then(|text| hex::decode(text).ok())
            .ok_or_else(|| format!("the other device's answer has no {field}"))
    };
    let number = |field: &str| {
        value[field]
            .as_u64()
            .ok_or_else(|| format!("the other device's answer has no {field}"))
    };
    Ok(Consent {
        key: hex("key")?,
        account: number("account")?,
        expires_at: number("expires_at")?,
        proof: hex("proof")?,
    })
}

#[cfg(test)]
mod tests {
    use futures::{FutureExt as _, stream};

    use super::*;

    const AGENT: u64 = 40;

    fn change(height: u64) -> node_client::Result<Change> {
        Ok(Change {
            height,
            root: abi::Root::ZERO,
            writes: Vec::new(),
        })
    }

    async fn unheld() -> Result<Option<u64>, String> {
        Ok(None)
    }

    fn head(time: u64) -> node_client::Result<Head> {
        Ok(Head {
            height: time,
            id: [0; 32],
            time,
        })
    }

    #[tokio::test]
    async fn a_login_ends_on_the_change_that_puts_the_key_on() {
        let changes = stream::iter([change(7), change(8), change(9)]).chain(stream::pending());
        let heads = stream::pending();
        let asks = std::cell::Cell::new(0);
        let holder = async || {
            asks.set(asks.get() + 1);
            Ok((asks.get() > 3).then_some(AGENT))
        };
        joined(holder, changes, heads, AGENT, 300).await.unwrap();
        assert_eq!(asks.get(), 4, "asked once at first, and once a change");
    }

    #[tokio::test]
    async fn a_login_gives_up_at_the_first_block_identity_refuses_the_key_in() {
        let last = stream::iter([head(299), head(300)]).chain(stream::pending());
        let waiting = joined(unheld, stream::pending(), last, AGENT, 300).now_or_never();
        assert!(
            waiting.is_none(),
            "identity takes the key in this block yet"
        );
        let past = stream::iter([head(300), head(301)]).chain(stream::pending());
        let refused = joined(unheld, stream::pending(), past, AGENT, 300).await;
        assert!(refused.unwrap_err().contains("did not land"));
    }

    #[tokio::test]
    async fn a_key_that_landed_in_time_is_seen_though_the_block_past_its_end_is_heard_first() {
        let past = stream::iter([head(301)]).chain(stream::pending());
        let asks = std::cell::Cell::new(0);
        let holder = async || {
            asks.set(asks.get() + 1);
            Ok((asks.get() > 1).then_some(AGENT))
        };
        joined(holder, stream::pending(), past, AGENT, 300)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_login_ends_with_its_connection_and_says_so() {
        let refused = joined(unheld, stream::empty(), stream::pending(), AGENT, 300).await;
        assert!(refused.unwrap_err().contains("closed the connection"));
    }

    #[test]
    fn a_key_requests_proof_covers_its_end() {
        use commonware_cryptography::{Signer as _, ed25519};
        let key = ed25519::PrivateKey::from_seed(3);
        let request = key_request("loopback", &key, 5, AGENT, "git", 300);
        let consent = parse_consent(&request["add_key"]["consent"].to_string()).unwrap();
        assert_eq!(consent.expires_at, 300);
        let admission = Admission {
            network: b"loopback".to_vec(),
            scheme: abi::Scheme::Ed25519,
            key: consent.key,
            generation: 5,
            account: AGENT,
            expires_at: 300,
        };
        let proof = key.sign(CONSENT_NAMESPACE, &admission.preimage());
        assert_eq!(consent.proof, proof.as_ref().to_vec());
    }

    #[test]
    fn codes_and_fingerprints_read_as_the_app_shows_them() {
        for _ in 0..50 {
            let code = new_code();
            assert_eq!(code.len(), 9);
            assert_eq!(code.as_bytes()[4], b'-');
            assert!(code.replace('-', "").bytes().all(|b| ALPHABET.contains(&b)));
        }
        assert_eq!(fingerprint(&[7; 32]).len(), 9);
    }

    #[test]
    fn a_code_names_the_slots_the_app_names() {
        let page = "https://auth.ducktape.industries/";
        assert_eq!(
            slot(page, "KQ4M-9XPT", "request").unwrap(),
            "https://auth.ducktape.industries/r/327uyRKJ7-F36E3oj0wzBy7ClX8uK2CpXbXo5Da0bIQ"
        );
        assert_eq!(
            slot("https://auth.example/x?y#z", "KQ4M9XPT", "consent").unwrap(),
            "https://auth.example/r/TcSHeOUX41BoJqDlmFZJF-eiB2q-7NE7b08Gd73Cguw"
        );
    }

    #[test]
    fn a_consent_survives_the_trip() {
        let json = serde_json::json!({
            "v": 1, "account": 17, "key": "0102", "expires_at": 99, "proof": "03",
        })
        .to_string();
        let consent = parse_consent(&json).unwrap();
        assert_eq!((consent.account, consent.expires_at), (17, 99));
        assert_eq!((consent.key, consent.proof), (vec![1, 2], vec![3]));
        assert!(parse_consent("{}").is_err());
        assert_eq!(url_encode("{\"a\": 1}"), "%7B%22a%22%3A%201%7D");
    }

    #[test]
    fn identity_takes_the_key_this_machine_adds_and_answers_its_account() {
        let identity = crate::tests::carried(include_str!("link/identity.schema"));
        let consent = parse_consent(
            &json!({ "account": 17, "key": "0102", "expires_at": u64::MAX, "proof": "03" })
                .to_string(),
        )
        .unwrap();
        for scheme in [KeyScheme::Ed25519, KeyScheme::MlDsa65] {
            let add = add_key("git", scheme, &consent);
            let encoded = identity.encode_op(&add).unwrap();
            assert_eq!(identity.decode_op(&encoded).unwrap(), add);
        }
        for query in [of_key(&[1]), generation_of(&[1])] {
            identity.encode_query(&query).unwrap();
        }
        let remove = remove_key(17, &[1]);
        identity.encode_op(&remove).unwrap();
        for reply in [
            json!({ "number": null }),
            json!({ "number": 17 }),
            json!({ "generation": 2 }),
        ] {
            let bytes =
                borsh_json::encode(&identity.schema, &identity.reply, "reply", &reply).unwrap();
            assert_eq!(identity.decode_reply(&bytes).unwrap(), reply);
        }
    }
}
