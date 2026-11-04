//! The local-harness tools a halo node serves agents on its own computer, from the folder its
//! operator named in local-tools.toml, each call checked against the chain its source answers for.
use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};

use abi::role::egress::{Query, Reply, RequestRow};
use abi::role::identity;
use abi::{BlobId, ProgramId};
use host::Layer;
use noded::Client;
use serde::{Deserialize, Serialize};

use crate::egress::Station;

pub const SERVICE: &str = "local-harness";
const SETTINGS: &str = "local-tools.toml";
const TAKEN: &str = "local-tools-taken";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub dir: PathBuf,
    pub manager: u64,
    pub agents: BTreeSet<u64>,
}

struct Reads {
    client: Client,
    runtime: tokio::runtime::Handle,
}

async fn role(client: &Client, name: &str) -> Result<ProgramId, String> {
    let status = client.status().await.map_err(|error| error.to_string())?;
    status
        .roles
        .get(name)
        .cloned()
        .ok_or_else(|| format!("the network binds no {name} role"))
}

async fn egress(client: &Client, query: Query) -> Result<Reply, String> {
    let program = role(client, abi::role::EGRESS).await?;
    let answer = client
        .query_unsigned(Layer::Confirmed, &program, abi::encode(&query))
        .await
        .map_err(|error| error.to_string())?;
    abi::decode(&answer).map_err(|refusal| refusal.sentence)
}

async fn kind(client: &Client, account: u64) -> Result<Option<identity::Kind>, String> {
    let program = role(client, abi::role::IDENTITY).await?;
    let asked = abi::encode(&identity::Query::Profile(account));
    let answer = client
        .query_unsigned(Layer::Confirmed, &program, asked)
        .await
        .map_err(|error| error.to_string())?;
    match abi::decode(&answer) {
        Ok(identity::Reply::Profile(profile)) => Ok(profile.map(|profile| profile.kind)),
        Ok(_) => Err("identity answered a profile with something else".to_owned()),
        Err(refusal) => Err(refusal.sentence),
    }
}

async fn body(client: &Client, parts: Vec<BlobId>) -> Result<Option<Vec<u8>>, String> {
    if parts.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let framed = client
        .blobs(&parts)
        .await
        .map_err(|error| error.to_string())?;
    crate::egress::lane::vouched::joined(&parts, framed).map(Some)
}

impl Reads {
    fn waited<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T, String>> + Send + 'static,
    ) -> Result<T, String> {
        let (sent, got) = std::sync::mpsc::channel();
        self.runtime.spawn(async move {
            let _ = sent.send(work.await);
        });
        got.recv()
            .map_err(|_| "the halo node stopped before it answered".to_owned())?
    }
}

impl local_tools::Chain for Reads {
    fn row(&self, id: u64) -> Result<Option<RequestRow>, String> {
        let client = self.client.clone();
        self.waited(async move {
            match egress(&client, Query::Request { id }).await? {
                Reply::Request(row) => Ok(row),
                _ => Err("egress answered a request with something else".to_owned()),
            }
        })
    }

    fn sender(&self, id: u64) -> Result<Option<u64>, String> {
        let client = self.client.clone();
        self.waited(async move {
            match egress(&client, Query::Sender { id }).await? {
                Reply::Sender(sender) => Ok(sender),
                _ => Err("egress answered a sender with something else".to_owned()),
            }
        })
    }

    fn kind(&self, account: u64) -> Result<Option<identity::Kind>, String> {
        let client = self.client.clone();
        self.waited(async move { kind(&client, account).await })
    }

    fn body(&self, parts: &[BlobId]) -> Result<Option<Vec<u8>>, String> {
        let client = self.client.clone();
        let parts = parts.to_vec();
        self.waited(async move { body(&client, parts).await })
    }

    fn open_on(&self, node: &[u8]) -> Result<BTreeSet<u64>, String> {
        let client = self.client.clone();
        let key = node.to_vec();
        self.waited(async move {
            match egress(&client, Query::Assigned { key }).await? {
                Reply::Requests(rows) => Ok(rows.iter().map(|row| row.id).collect()),
                _ => Err("egress answered open requests with something else".to_owned()),
            }
        })
    }
}

fn read(dir: &Path) -> Result<Option<Settings>, String> {
    let path = dir.join(SETTINGS);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{} does not read: {error}", path.display())),
    };
    let settings = toml::from_str(&text)
        .map_err(|error| format!("{} does not parse: {error}", path.display()))?;
    Ok(Some(settings))
}

pub(crate) fn serve(
    home: &Path,
    station: &Station,
    client: &Client,
    network: &str,
) -> Result<(), String> {
    let local = match read(home)? {
        None => None,
        Some(settings) => {
            let expect = local_tools::Expect {
                chain: network.to_owned(),
                service: SERVICE.to_owned(),
                manager: settings.manager,
                agents: settings.agents,
            };
            let reads = Box::new(Reads {
                client: client.clone(),
                runtime: tokio::runtime::Handle::current(),
            });
            let serving = local_tools::start(reads, expect, settings.dir, home.join(TAKEN))
                .map_err(|error| format!("the local tools did not start: {error:#}"))?;
            Some((SERVICE.to_owned(), serving))
        }
    };
    station
        .serve_local(local)
        .map_err(|refused| refused.to_string())
}

pub(crate) fn set(
    home: &Path,
    station: &Station,
    client: &Client,
    network: &str,
    settings: Option<Settings>,
) -> Result<(), String> {
    let path = home.join(SETTINGS);
    match &settings {
        Some(settings) => {
            if !settings.dir.is_dir() {
                return Err(format!(
                    "{} is not a folder on this computer",
                    settings.dir.display()
                ));
            }
            let text = toml::to_string(settings).map_err(|error| error.to_string())?;
            std::fs::write(&path, text)
                .map_err(|error| format!("{} was not written: {error}", path.display()))?;
        }
        None => match std::fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{} was not removed: {error}", path.display()));
            }
            _ => {}
        },
    }
    serve(home, station, client, network)
}
