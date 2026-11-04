//! What this node serves through egress and the HTTP clients that reach it, loaded from
//! `egress.toml` when the node starts, on each `ducktape egress reload` and from each `egress set`.
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use model_gateway::Gateway;
use tokio::sync::watch;

use super::accounts::Accounts;
use super::traffic::{Traffic, TrafficPage};
use noded::Workspace;

use crate::egress::TARGET;
use crate::egress::call::Clients;
use crate::egress::config::{Config, Refused, Upstream};
use noded::wire::Reached;

pub struct Serving {
    pub config: Config,
    pub clients: Clients,
    pub(super) traffic: Traffic,
    pub(super) gateway: Arc<Gateway>,
}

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
    ) -> Result<Serving, Refused> {
        let config = workspace.egress()?;
        let clients = Clients::new(config.reach)?;
        Ok(Serving {
            config,
            clients,
            traffic,
            gateway,
        })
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
    local: Mutex<Option<(String, local_tools::Serving)>>,
}

impl Station {
    pub fn open(workspace: Workspace) -> Result<Station, Refused> {
        let traffic = Traffic::default();
        let gateway = crate::egress::gateway::opened(&workspace)?;
        let seal = workspace.seal_key();
        let seal = Arc::new(seal.map_err(|error| Refused::Seal(error.to_string()))?);
        let serving = Serving::load(&workspace, traffic.clone(), gateway.clone())?;
        let (serving, _) = watch::channel(Arc::new(serving));
        let serving = Arc::new(serving);
        let told = serving.clone();
        let changed = Arc::new(move || told.send_modify(|_| ()));
        let accounts = Accounts::new(gateway.clone(), seal.clone(), changed);
        Ok(Station {
            workspace,
            traffic,
            gateway,
            accounts,
            serving,
            writing: Mutex::new(()),
            local: Mutex::new(None),
        })
    }

    pub(crate) fn serve_local(
        &self,
        local: Option<(String, local_tools::Serving)>,
    ) -> Result<(), Refused> {
        let was = {
            let mut held = self
                .local
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::replace(&mut *held, local)
        };
        drop(was);
        self.reload()
    }

    fn with_local(&self, config: &mut Config) {
        let held = self
            .local
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((name, serving)) = held.as_ref() else {
            return;
        };
        let base = format!("http://{}/", serving.address);
        let Ok(base) = url::Url::parse(&base) else {
            return;
        };
        let upstream = Upstream {
            base,
            secrets: Vec::new(),
            shared: false,
        };
        config.services.insert(name.clone(), upstream);
    }

    pub(crate) fn accounts(&self) -> Accounts {
        self.accounts.clone()
    }

    pub fn reload(&self) -> Result<(), Refused> {
        let _writing = self
            .writing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let loaded = Serving::load(&self.workspace, self.traffic.clone(), self.gateway.clone());
        let serving = match loaded {
            Ok(mut serving) => {
                self.with_local(&mut serving.config);
                serving
            }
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
        Ok(Planned {
            serving: Serving {
                config,
                clients,
                traffic: self.traffic.clone(),
                gateway: self.gateway.clone(),
            },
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
        self.with_local(&mut planned.serving.config);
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
