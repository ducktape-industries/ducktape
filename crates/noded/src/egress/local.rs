//! The tools this node serves agents on its own computer, from the folder its founder named: the
//! settings kept in the workspace's local-tools.toml, and the chain reads each call is checked by.
use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use abi::role::egress::{Query, Reply, RequestRow};
use abi::role::identity;
use abi::{BlobId, Origin};
use host::Layer;
use serde::{Deserialize, Serialize};

use crate::{Context, Daemon};

pub const SERVICE: &str = "local-harness";
const SETTINGS: &str = "local-tools.toml";
const TAKEN: &str = "local-tools-taken";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub dir: PathBuf,
    pub manager: u64,
    pub agents: BTreeSet<u64>,
}

struct Reads<E: Context> {
    daemon: Arc<Daemon<E>>,
}

async fn egress<E: Context>(daemon: &Daemon<E>, query: Query) -> Result<Reply, String> {
    let view = daemon.view().map_err(|error| error.to_string())?;
    let source = view.source();
    let role = super::role(&source).ok_or("the network binds no egress role")?;
    super::ask(daemon, &source, &role, &query)
        .await
        .map_err(|error| error.to_string())
}

async fn kind<E: Context>(
    daemon: &Daemon<E>,
    account: u64,
) -> Result<Option<identity::Kind>, String> {
    let view = daemon.view().map_err(|error| error.to_string())?;
    let source = view.source();
    let role = source
        .role(abi::role::IDENTITY)
        .map_err(|error| error.to_string())?;
    let asked = abi::encode(&identity::Query::Profile(account));
    let answer = source
        .query(Layer::Confirmed, daemon.now(), Origin::System, role, asked)
        .await
        .map_err(|error| error.to_string())?
        .map_err(|refusal| refusal.sentence)?;
    match abi::decode(&answer) {
        Ok(identity::Reply::Profile(profile)) => Ok(profile.map(|profile| profile.kind)),
        Ok(_) => Err("identity answered a profile with something else".to_owned()),
        Err(refusal) => Err(refusal.sentence),
    }
}

impl<E: Context> Reads<E> {
    fn waited<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T, String>> + Send + 'static,
    ) -> Result<T, String> {
        let (sent, got) = std::sync::mpsc::channel();
        self.daemon
            .context
            .child("local_tools")
            .spawn(move |_| async move {
                let _ = sent.send(work.await);
            });
        got.recv()
            .map_err(|_| "the node stopped before it answered".to_owned())?
    }
}

impl<E: Context> local_tools::Chain for Reads<E> {
    fn row(&self, id: u64) -> Result<Option<RequestRow>, String> {
        let daemon = self.daemon.clone();
        self.waited(async move {
            match egress(&daemon, Query::Request { id }).await? {
                Reply::Request(row) => Ok(row),
                _ => Err("egress answered a request with something else".to_owned()),
            }
        })
    }

    fn sender(&self, id: u64) -> Result<Option<u64>, String> {
        let daemon = self.daemon.clone();
        self.waited(async move {
            match egress(&daemon, Query::Sender { id }).await? {
                Reply::Sender(sender) => Ok(sender),
                _ => Err("egress answered a sender with something else".to_owned()),
            }
        })
    }

    fn kind(&self, account: u64) -> Result<Option<identity::Kind>, String> {
        let daemon = self.daemon.clone();
        self.waited(async move { kind(&daemon, account).await })
    }

    fn body(&self, parts: &[BlobId]) -> Result<Option<Vec<u8>>, String> {
        super::stored(&self.daemon, parts).map(Some)
    }

    fn open_on(&self, node: &[u8]) -> Result<BTreeSet<u64>, String> {
        let daemon = self.daemon.clone();
        let key = node.to_vec();
        self.waited(async move {
            match egress(&daemon, Query::Assigned { key }).await? {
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

pub(crate) fn serve<E: Context>(daemon: &Arc<Daemon<E>>) -> Result<(), String> {
    let local = match read(&daemon.dir)? {
        None => None,
        Some(settings) => {
            let expect = local_tools::Expect {
                chain: daemon.descriptor.network.clone(),
                service: SERVICE.to_owned(),
                manager: settings.manager,
                agents: settings.agents,
            };
            let reads = Box::new(Reads {
                daemon: daemon.clone(),
            });
            let taken = daemon.dir.join(TAKEN);
            let serving = local_tools::start(reads, expect, settings.dir, taken)
                .map_err(|error| format!("the local tools did not start: {error:#}"))?;
            Some((SERVICE.to_owned(), serving))
        }
    };
    daemon
        .egress
        .serve_local(local)
        .map_err(|refused| refused.to_string())
}

pub(crate) fn set<E: Context>(
    daemon: &Arc<Daemon<E>>,
    settings: Option<Settings>,
) -> Result<(), String> {
    let path = daemon.dir.join(SETTINGS);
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
    serve(daemon)
}
