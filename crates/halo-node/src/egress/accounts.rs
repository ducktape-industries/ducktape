//! The model accounts this node serves, as its operator asks: listed without their secrets, a key
//! added, a browser login begun and finished by a pasted code or by the browser coming back to the
//! loopback address the node listens on for it, an account removed. Each secret arrives as an age
//! file sealed to a one-time recipient the node handed out for it (`delivery`).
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
use crate::egress::gateway::{Tokens, now_ms};
use node_client::wire::{AccountsAnswer, AccountsAsk, ListedAccount, Sealed};

const PAGE: usize = 20;
const CAME_BACK: &str = "<!doctype html><meta charset=utf-8><title>Signed in</title><p>Signed in. You can close this tab and go back to ducktape.</p>";
const TURNED_AWAY: &str = "<!doctype html><meta charset=utf-8><title>Not signed in</title><p>The sign-in did not finish. Go back to ducktape and try again.</p>";

type Outcome = Option<Result<String, Refusal>>;

#[derive(Clone)]
pub(crate) struct Accounts {
    gateway: Arc<Gateway>,
    waiting: Arc<Mutex<Option<Pending>>>,
    logins: Arc<Mutex<Logins>>,
    changed: Arc<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
struct Logins {
    ended: HashMap<String, watch::Sender<Outcome>>,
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

    fn waiting(&self) -> MutexGuard<'_, Option<Pending>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn begin(
        &self,
        mut facts: LoginFacts,
        client: &reqwest::Client,
    ) -> Result<AccountsAnswer, Refusal> {
        let mut listening = None;
        if let Some(mut redirect) = loopback(&facts.redirect_uri) {
            let port = redirect.port().unwrap_or(80);
            self.release(port).await;
            if let Ok(bound) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
                let at = bound.local_addr().map(|address| address.port());
                if let Ok(at) = at {
                    redirect.set_port(Some(at)).ok();
                    facts.redirect_uri = redirect.to_string();
                    listening = Some((bound, at, redirect.path().to_owned()));
                }
            }
        }
        let begun = self.gateway.begin_login(facts).map_err(refused)?;
        let (ended, _) = watch::channel(None);
        self.lock().ended.insert(begun.login.clone(), ended);
        if let Some((bound, port, path)) = listening {
            self.catch(bound, port, path, begun.login.clone(), client.clone());
        }
        Ok(AccountsAnswer::Begun {
            login: begun.login,
            url: begun.url,
        })
    }

    async fn release(&self, port: u16) {
        let held = self.lock().catching.remove(&port);
        let Some(held) = held else {
            return;
        };
        let replaced = Refusal::new(reason::WRONG_STATE, "another sign-in took this one's place");
        self.ended(&held.login, Err(replaced));
        held.stop.send(()).ok();
        held.served.await.ok();
    }

    fn catch(
        &self,
        bound: TcpListener,
        port: u16,
        path: String,
        login: String,
        client: reqwest::Client,
    ) {
        let (stop, stopping) = oneshot::channel::<()>();
        let catcher = Arc::new(Catcher {
            accounts: self.clone(),
            login: login.clone(),
            client,
        });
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
        client: &reqwest::Client,
    ) -> Result<String, Refusal> {
        let tokens = Tokens(client);
        let finishing = self.gateway.finish_login(login, pasted, &tokens, now_ms());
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
        if let Some(ended) = logins.ended.get(login) {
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

    async fn caught(&self, login: &str) -> Result<String, Refusal> {
        let waiting = self.lock().ended.get(login).map(watch::Sender::subscribe);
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
        .finish(&catcher.login, &pasted, &catcher.client)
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
    asked: AccountsAsk,
) -> Result<AccountsAnswer, Refusal> {
    let serving = station.current();
    let reach = Reach {
        client: serving.clients.services(),
    };
    answer_with(&station.accounts(), reach, asked).await
}

pub(crate) async fn answer_with(
    accounts: &Accounts,
    reach: Reach<'_>,
    asked: AccountsAsk,
) -> Result<AccountsAnswer, Refusal> {
    let gateway = &accounts.gateway;
    match asked {
        AccountsAsk::List { after, limit } => Ok(listed(accounts, after, limit)),
        AccountsAsk::Recipient => Ok(recipient(accounts)),
        AccountsAsk::AddKey {
            name,
            service,
            base,
            header,
            key,
            headers,
        } => {
            let value = text(opened(accounts, &key)?, "the key")?;
            based(&base)?;
            let account = Account {
                name: name.clone(),
                service,
                base,
                auth: Auth::Key { header, value },
                headers,
            };
            gateway.add(account).map_err(refused)?;
            (accounts.changed)();
            Ok(AccountsAnswer::Added { name })
        }
        AccountsAsk::BeginLogin { facts } => {
            let facts: LoginFacts = serde_json::from_str(&facts)
                .map_err(|error| invalid(format!("the login facts do not read: {error}")))?;
            based(&facts.base)?;
            accounts.begin(facts, reach.client).await
        }
        AccountsAsk::FinishLogin { login, pasted } => {
            let pasted = text(opened(accounts, &pasted)?, "the pasted code")?;
            let name = accounts.finish(&login, &pasted, reach.client).await?;
            Ok(AccountsAnswer::Added { name })
        }
        AccountsAsk::Caught { login } => {
            let name = accounts.caught(&login).await?;
            Ok(AccountsAnswer::Added { name })
        }
        AccountsAsk::LocalTools { .. } => Err(invalid(
            "a node serves local tools once it is founded, and sets them itself".to_owned(),
        )),
        AccountsAsk::Remove { name } => {
            gateway.remove(&name).map_err(refused)?;
            (accounts.changed)();
            Ok(AccountsAnswer::Removed { name })
        }
    }
}

fn listed(accounts: &Accounts, after: Option<String>, limit: Option<u32>) -> AccountsAnswer {
    let limit = limit.map_or(PAGE, |limit| limit as usize);
    let mut held = accounts.gateway.list();
    held.sort_by(|one, other| one.name.cmp(&other.name));
    let past = |account: &Listed| after.as_ref().is_none_or(|after| account.name > *after);
    let mut page: Vec<ListedAccount> = held
        .into_iter()
        .filter(past)
        .take(limit.saturating_add(1))
        .map(|account| ListedAccount {
            name: account.name,
            service: account.service,
            base: account.base,
            kind: account.kind,
        })
        .collect();
    let more = page.len() > limit;
    page.truncate(limit);
    let next = match more {
        true => page.last().map(|account| account.name.clone()),
        false => None,
    };
    AccountsAnswer::Accounts {
        accounts: page,
        next,
    }
}

fn recipient(accounts: &Accounts) -> AccountsAnswer {
    let pending = Pending::from_seed(rand::random());
    let recipient = pending.recipient();
    *accounts.waiting() = Some(pending);
    AccountsAnswer::Recipient { recipient }
}

fn based(base: &str) -> Result<(), Refusal> {
    let parsed = Url::parse(base);
    parsed
        .map(drop)
        .map_err(|error| invalid(format!("the base {base} is not a URL: {error}")))
}

fn opened(accounts: &Accounts, sealed: &Sealed) -> Result<Vec<u8>, Refusal> {
    let pending = accounts
        .waiting()
        .take_if(|pending| pending.recipient() == sealed.to);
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
        Refused::Grant(_) => reason::UNAUTHORIZED,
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
        Box::pin(async move { answer_with(&accounts, Reach { client: &client }, asked).await })
    }

    pub async fn stop(&self) {
        self.accounts.stop().await;
    }
}
