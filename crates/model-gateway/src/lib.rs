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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub name: String,
    pub service: String,
    pub base: String,
    pub auth: Auth,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub owner: Option<u64>,
    #[serde(default)]
    pub needs_login: bool,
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
    pub form: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub name: String,
    pub service: String,
    pub base: String,
    pub kind: String,
    pub owner: Option<u64>,
    pub needs_login: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pin {
    Any,
    Prefer(String),
    Only(String),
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
    #[error("the provider refused the grant, so the account has to sign in again: {0}")]
    Lapsed(String),
}

pub struct Gateway {
    path: PathBuf,
    accounts: Mutex<Vec<Account>>,
    logins: Mutex<BTreeMap<String, (Option<u64>, login::Waiting)>>,
    members_add: Mutex<bool>,
}

impl Gateway {
    pub fn open(path: PathBuf) -> Result<Gateway, Refused> {
        let accounts = store::read(&path)?;
        let members_add = store::members_add(&path)?;
        Ok(Gateway {
            path,
            accounts: Mutex::new(accounts),
            logins: Mutex::new(BTreeMap::new()),
            members_add: Mutex::new(members_add),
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
        let serving = held
            .iter()
            .filter(|account| account.service == service && !account.needs_login);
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
            owner: account.owner,
            needs_login: account.needs_login,
        });
        listed.collect()
    }

    pub fn add(&self, account: Account) -> Result<(), Refused> {
        let mut held = self.held();
        let renewed = held
            .iter_mut()
            .find(|kept| renews(kept, &account.name, account.owner));
        if let Some(kept) = renewed {
            *kept = account;
            return store::write(&self.path, &held);
        }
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

    pub fn owner(&self, name: &str) -> Result<Option<u64>, Refused> {
        self.account(name).map(|account| account.owner)
    }

    pub fn needs_login(&self, name: &str) -> bool {
        self.account(name).is_ok_and(|account| account.needs_login)
    }

    pub fn operated_bases(&self, service: &str) -> Vec<String> {
        let held = self.held();
        let operated = held
            .iter()
            .filter(|account| account.service == service && account.owner.is_none());
        operated.map(|account| account.base.clone()).collect()
    }

    pub fn members_add(&self) -> bool {
        *self
            .members_add
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn set_members_add(&self, add: bool) -> Result<(), Refused> {
        let mut kept = self
            .members_add
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        store::set_members_add(&self.path, add)?;
        *kept = add;
        Ok(())
    }

    fn lapsed(&self, name: &str, refused: Refused) -> Refused {
        if !matches!(refused, Refused::Lapsed(_)) {
            return refused;
        }
        let mut held = self.held();
        if let Some(account) = held.iter_mut().find(|account| account.name == name) {
            account.needs_login = true;
        }
        match store::write(&self.path, &held) {
            Ok(()) => refused,
            Err(unwritten) => unwritten,
        }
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
                        let renewed = grant::refreshed(&grant, exchange, now_ms).await;
                        let renewed = renewed.map_err(|refused| self.lapsed(name, refused))?;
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

    pub fn begin_login(&self, facts: LoginFacts, owner: Option<u64>) -> Result<Begun, Refused> {
        let taken = self
            .held()
            .iter()
            .any(|kept| kept.name == facts.name && !renews(kept, &facts.name, owner));
        if taken {
            return Err(Refused::Held(facts.name));
        }
        let (begun, waiting) = login::begin(facts)?;
        let mut logins = self
            .logins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        logins.retain(|_, (begun_by, _)| *begun_by != owner);
        logins.insert(begun.login.clone(), (owner, waiting));
        Ok(begun)
    }

    pub async fn finish_login(
        &self,
        login: &str,
        pasted: &str,
        exchange: &impl Exchange,
        now_ms: u64,
        owner: Option<u64>,
    ) -> Result<String, Refused> {
        let waiting = {
            let mut logins = self
                .logins
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let theirs = logins
                .get(login)
                .is_some_and(|(begun_by, _)| *begun_by == owner);
            let waiting = theirs.then(|| logins.remove(login)).flatten();
            let (_, waiting) = waiting.ok_or_else(|| Refused::NoLogin(login.to_owned()))?;
            waiting
        };
        let mut account = login::finish(waiting, pasted, exchange, now_ms).await?;
        account.owner = owner;
        let name = account.name.clone();
        self.add(account)?;
        Ok(name)
    }
}

fn renews(kept: &Account, name: &str, owner: Option<u64>) -> bool {
    kept.name == name && kept.needs_login && kept.owner == owner
}
