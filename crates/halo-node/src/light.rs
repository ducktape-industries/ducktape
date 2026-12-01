//! A light node's trust: one epoch's validator set, moved by each epoch close a source proves and
//! kept in the workspace, and the rows it reads through its node: taken as told unless `[light]
//! verify` is set, and then each checked under that trust, so it believes no node it asks.
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use abi::chain::Layer;
use abi::{Entry, Scan};
use futures::StreamExt as _;
use light::{Accepted, Asked, Found, Prove, Proved, Refused, Trust};

use node_client::Client;
use node_client::wire::MOST_LISTED;
use node_home::{LightSettings, Workspace};

const TARGET: &str = "ducktape::light";
const KEPT: &str = "light.trust";

pub struct LightNode {
    trust: Mutex<Trust>,
    kept: PathBuf,
    sources: Vec<Client>,
    tip: AtomicU64,
    stamps: AtomicBool,
    behind: AtomicU64,
    remembered: Mutex<BTreeMap<(String, Vec<u8>), Remembered>>,
    verify: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Remembered {
    size: u64,
    value: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Sought {
    Written(Vec<u8>),
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seek {
    pub key: Vec<u8>,
    pub value: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Patience {
    Fails,
    Waits,
}

impl Patience {
    fn through(self, source: &Client) -> Client {
        match self {
            Patience::Fails => source.clone(),
            Patience::Waits => source.clone().patient(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Read {
    sought: Vec<Sought>,
    log: String,
    close: u64,
}

enum Proof {
    At(Box<(Accepted, Proved)>),
    Early(Early),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Early {
    trusted: u64,
    proven: u64,
    waits: u64,
    ends: u64,
}

impl std::fmt::Display for Early {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "no source proves a close from the trusted epoch {} on: the newest they prove is of \
             epoch {}, and the trusted epoch ends at height {}",
            self.trusted, self.proven, self.ends
        )
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Found(Vec<u8>),
    Page(u64),
    Wait,
    Missing,
}

fn step(found: Option<&Found>, closed_after: bool) -> Step {
    match found {
        Some(Found::Written { value, .. }) => Step::Found(value.clone()),
        Some(Found::Before(end)) => Step::Page(*end),
        Some(Found::Unheld) => Step::Wait,
        _ if closed_after => Step::Missing,
        _ => Step::Wait,
    }
}

fn goes_back(before: Option<u64>, end: u64) -> bool {
    before.is_none_or(|before| end < before)
}

fn paged_on(paged: Option<u64>, close: u64, after: u64) -> bool {
    paged.is_none_or(|paged| paged == close || paged >= after)
}

fn opening(epoch: u64, epoch_length: u64) -> u64 {
    epoch.saturating_add(1).saturating_mul(epoch_length)
}

fn stamped(accepted: &Accepted, epoch_length: u64) -> bool {
    accepted.block > accepted.epoch.saturating_mul(epoch_length)
}

fn logged(accepted: &Accepted, program: &str) -> Option<u64> {
    (accepted.roots.iter())
        .find(|root| root.program == program)
        .map(|root| root.size)
}

fn placed_at<'a>(program: &'a str, opened: impl IntoIterator<Item = &'a str>) -> &'a str {
    let others: Vec<&str> = (opened.into_iter())
        .filter(|log| *log != light::NETWORK)
        .collect();
    match others.as_slice() {
        &[log] => log,
        _ => program,
    }
}

fn binds(placed: &[Sought], log: &str) -> bool {
    matches!(placed, [Sought::Written(place)] if place.as_slice() == log.as_bytes())
}

fn exact(key: &[u8]) -> Scan {
    Scan {
        lo: key.to_vec(),
        hi: Some([key, &[0]].concat()),
        reverse: false,
        limit: Some(1),
    }
}

async fn told<S, F>(rows: &[Seek], scan: S) -> Result<Vec<Sought>, String>
where
    S: Fn(Scan) -> F,
    F: std::future::Future<Output = Result<Vec<Entry>, String>>,
{
    let mut sought = Vec::with_capacity(rows.len());
    for row in rows {
        let entries = scan(exact(&row.key)).await?;
        let read = entries.into_iter().find(|entry| entry.key == row.key);
        sought.push(match read {
            Some(entry) => Sought::Written(entry.value),
            None => Sought::Missing,
        });
    }
    Ok(sought)
}

fn behind(trust: &Trust, proven: u64, heard: u64) -> Early {
    let first_of_the_trusted_epoch = trust.epoch.saturating_mul(trust.epoch_length);
    let last_before_the_trusted_epoch = first_of_the_trusted_epoch.saturating_sub(1);
    Early {
        trusted: trust.epoch,
        proven,
        waits: heard.max(last_before_the_trusted_epoch),
        ends: opening(trust.epoch, trust.epoch_length),
    }
}

fn kept_trust(configured: Trust, kept: Option<Trust>) -> Trust {
    let later = kept.filter(|kept| {
        let same_network = kept.network == configured.network;
        let same_epochs = kept.epoch_length == configured.epoch_length;
        same_network && same_epochs && kept.epoch > configured.epoch
    });
    later.unwrap_or(configured)
}

impl LightNode {
    pub fn open(
        workspace: &Workspace,
        settings: &LightSettings,
        first: &Client,
    ) -> Result<LightNode, String> {
        let validators = settings
            .validators
            .iter()
            .map(|key| {
                hex::decode(key).map_err(|error| format!("[light] validator {key}: {error}"))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let configured = Trust {
            network: settings.network.clone(),
            epoch_length: settings.epoch_length,
            epoch: settings.epoch,
            validators,
        };
        let kept = workspace.dir().join(KEPT);
        let read = std::fs::read(&kept)
            .ok()
            .and_then(|bytes| abi::decode::<Trust>(&bytes).ok());
        tracing::info!(
            target: TARGET,
            event = "light_opened",
            verify = settings.verify,
            "the light node reads rows through its node, proving them only when it verifies"
        );
        Ok(LightNode {
            trust: Mutex::new(kept_trust(configured, read)),
            kept,
            sources: vec![first.clone()],
            tip: AtomicU64::new(0),
            stamps: AtomicBool::new(false),
            behind: AtomicU64::new(0),
            remembered: Mutex::default(),
            verify: settings.verify,
        })
    }

    pub fn tip(&self) -> u64 {
        self.tip.load(Ordering::Relaxed)
    }

    pub fn verifies(&self) -> bool {
        self.verify
    }

    pub fn stamps(&self) -> bool {
        self.stamps.load(Ordering::Relaxed)
    }

    pub fn trusted(&self) -> Result<Trust, String> {
        self.trust
            .lock()
            .map(|trust| trust.clone())
            .map_err(|_| "the light node's trust is poisoned".to_owned())
    }

    pub fn sources(&self) -> &[Client] {
        &self.sources
    }
}

mod reading;

#[cfg(test)]
mod tests;
