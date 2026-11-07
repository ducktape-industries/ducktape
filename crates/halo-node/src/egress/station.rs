//! What this node serves through egress and the HTTP clients that reach it, loaded from
//! `egress.toml` when the node starts, on each `ducktape egress reload` and from each `egress set`.
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use abi::role::egress::Capability;
use model_gateway::Gateway;
use tokio::sync::watch;

use super::accounts::Accounts;
use super::local::{Local, Settings};
use super::traffic::{Traffic, TrafficPage};
use node_home::Workspace;

use crate::egress::TARGET;
use crate::egress::call::Clients;
use crate::egress::config::{Config, Refused, Wasm};
use node_client::wire::Reached;

pub struct Serving {
    pub config: Config,
    pub clients: Clients,
    pub(super) traffic: Traffic,
    pub(super) gateway: Arc<Gateway>,
    pub(super) local: Local,
}

const LOCAL: [Capability; 5] = [
    Capability::Chain,
    Capability::Stream,
    Capability::Secrets,
    Capability::Process,
    Capability::Workdir,
];

impl Serving {
    pub fn served(&self) -> Vec<String> {
        let mut served = self.config.served();
        for account in self.gateway.list() {
            let unlisted = !served.contains(&account.service);
            if unlisted {
                served.push(account.service);
            }
        }
        served
    }

    pub(super) fn serves_gateway(&self, name: &str) -> bool {
        let named = self.config.gateway.contains(name);
        let held = self
            .gateway
            .list()
            .iter()
            .any(|account| account.service == name);
        named || held
    }

    fn load(
        workspace: &Workspace,
        traffic: Traffic,
        gateway: Arc<Gateway>,
        local: Local,
    ) -> Result<Serving, Refused> {
        let config = workspace.egress()?;
        let clients = Clients::new(config.reach)?;
        let mut serving = Serving {
            config,
            clients,
            traffic,
            gateway,
            local,
        };
        serving.with_local();
        Ok(serving)
    }

    fn with_local(&mut self) {
        let served = self.local.served();
        if served.is_empty() {
            return;
        }
        let wasm = self.config.wasm.get_or_insert_with(|| Wasm {
            offer: Vec::new(),
            fuel: None,
            memory_bytes: None,
            services: BTreeSet::new(),
        });
        wasm.services.extend(served);
        for need in LOCAL {
            let unoffered = !wasm.offer.contains(&need);
            if unoffered {
                wasm.offer.push(need);
            }
        }
        wasm.offer.sort();
    }
}

pub struct Planned {
    serving: Serving,
    text: String,
    pub tally: Tally,
}

impl Planned {
    pub async fn reach(&self, wait: Duration) -> Vec<(String, Reached)> {
        let clients = &self.serving.clients;
        let calls = self
            .serving
            .config
            .services
            .iter()
            .map(|(name, upstream)| async move {
                (name.clone(), clients.reach(&upstream.base, wait).await)
            });
        futures::future::join_all(calls).await
    }
}

pub struct Station {
    workspace: Workspace,
    traffic: Traffic,
    gateway: Arc<Gateway>,
    accounts: Accounts,
    serving: Arc<watch::Sender<Arc<Serving>>>,
    writing: Mutex<()>,
    local: Local,
}

impl Station {
    pub fn open(workspace: Workspace) -> Result<Station, Refused> {
        let traffic = Traffic::default();
        let gateway = crate::egress::gateway::opened(&workspace)?;
        workspace.forget_seal_key().map_err(Refused::SealKeyKept)?;
        let local = Local::at(workspace.dir());
        let serving = Serving::load(&workspace, traffic.clone(), gateway.clone(), local.clone())?;
        let (serving, _) = watch::channel(Arc::new(serving));
        let serving = Arc::new(serving);
        let told = serving.clone();
        let changed = Arc::new(move || told.send_modify(|_| ()));
        let accounts = Accounts::new(gateway.clone(), changed);
        Ok(Station {
            workspace,
            traffic,
            gateway,
            accounts,
            serving,
            writing: Mutex::new(()),
            local,
        })
    }

    pub(crate) async fn set_local(
        &self,
        service: &str,
        settings: Option<&Settings>,
    ) -> Result<(), String> {
        self.local
            .set(service, settings)
            .await
            .map_err(|refusal| refusal.sentence)?;
        self.reload().map_err(|refused| refused.to_string())
    }

    pub(crate) fn dir(&self) -> std::path::PathBuf {
        self.workspace.dir().to_path_buf()
    }

    pub(crate) fn accounts(&self) -> Accounts {
        self.accounts.clone()
    }

    pub fn reload(&self) -> Result<(), Refused> {
        let _writing = self
            .writing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let loaded = Serving::load(
            &self.workspace,
            self.traffic.clone(),
            self.gateway.clone(),
            self.local.clone(),
        );
        let serving = match loaded {
            Ok(serving) => serving,
            Err(refused) => {
                tracing::warn!(
                    target: TARGET,
                    event = "egress_reload_refused",
                    reason = refused.reason(),
                    "egress.toml was refused; the node serves what it served before"
                );
                return Err(refused);
            }
        };
        let now = Arc::new(serving);
        let was = self.serving.send_replace(now.clone());
        let tally = Tally::between(&was.config, &now.config);
        tracing::info!(
            target: TARGET,
            event = "egress_reloaded",
            served = tally.served,
            added = tally.added,
            removed = tally.removed,
            changed = tally.changed,
            "the node re-read egress.toml"
        );
        Ok(())
    }

    pub fn grants(&self) -> std::io::Result<Vec<Vec<u8>>> {
        self.workspace.egress_grants()
    }

    pub fn operator(&self) -> std::io::Result<Option<Vec<u8>>> {
        self.workspace.operator()
    }

    pub fn plan(&self, text: String) -> Result<Planned, Refused> {
        let config = self.workspace.egress_from(&text)?;
        let clients = Clients::new(config.reach)?;
        let tally = Tally::between(&self.current().config, &config);
        let mut serving = Serving {
            config,
            clients,
            traffic: self.traffic.clone(),
            gateway: self.gateway.clone(),
            local: self.local.clone(),
        };
        serving.with_local();
        Ok(Planned {
            serving,
            text,
            tally,
        })
    }

    pub fn put(&self, mut planned: Planned) -> Result<Tally, Refused> {
        let _writing = self
            .writing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.workspace
            .write_egress(&planned.text)
            .map_err(Refused::Unwritten)?;
        planned.serving.traffic = self.traffic.clone();
        self.serving.send_replace(Arc::new(planned.serving));
        let tally = planned.tally;
        tracing::info!(
            target: TARGET,
            event = "egress_set",
            served = tally.served,
            added = tally.added,
            removed = tally.removed,
            changed = tally.changed,
            "the node serves the egress.toml it was sent"
        );
        Ok(tally)
    }

    pub fn traffic(&self, after: Option<&str>, limit: usize) -> TrafficPage {
        self.traffic.read(after, limit)
    }

    pub fn current(&self) -> Arc<Serving> {
        self.serving.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Arc<Serving>> {
        self.serving.subscribe()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Tally {
    pub served: usize,
    pub added: usize,
    pub removed: usize,
    pub changed: usize,
}

impl Tally {
    pub fn between(was: &Config, now: &Config) -> Tally {
        let before: BTreeSet<String> = was.served().into_iter().collect();
        let after: BTreeSet<String> = now.served().into_iter().collect();
        let services = now.services.iter().filter(|(name, upstream)| {
            was.services
                .get(*name)
                .is_some_and(|earlier| earlier != *upstream)
        });
        let peers = now.crosspond.iter().filter(|(name, peer)| {
            was.crosspond
                .get(*name)
                .is_some_and(|earlier| earlier != *peer)
        });
        let changed = services.count() + peers.count();
        Tally {
            served: after.len(),
            added: after.difference(&before).count(),
            removed: before.difference(&after).count(),
            changed,
        }
    }
}

#[cfg(test)]
mod tests;
