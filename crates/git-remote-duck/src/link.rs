// The new device's side of the app's "add another device", with this machine's git key as the
// device: it shows a code and the key's fingerprint and puts the request on the network.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use identity_contract::{Consent, Op, Query, Reply};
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
    let asked = node
        .ask(node.identity(), abi::encode(&Query::OfKey { key }))
        .await
        .map_err(|failure| failure.to_string())?;
    match abi::decode(&asked).map_err(|refusal| refusal.sentence)? {
        Reply::Number(account) => Ok(account),
        other => Err(format!("identity answered {other:?}")),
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
    let add = Op::AddKey {
        scheme: abi::Scheme::Ed25519,
        label: Some(label.into()),
        consent,
    };
    node.land(node.identity(), abi::encode(&add))
        .await
        .map_err(|failure| format!("identity refused the key: {failure}"))?;
    Ok(account)
}

pub async fn agent_request(
    node: &Node,
    key: &commonware_cryptography::ed25519::PrivateKey,
    agent: u64,
    label: &str,
) -> Result<String, String> {
    use commonware_cryptography::Signer as _;
    let public = node.key();
    let asked = node
        .ask(
            node.identity(),
            abi::encode(&Query::Generation {
                key: public.clone(),
            }),
        )
        .await
        .map_err(|failure| failure.to_string())?;
    let Reply::Generation(generation) = abi::decode(&asked).map_err(|refusal| refusal.sentence)?
    else {
        return Err("identity answered no generation".into());
    };
    let expires_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_millis() as u64
        + APPROVAL_WAIT.as_millis() as u64;
    let admission = identity_contract::Admission {
        network: node.network().as_bytes().to_vec(),
        scheme: abi::Scheme::Ed25519,
        key: public.clone(),
        generation,
        account: agent,
        expires_at,
    };
    let proof = key.sign(identity_contract::CONSENT_NAMESPACE, &admission.preimage());
    let add = Op::AddKey {
        scheme: abi::Scheme::Ed25519,
        label: Some(label.into()),
        consent: Consent {
            key: public,
            account: agent,
            expires_at,
            proof: proof.as_ref().to_vec(),
        },
    };
    Ok(hex::encode(abi::encode(&add)))
}

pub async fn await_account(node: &Node, account: u64) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + APPROVAL_WAIT;
    loop {
        match account_of(node, node.key()).await? {
            Some(held) if held == account => return Ok(()),
            Some(other) => return Err(format!("the key went onto account {other}, not {account}")),
            None if tokio::time::Instant::now() > deadline => {
                return Err(
                    "the key request did not land in 300 s; log in again for a new one".into(),
                );
            }
            None => tokio::time::sleep(POLL).await,
        }
    }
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
    use super::*;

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
}
