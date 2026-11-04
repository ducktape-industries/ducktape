//! The clients a roll waits on: a node stamps a new contract only once every client channel has
//! published a build that speaks it, so a bump never leaves people on a client the node refuses.
use serde::Deserialize;

use crate::{Error, Result};

pub const PUBLISHER: &str = "https://dl.ducktape.industries";

pub const CLIENTS: [&str; 5] = [
    "desktop-stable",
    "desktop-nightly",
    "phone",
    "web",
    "harness-extension-local",
];

pub fn client_record(contract: u32, client: &str) -> String {
    format!("contract/{contract}/{client}.json")
}

#[derive(Deserialize)]
struct Record {
    client: String,
    contract: u32,
}

type Answer = std::result::Result<Vec<u8>, String>;

pub(crate) async fn require(publisher: &str, contract: u32) -> Result<()> {
    let http = reqwest::Client::new();
    let base = publisher.trim_end_matches('/');
    let reads = CLIENTS.map(|client| fetched(&http, base, contract, client));
    let answers = futures::future::join_all(reads).await;
    let unpublished: Vec<String> = CLIENTS
        .iter()
        .zip(answers)
        .filter_map(|(client, answer)| unpublished(contract, client, answer))
        .collect();
    if unpublished.is_empty() {
        return Ok(());
    }
    Err(Error::Unrolled(format!(
        "a roll onto contract {contract} would cut off every client with no build for it: {}. \
         Publish each one's build, and its record at {base}/{}, before the roll",
        unpublished.join("; "),
        client_record(contract, "<client>")
    )))
}

async fn fetched(http: &reqwest::Client, base: &str, contract: u32, client: &str) -> Answer {
    let url = format!("{base}/{}", client_record(contract, client));
    let response = http
        .get(&url)
        .send()
        .await
        .map_err(|error| format!("{url} gave no answer: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("{url} answered {status}"));
    }
    let body = response
        .bytes()
        .await
        .map_err(|error| format!("{url} broke off: {error}"))?;
    Ok(body.to_vec())
}

fn unpublished(contract: u32, client: &str, answer: Answer) -> Option<String> {
    let body = match answer {
        Ok(body) => body,
        Err(failed) => return Some(format!("{client} ({failed})")),
    };
    let record = match serde_json::from_slice::<Record>(&body) {
        Ok(record) => record,
        Err(error) => return Some(format!("{client} (its record does not read: {error})")),
    };
    let names_it = record.client == client && record.contract == contract;
    if names_it {
        return None;
    }
    Some(format!(
        "{client} (its record names {} on contract {})",
        record.client, record.contract
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(client: &str, contract: u32) -> Answer {
        Ok(format!(r#"{{"client":"{client}","contract":{contract},"build":"b"}}"#).into_bytes())
    }

    #[test]
    fn a_record_naming_its_client_and_the_contract_is_published() {
        assert_eq!(unpublished(11, "phone", record("phone", 11)), None);
    }

    #[test]
    fn a_record_for_another_contract_or_client_is_not() {
        let older = unpublished(11, "phone", record("phone", 10)).unwrap();
        assert!(older.contains("names phone on contract 10"), "{older}");
        let other = unpublished(11, "phone", record("web", 11)).unwrap();
        assert!(other.contains("names web on contract 11"), "{other}");
    }

    #[test]
    fn an_unanswered_or_unreadable_record_is_not() {
        let unanswered = unpublished(11, "web", Err("x answered 404 Not Found".into())).unwrap();
        assert_eq!(unanswered, "web (x answered 404 Not Found)");
        let unreadable = unpublished(11, "web", Ok(b"<html>".to_vec())).unwrap();
        assert!(unreadable.contains("does not read"), "{unreadable}");
    }

    #[test]
    fn each_client_has_one_record_path_per_contract() {
        assert_eq!(
            client_record(11, "harness-extension-local"),
            "contract/11/harness-extension-local.json"
        );
    }
}
