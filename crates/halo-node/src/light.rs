//! A light node's trust: one epoch's validator set, moved by each epoch close its node proves and
//! kept in the workspace, and the rows it reads through its node: taken as told unless `[light] verify`
//! has it check each write it is shown. That one is the row's last, or a row absent, is the node's word.
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use abi::chain::Layer;
use abi::{Entry, Scan};
use borsh::{BorshDeserialize, BorshSerialize};
use futures::StreamExt as _;
use light::{Accepted, Asked, Found, Prove, Proved, Refused, Trust};

use node_client::Client;
use node_client::wire::MOST_LISTED;
use node_home::{LightSettings, Workspace};

const TARGET: &str = "ducktape::light";
const KEPT: &str = node_home::names::LIGHT_TRUST;

pub struct LightNode {
    trust: Mutex<Trust>,
    kept: PathBuf,
    own: Teller,
    stamps: AtomicBool,
    behind: AtomicU64,
    remembered: Mutex<BTreeMap<(String, Vec<u8>), Remembered>>,
    verify: bool,
}

/// A node the chain is read through, and the newest head it told, which only reads through that node wait past.
pub(crate) struct Teller {
    node: Client,
    tip: AtomicU64,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct KeptTrust(Trust);

impl stored::Stored for KeptTrust {
    const RECORD: &'static str = "the light node's trust";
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
            "the node proves no close from the trusted epoch {} on: the newest it proves is of \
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

/// What a close says of a row. One read `whole`, as it stands at a height, is told by no close
/// before that height, since a later write may have changed it; a write asked for by its value holds
/// whenever its close was.
fn step(found: Option<&Found>, whole: bool, closed_after: bool) -> Step {
    let may_have_changed = whole && !closed_after;
    match found {
        _ if may_have_changed => Step::Wait,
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

fn first_of(trust: &Trust) -> u64 {
    trust.epoch.saturating_mul(trust.epoch_length)
}

fn behind(trust: &Trust, proven: u64, heard: u64) -> Early {
    let last_before_the_trusted_epoch = first_of(trust).saturating_sub(1);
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
        node: &Client,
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
            .and_then(|bytes| stored::decode::<KeptTrust>(&bytes).ok())
            .map(|KeptTrust(trust)| trust);
        Ok(LightNode {
            trust: Mutex::new(kept_trust(configured, read)),
            kept,
            own: Teller::of(node.clone()),
            stamps: AtomicBool::new(false),
            behind: AtomicU64::new(0),
            remembered: Mutex::default(),
            verify: settings.verify,
        })
    }

    pub fn verifies(&self) -> bool {
        self.verify
    }

    pub fn stamps(&self) -> bool {
        self.stamps.load(Ordering::Relaxed)
    }

    pub(crate) fn first_of_the_trusted_epoch(&self) -> u64 {
        let trust = self.trust.lock();
        first_of(&trust.unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    pub fn trusted(&self) -> Result<Trust, String> {
        self.trust
            .lock()
            .map(|trust| trust.clone())
            .map_err(|_| "the light node's trust is poisoned".to_owned())
    }
}

mod reading;

#[cfg(test)]
mod tests;
