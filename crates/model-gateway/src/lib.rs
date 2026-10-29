//! The model accounts a node serves an egress service with, kept in one file of its workspace, and
//! the OAuth2 grants it refreshes and the browser logins that mint them, all from provider facts
//! given as data.
mod grant;
mod login;
mod store;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

pub use grant::{Exchange, Exchanged};
pub use login::{Begun, LoginFacts};

pub const ACCOUNT: &str = "x-gateway-account";
pub const PREFER: &str = "x-gateway-prefer";
pub const POOL: &str = "x-gateway-pool";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub name: String,
    pub service: String,
    pub base: String,
    pub auth: Auth,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Auth {
    None,
    Key { header: String, value: String },
    Grant(Grant),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub header: String,
    pub prefix: String,
    pub access: String,
    pub expires_at: u64,
    pub refresh: String,
    pub token_url: String,
    pub client_id: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub form: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub name: String,
    pub service: String,
    pub base: String,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pin {
    Any,
    Prefer(String),
    Only(String),
}

impl Pin {
    pub fn of(headers: &[(String, String)]) -> Pin {
        let named = |wanted: &str| {
            let found = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(wanted));
            found.map(|(_, value)| value.trim().to_owned())
        };
        match (named(ACCOUNT), named(PREFER)) {
            (Some(account), _) => Pin::Only(account),
            (None, Some(account)) => Pin::Prefer(account),
            (None, None) => Pin::Any,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("the model accounts file does not read: {0}")]
    Unread(String),
    #[error("the model accounts file could not be written: {0}")]
    Unwritten(String),
    #[error("no account {0} serves here")]
    Unknown(String),
    #[error("account {0} is held here already")]
    Held(String),
    #[error("no login {0} is waiting here")]
    NoLogin(String),
    #[error("the login does not match: {0}")]
    Mismatched(String),
    #[error("the provider refused the grant: {0}")]
    Grant(String),
}

pub struct Gateway {
    path: PathBuf,
    accounts: Mutex<Vec<Account>>,
    logins: Mutex<BTreeMap<String, login::Waiting>>,
}

impl Gateway {
    pub fn open(path: PathBuf) -> Result<Gateway, Refused> {
        let accounts = store::read(&path)?;
        Ok(Gateway {
            path,
            accounts: Mutex::new(accounts),
            logins: Mutex::new(BTreeMap::new()),
        })
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Vec<Account>> {
        self.accounts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn services(&self) -> Vec<String> {
        let mut services: Vec<String> = self
            .held()
            .iter()
            .map(|account| account.service.clone())
            .collect();
        services.sort();
        services.dedup();
        services
    }

    pub fn pool(&self, service: &str) -> Vec<String> {
        let held = self.held();
        let serving = held.iter().filter(|account| account.service == service);
        serving.map(|account| account.name.clone()).collect()
    }

    pub fn candidates(&self, service: &str, pin: &Pin) -> Vec<String> {
        let pool = self.pool(service);
        match pin {
            Pin::Any => pool,
            Pin::Only(name) => pool.into_iter().filter(|held| held == name).collect(),
            Pin::Prefer(name) => {
                let (preferred, rest): (Vec<String>, Vec<String>) =
                    pool.into_iter().partition(|held| held == name);
                preferred.into_iter().chain(rest).collect()
            }
        }
    }

    pub fn list(&self) -> Vec<Listed> {
        let held = self.held();
        let listed = held.iter().map(|account| Listed {
            name: account.name.clone(),
            service: account.service.clone(),
            base: account.base.clone(),
            kind: match account.auth {
                Auth::None => "none",
                Auth::Key { .. } => "key",
                Auth::Grant(_) => "grant",
            }
            .to_owned(),
        });
        listed.collect()
    }

    pub fn add(&self, account: Account) -> Result<(), Refused> {
        let mut held = self.held();
        let taken = held.iter().any(|kept| kept.name == account.name);
        if taken {
            return Err(Refused::Held(account.name));
        }
        held.push(account);
        store::write(&self.path, &held)
    }

    pub fn remove(&self, name: &str) -> Result<(), Refused> {
        let mut held = self.held();
        let before = held.len();
        held.retain(|account| account.name != name);
        if held.len() == before {
            return Err(Refused::Unknown(name.to_owned()));
        }
        store::write(&self.path, &held)
    }

    fn account(&self, name: &str) -> Result<Account, Refused> {
        let held = self.held();
        let found = held.iter().find(|account| account.name == name);
        found
            .cloned()
            .ok_or_else(|| Refused::Unknown(name.to_owned()))
    }

    fn replace_grant(&self, name: &str, grant: Grant) -> Result<(), Refused> {
        let mut held = self.held();
        let found = held.iter_mut().find(|account| account.name == name);
        let account = found.ok_or_else(|| Refused::Unknown(name.to_owned()))?;
        account.auth = Auth::Grant(grant);
        store::write(&self.path, &held)
    }

    pub async fn reach(
        &self,
        name: &str,
        exchange: &impl Exchange,
        now_ms: u64,
        stale: bool,
    ) -> Result<(String, Vec<(String, String)>), Refused> {
        let account = self.account(name)?;
        let mut headers = account.headers.clone();
        match account.auth {
            Auth::None => {}
            Auth::Key { header, value } => headers.push((header, value)),
            Auth::Grant(grant) => {
                let expiring = grant::expiring(&grant, now_ms);
                let grant = match stale || expiring {
                    true => {
                        let renewed = grant::refreshed(&grant, exchange, now_ms).await?;
                        self.replace_grant(name, renewed.clone())?;
                        renewed
                    }
                    false => grant,
                };
                headers.push((
                    grant.header.clone(),
                    format!("{}{}", grant.prefix, grant.access),
                ));
            }
        }
        Ok((account.base, headers))
    }

    pub fn begin_login(&self, facts: LoginFacts) -> Result<Begun, Refused> {
        let taken = self.held().iter().any(|kept| kept.name == facts.name);
        if taken {
            return Err(Refused::Held(facts.name));
        }
        let (begun, waiting) = login::begin(facts)?;
        let mut logins = self
            .logins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        logins.insert(begun.login.clone(), waiting);
        Ok(begun)
    }

    pub async fn finish_login(
        &self,
        login: &str,
        pasted: &str,
        exchange: &impl Exchange,
        now_ms: u64,
    ) -> Result<String, Refused> {
        let waiting = {
            let mut logins = self
                .logins
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            logins
                .remove(login)
                .ok_or_else(|| Refused::NoLogin(login.to_owned()))?
        };
        let account = login::finish(waiting, pasted, exchange, now_ms).await?;
        let name = account.name.clone();
        self.add(account)?;
        Ok(name)
    }
}
