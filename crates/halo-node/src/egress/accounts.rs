//! The model accounts this node serves, as its operator or, once the operator lets them, a member
//! asks: listed, a key added, a browser login begun and finished, an account removed, each secret
//! sealed to a one-time recipient the node handed that asker (`delivery`).
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use abi::{Refusal, reason};
use axum::Router;
use axum::extract::{Query, State};
use axum::response::Html;
use axum::routing::get;
use delivery::Pending;
use model_gateway::{Account, Auth, Gateway, Listed, LoginFacts, Refused};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use url::Url;

use crate::egress::Station;
use crate::egress::call::private_literal;
use crate::egress::gateway::{Tokens, now_ms};
use node_client::wire::{AccountsAnswer, AccountsAsk, Asker, HeldAccount, ListedAccount, Sealed};

const PAGE: usize = 20;
const CAME_BACK: &str = "<!doctype html><meta charset=utf-8><title>Signed in</title><p>Signed in. You can close this tab and go back to ducktape.</p>";
const TURNED_AWAY: &str = "<!doctype html><meta charset=utf-8><title>Not signed in</title><p>The sign-in did not finish. Go back to ducktape and try again.</p>";

type Outcome = Option<Result<String, Refusal>>;

#[derive(Clone)]
pub(crate) struct Accounts {
    gateway: Arc<Gateway>,
    waiting: Arc<Mutex<HashMap<Asker, Pending>>>,
    logins: Arc<Mutex<Logins>>,
    changed: Arc<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
struct Logins {
    ended: HashMap<String, (Option<u64>, watch::Sender<Outcome>)>,
    catching: HashMap<u16, Catching>,
}

struct Catching {
    login: String,
    stop: oneshot::Sender<()>,
    served: tokio::task::JoinHandle<()>,
}

pub(crate) struct Reach<'a> {
    pub client: &'a reqwest::Client,
}

impl Accounts {
    pub(crate) fn new(gateway: Arc<Gateway>, changed: Arc<dyn Fn() + Send + Sync>) -> Accounts {
        Accounts {
            gateway,
            waiting: Arc::default(),
            logins: Arc::default(),
            changed,
        }
    }

    pub(crate) fn of(workspace: &node_home::Workspace) -> Result<Accounts, String> {
        let gateway =
            crate::egress::gateway::opened(workspace).map_err(|refused| refused.to_string())?;
        Ok(Accounts::new(gateway, Arc::new(|| ())))
    }

    pub(crate) async fn stop(&self) {
        let catching: Vec<Catching> = self
            .lock()
            .catching
            .drain()
            .map(|(_, catching)| catching)
            .collect();
        for catching in catching {
            catching.stop.send(()).ok();
            catching.served.await.ok();
        }
    }

    fn lock(&self) -> MutexGuard<'_, Logins> {
        self.logins.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn waiting(&self) -> MutexGuard<'_, HashMap<Asker, Pending>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn members_add(&self) -> bool {
        self.gateway.members_add()
    }

    fn may_serve(&self, asker: Asker, service: &str, base: &str) -> Result<(), Refusal> {
        let Asker::Member(account) = asker else {
            return Ok(());
        };
        let own = service
            .split_once('.')
            .is_some_and(|(_, whose)| whose == account.to_string());
        if own {
            return Ok(());
        }
        let operated = self.gateway.operated_bases(service);
        if operated.iter().any(|kept| kept == base) {
            return Ok(());
        }
        let sentence = match operated.is_empty() {
            true => format!(
                "a member adds an account to a service this node's operator serves, or to its own (like anthropic.{account}); not to {service}"
            ),
            false => format!(
                "a member's account joins {service} only at the base this node's own {service} accounts use, not {base}"
            ),
        };
        Err(Refusal::new(reason::UNAUTHORIZED, sentence))
    }

    fn may_reach(&self, asker: Asker, urls: &[&str]) -> Result<(), Refusal> {
        let Asker::Member(_) = asker else {
            return Ok(());
        };
        match urls.iter().find(|url| private_literal(url)) {
            None => Ok(()),
            Some(url) => Err(Refusal::new(
                reason::UNAUTHORIZED,
                format!("a member's account reaches only public addresses, not {url}"),
            )),
        }
    }

    fn may_remove(&self, asker: Asker, name: &str) -> Result<(), Refusal> {
        let Asker::Member(account) = asker else {
            return Ok(());
        };
        let owner = self.gateway.owner(name).map_err(refused)?;
        match owner == Some(account) {
            true => Ok(()),
            false => Err(Refusal::new(
                reason::UNAUTHORIZED,
                format!(
                    "account {name} is not yours: a member removes only the accounts they added"
                ),
            )),
        }
    }

    async fn begin(
        &self,
        mut facts: LoginFacts,
        owner: Option<u64>,
        client: &reqwest::Client,
    ) -> Result<AccountsAnswer, Refusal> {
        self.replace(owner).await;
        let mut listening = None;
        let caught_here = owner.is_none();
        let redirect = loopback(&facts.redirect_uri).filter(|_| caught_here);
        if let Some(mut redirect) = redirect {
            let port = redirect.port().unwrap_or(80);
            if let Ok(bound) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
                let at = bound.local_addr().map(|address| address.port());
                if let Ok(at) = at {
                    redirect.set_port(Some(at)).ok();
                    facts.redirect_uri = redirect.to_string();
                    listening = Some((bound, at, redirect.path().to_owned()));
                }
            }
        }
        let begun = self.gateway.begin_login(facts, owner).map_err(refused)?;
        let (ended, _) = watch::channel(None);
        self.lock()
            .ended
            .insert(begun.login.clone(), (owner, ended));
        if let Some((bound, port, path)) = listening {
            let caught = Catcher {
                accounts: self.clone(),
                login: begun.login.clone(),
                owner,
                client: client.clone(),
            };
            self.catch(bound, port, path, caught);
        }
        Ok(AccountsAnswer::Begun {
            login: begun.login,
            url: begun.url,
        })
    }

    async fn replace(&self, owner: Option<u64>) {
        let replaced = Refusal::new(reason::WRONG_STATE, "another sign-in took this one's place");
        let stopped: Vec<Catching> = {
            let mut logins = self.lock();
            let earlier: Vec<String> = logins
                .ended
                .iter()
                .filter(|(_, (begun_by, _))| *begun_by == owner)
                .map(|(login, _)| login.clone())
                .collect();
            for login in &earlier {
                if let Some((_, ended)) = logins.ended.remove(login) {
                    ended.send_if_modified(|outcome| {
                        let open = outcome.is_none();
                        if open {
                            *outcome = Some(Err(replaced.clone()));
                        }
                        open
                    });
                }
            }
            let ports: Vec<u16> = logins
                .catching
                .iter()
                .filter(|(_, catching)| earlier.contains(&catching.login))
                .map(|(port, _)| *port)
                .collect();
            ports
                .iter()
                .filter_map(|port| logins.catching.remove(port))
                .collect()
        };
        for catching in stopped {
            catching.stop.send(()).ok();
            catching.served.await.ok();
        }
    }

    fn catch(&self, bound: TcpListener, port: u16, path: String, catcher: Catcher) {
        let (stop, stopping) = oneshot::channel::<()>();
        let login = catcher.login.clone();
        let catcher = Arc::new(catcher);
        let app = Router::new()
            .route(&path, get(came_back))
            .with_state(catcher);
        let served = tokio::spawn(async move {
            let stopped = async {
                stopping.await.ok();
            };
            axum::serve(bound, app)
                .with_graceful_shutdown(stopped)
                .await
                .ok();
        });
        let catching = Catching {
            login,
            stop,
            served,
        };
        self.lock().catching.insert(port, catching);
    }

    async fn finish(
        &self,
        login: &str,
        pasted: &str,
        owner: Option<u64>,
        client: &reqwest::Client,
    ) -> Result<String, Refusal> {
        let tokens = Tokens(client);
        let finishing = self
            .gateway
            .finish_login(login, pasted, &tokens, now_ms(), owner);
        let finished = finishing.await.map_err(refused);
        let signed_in = finished.is_ok();
        if signed_in {
            (self.changed)();
        }
        self.ended(login, finished.clone());
        finished
    }

    fn ended(&self, login: &str, outcome: Result<String, Refusal>) {
        let mut logins = self.lock();
        if let Some((_, ended)) = logins.ended.get(login) {
            ended.send_replace(Some(outcome));
        }
        let caught: Vec<u16> = logins
            .catching
            .iter()
            .filter(|(_, catching)| catching.login == login)
            .map(|(port, _)| *port)
            .collect();
        for port in caught {
            if let Some(catching) = logins.catching.remove(&port) {
                catching.stop.send(()).ok();
            }
        }
    }

    async fn caught(&self, login: &str, owner: Option<u64>) -> Result<String, Refusal> {
        let waiting = self
            .lock()
            .ended
            .get(login)
            .filter(|(begun_by, _)| *begun_by == owner)
            .map(|(_, ended)| ended.subscribe());
        let mut waiting = waiting.ok_or_else(|| {
            Refusal::new(reason::NOT_FOUND, format!("no sign-in {login} is waiting"))
        })?;
        let outcome = waiting.wait_for(Option::is_some).await;
        let unheard = || Refusal::new(reason::WRONG_STATE, "the sign-in ended unheard");
        let outcome = outcome.map_err(|_| unheard())?.clone();
        outcome.unwrap_or_else(|| Err(unheard()))
    }
}

struct Catcher {
    accounts: Accounts,
    login: String,
    owner: Option<u64>,
    client: reqwest::Client,
}

async fn came_back(
    State(catcher): State<Arc<Catcher>>,
    Query(query): Query<HashMap<String, String>>,
) -> Html<&'static str> {
    let Some(code) = query.get("code") else {
        let said = query.get("error").map_or("no code", String::as_str);
        let sentence = format!("the provider did not sign in: {said}");
        catcher.accounts.ended(
            &catcher.login,
            Err(Refusal::new(reason::UNAUTHORIZED, sentence)),
        );
        return Html(TURNED_AWAY);
    };
    let pasted = match query.get("state") {
        Some(state) => format!("{code}#{state}"),
        None => code.clone(),
    };
    let finished = catcher
        .accounts
        .finish(&catcher.login, &pasted, catcher.owner, &catcher.client)
        .await;
    match finished {
        Ok(_) => Html(CAME_BACK),
        Err(_) => Html(TURNED_AWAY),
    }
}

fn loopback(redirect: &str) -> Option<Url> {
    let url = Url::parse(redirect).ok()?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1"));
    (url.scheme() == "http" && local).then_some(url)
}

pub(crate) async fn answer(
    station: &Station,
    asker: Asker,
    asked: AccountsAsk,
) -> Result<AccountsAnswer, Refusal> {
    let serving = station.current();
    let owner = match asker {
        Asker::Operator => None,
        Asker::Member(account) => Some(account),
    };
    let reach = Reach {
        client: serving.clients.for_owner(owner),
    };
    answer_with(&station.accounts(), reach, asker, asked).await
}

pub(crate) async fn answer_with(
    accounts: &Accounts,
    reach: Reach<'_>,
    asker: Asker,
    asked: AccountsAsk,
) -> Result<AccountsAnswer, Refusal> {
    let gateway = &accounts.gateway;
    let owner = match asker {
        Asker::Operator => None,
        Asker::Member(account) => Some(account),
    };
    match asked {
        AccountsAsk::List { after, limit } => Ok(listed(accounts, owner, after, limit)),
        AccountsAsk::Held { after, limit } => Ok(held(accounts, asker, after, limit)),
        AccountsAsk::Recipient => Ok(recipient(accounts, asker)),
        AccountsAsk::AddKey {
            name,
            service,
            base,
            header,
            key,
            headers,
        } => {
            let value = text(opened(accounts, asker, &key)?, "the key")?;
            based(&base)?;
            accounts.may_serve(asker, &service, &base)?;
            accounts.may_reach(asker, &[&base])?;
            let account = Account {
                name: name.clone(),
                service,
                base,
                auth: Auth::Key { header, value },
                headers,
                owner,
                needs_login: false,
            };
            gateway.add(account).map_err(refused)?;
            (accounts.changed)();
            Ok(AccountsAnswer::Added { name })
        }
        AccountsAsk::BeginLogin { facts } => {
            let facts: LoginFacts = serde_json::from_str(&facts)
                .map_err(|error| invalid(format!("the login facts do not read: {error}")))?;
            based(&facts.base)?;
            accounts.may_serve(asker, &facts.service, &facts.base)?;
            accounts.may_reach(asker, &[&facts.base, &facts.token_url])?;
            accounts.begin(facts, owner, reach.client).await
        }
        AccountsAsk::FinishLogin { login, pasted } => {
            let pasted = text(opened(accounts, asker, &pasted)?, "the pasted code")?;
            let name = accounts
                .finish(&login, &pasted, owner, reach.client)
                .await?;
            Ok(AccountsAnswer::Added { name })
        }
        AccountsAsk::Caught { login } => {
            let name = accounts.caught(&login, owner).await?;
            Ok(AccountsAnswer::Added { name })
        }
        AccountsAsk::LocalTools { .. } => Err(invalid(
            "a node serves local tools once it is founded, and sets them itself".to_owned(),
        )),
        AccountsAsk::Remove { name } => {
            accounts.may_remove(asker, &name)?;
            gateway.remove(&name).map_err(refused)?;
            (accounts.changed)();
            Ok(AccountsAnswer::Removed { name })
        }
        AccountsAsk::MembersAdd { add } => {
            if let Asker::Member(_) = asker {
                let sentence = "only the node's operator lets members add model accounts";
                return Err(Refusal::new(reason::UNAUTHORIZED, sentence));
            }
            gateway.set_members_add(add).map_err(refused)?;
            Ok(AccountsAnswer::MembersAdd { add })
        }
    }
}

fn page_of(
    accounts: &Accounts,
    owner: Option<u64>,
    after: Option<String>,
    limit: Option<u32>,
) -> (Vec<Listed>, Option<String>) {
    let limit = limit.map_or(PAGE, |limit| limit as usize);
    let mut held = accounts.gateway.list();
    held.sort_by(|one, other| one.name.cmp(&other.name));
    let past = |account: &Listed| after.as_ref().is_none_or(|after| account.name > *after);
    let seen = |account: &Listed| owner.is_none() || account.owner == owner;
    let mut page: Vec<Listed> = held
        .into_iter()
        .filter(past)
        .filter(seen)
        .take(limit.saturating_add(1))
        .collect();
    let more = page.len() > limit;
    page.truncate(limit);
    let next = match more {
        true => page.last().map(|account| account.name.clone()),
        false => None,
    };
    (page, next)
}

fn listed(
    accounts: &Accounts,
    owner: Option<u64>,
    after: Option<String>,
    limit: Option<u32>,
) -> AccountsAnswer {
    let (page, next) = page_of(accounts, owner, after, limit);
    let page = page.into_iter().map(|account| ListedAccount {
        name: account.name,
        service: account.service,
        base: account.base,
        kind: account.kind,
    });
    AccountsAnswer::Accounts {
        accounts: page.collect(),
        next,
    }
}

fn held(
    accounts: &Accounts,
    asker: Asker,
    after: Option<String>,
    limit: Option<u32>,
) -> AccountsAnswer {
    let owner = match asker {
        Asker::Operator => None,
        Asker::Member(account) => Some(account),
    };
    let (page, next) = page_of(accounts, owner, after, limit);
    let page = page.into_iter().map(|account| HeldAccount {
        name: account.name,
        service: account.service,
        base: account.base,
        kind: account.kind,
        owner: account.owner,
        needs_login: account.needs_login,
    });
    AccountsAnswer::Held {
        accounts: page.collect(),
        next,
        asker,
        members_add: accounts.members_add(),
    }
}

fn recipient(accounts: &Accounts, asker: Asker) -> AccountsAnswer {
    let pending = Pending::from_seed(rand::random());
    let recipient = pending.recipient();
    accounts.waiting().insert(asker, pending);
    AccountsAnswer::Recipient { recipient }
}

fn based(base: &str) -> Result<(), Refusal> {
    let parsed = Url::parse(base);
    parsed
        .map(drop)
        .map_err(|error| invalid(format!("the base {base} is not a URL: {error}")))
}

fn opened(accounts: &Accounts, asker: Asker, sealed: &Sealed) -> Result<Vec<u8>, Refusal> {
    let mut waiting = accounts.waiting();
    let theirs = waiting
        .get(&asker)
        .is_some_and(|pending| pending.recipient() == sealed.to);
    let pending = theirs.then(|| waiting.remove(&asker)).flatten();
    drop(waiting);
    let Some(pending) = pending else {
        let unknown = "the secret is sealed to no recipient this node is waiting on";
        return Err(invalid(unknown.to_owned()));
    };
    let opened = pending.accept(&sealed.file);
    opened.map_err(|refused| invalid(format!("the sealed secret does not open: {refused}")))
}

fn text(bytes: Vec<u8>, what: &str) -> Result<String, Refusal> {
    String::from_utf8(bytes).map_err(|_| invalid(format!("{what} is not text")))
}

fn invalid(sentence: String) -> Refusal {
    Refusal::new(reason::INVALID_INPUT, sentence)
}

fn refused(refused: Refused) -> Refusal {
    let reason = match &refused {
        Refused::Unread(_) => reason::CORRUPT,
        Refused::Unwritten(_) => reason::WRONG_STATE,
        Refused::Unknown(_) | Refused::NoLogin(_) => reason::NOT_FOUND,
        Refused::Held(_) => reason::ALREADY_EXISTS,
        Refused::Mismatched(_) => reason::INVALID_INPUT,
        Refused::Grant(_) | Refused::Lapsed(_) => reason::UNAUTHORIZED,
    };
    Refusal::new(reason, refused.to_string())
}

#[cfg(test)]
mod tests;

pub struct SetupAccounts {
    accounts: Accounts,
    client: reqwest::Client,
}

impl SetupAccounts {
    pub fn of(workspace: &node_home::Workspace) -> Result<SetupAccounts, String> {
        Ok(SetupAccounts {
            accounts: Accounts::of(workspace)?,
            client: reqwest::Client::new(),
        })
    }

    pub fn answer(
        &self,
        asked: AccountsAsk,
    ) -> futures::future::BoxFuture<'static, Result<AccountsAnswer, Refusal>> {
        let accounts = self.accounts.clone();
        let client = self.client.clone();
        Box::pin(async move {
            let reach = Reach { client: &client };
            answer_with(&accounts, reach, Asker::Operator, asked).await
        })
    }

    pub async fn stop(&self) {
        self.accounts.stop().await;
    }
}
