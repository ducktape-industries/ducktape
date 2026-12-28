//! A halo run until its runner stops it, and how it ended, kept in its workspace's hold: the node
//! API on its HTTP port, in a process of its own (`key <hex>`, then `http <url>`, on stdout) or in a
//! host's process; or `halo coordinate`, a coordinator on its UDP port alone.
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::Path;
use std::sync::Arc;

use commonware_cryptography::Signer as _;
use commonware_runtime::Runner as _;
use commonware_runtime::tokio::{Config, Runner};
use futures::channel::oneshot;
use futures::future::BoxFuture;
use node_home::adopted::{self, Role, Stayed, moves};
use node_home::{End, HaloNode, Hold, Holder, Keeping, Logs, On as _, Settings, Workspace};

use crate::HaloStands;
use crate::reach::{Source, Vouch};

mod words;

pub use words::{Lent, words};

#[derive(Clone, Debug, Default)]
pub struct Bootstrap {
    pub peers: Option<Vec<String>>,
    pub chain_id: Option<String>,
    pub owner: Option<u64>,
    pub join: Option<String>,
}

impl Bootstrap {
    pub fn over(&self, kept: Option<HaloNode>) -> Result<HaloNode, String> {
        let chain_id = self
            .chain_id
            .clone()
            .or(kept.as_ref().map(|kept| kept.chain_id.clone()));
        let Some(chain_id) = chain_id else {
            return Err(
                "no chain id: give --chain-id or write chain_id in halo-node.toml".to_owned(),
            );
        };
        let owner = self.owner.or(kept.as_ref().map(|kept| kept.owner));
        let Some(owner) = owner else {
            return Err("no owner: give --owner or write owner in halo-node.toml".to_owned());
        };
        let accepts = kept.as_ref().and_then(|kept| kept.accepts.clone());
        let opens = kept
            .as_ref()
            .map(|kept| kept.opens.clone())
            .unwrap_or_default();
        let run_cpus = kept.as_ref().and_then(|kept| kept.run_cpus.clone());
        let light = kept.as_ref().and_then(|kept| kept.light.clone());
        let invited = kept.as_ref().filter(|kept| kept.owner == owner);
        let invited = invited.and_then(|kept| kept.invited.clone());
        let peers = self
            .peers
            .clone()
            .or(kept.map(|kept| kept.peers))
            .unwrap_or_default();
        Ok(HaloNode {
            chain_id,
            peers,
            owner,
            accepts,
            opens,
            run_cpus,
            light,
            invited,
        })
    }
}

/// How a halo process ended short of a signal.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// Its QUIC endpoint stopped taking links, so whatever runs it starts it afresh.
    EndpointLost,
    /// Its owner asked on the network, at this height, that it starts again: the program that runs it in its own
    /// process does, and names the height to that run (`RunBy::Host::asked_at`).
    AskedAgain { at: u64 },
    /// It could not start, or stopped on an error, said in a sentence.
    Failed(String),
}

impl std::fmt::Display for Ended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Ended::EndpointLost => write!(f, "{}", crate::Error::EndpointLost),
            Ended::AskedAgain { at } => write!(f, "{}", crate::Error::AskedAgain { at: *at }),
            Ended::Failed(said) => write!(f, "{said}"),
        }
    }
}

impl From<String> for Ended {
    fn from(said: String) -> Ended {
        Ended::Failed(said)
    }
}

impl From<crate::Error> for Ended {
    fn from(error: crate::Error) -> Ended {
        match error {
            crate::Error::EndpointLost => Ended::EndpointLost,
            crate::Error::AskedAgain { at } => Ended::AskedAgain { at },
            other => Ended::Failed(other.to_string()),
        }
    }
}

/// Whom a halo run answers to: what stops it, joining included, who hears that it serves, and whose
/// log takes its lines.
pub enum RunBy {
    /// A process of its own: SIGTERM or SIGINT stops it, it says `key <hex>` and `http <url>` on
    /// stdout, and it installs the log it writes to stderr.
    Process,
    /// A program that runs it in its own process: its log takes the halo's lines.
    Host {
        /// Stops the run, a join through `Bootstrap::join` included, once it is sent or its sender
        /// is gone.
        stop: oneshot::Receiver<()>,
        /// Has the owner's account vouch for the halo's key to the member it joins through, so that
        /// member lets it in before any account holds that key.
        vouch: Vouch,
        /// Hears the halo's node key (hex) and the address it serves, once it serves.
        serving: Box<dyn FnOnce(String, String) + Send>,
        /// Hears, once it serves, each time the halo reaches its network or is away from it.
        reach: crate::Reaching,
        /// The height the run before this one ended at as `Ended::AskedAgain`, if it ended so.
        asked_at: Option<u64>,
    },
}

enum Joining {
    Joined,
    Stopped,
}

enum Held<'a> {
    Run(&'a Hold),
    Join,
}

impl RunBy {
    fn joining(
        &mut self,
        workspace: &Workspace,
        bootstrap: &Bootstrap,
        hold: &Hold,
    ) -> Result<Joining, Ended> {
        let (stop, vouch) = match self {
            RunBy::Process => (None, None),
            RunBy::Host { stop, vouch, .. } => (Some(stop), Some(&*vouch)),
        };
        joining(workspace, bootstrap, Held::Run(hold), stop, vouch)
    }

    fn off_the_run_cpus(&self, service: &crate::Service) -> Result<(), Ended> {
        match (self, &service.run_cpus) {
            (RunBy::Process, Some(runs)) => {
                crate::cpus::leave_to(runs).map_err(|error| Ended::Failed(said(error)))
            }
            (RunBy::Process, None) | (RunBy::Host { .. }, _) => Ok(()),
        }
    }

    fn asked_at(&self) -> Option<u64> {
        match self {
            RunBy::Process => adopted::asked_at(),
            RunBy::Host { asked_at, .. } => *asked_at,
        }
    }

    fn reach(&self) -> crate::Reaching {
        match self {
            RunBy::Process => Arc::new(|_| {}),
            RunBy::Host { reach, .. } => reach.clone(),
        }
    }

    fn started(
        self,
        log: &str,
        key: String,
        http: String,
    ) -> Result<BoxFuture<'static, ()>, Ended> {
        match self {
            RunBy::Process => {
                Logs::install(Some(log))?;
                let signalled = node_home::signalled().map_err(said)?;
                println!("key {key}");
                println!("http {http}");
                Ok(Box::pin(signalled))
            }
            RunBy::Host { stop, serving, .. } => {
                serving(key, http);
                Ok(Box::pin(async move {
                    let _ = stop.await;
                }))
            }
        }
    }
}

pub fn joined(workspace: &Workspace, node: String, owner: Option<u64>) -> Result<(), String> {
    let bootstrap = Bootstrap {
        join: Some(node),
        owner,
        ..Bootstrap::default()
    };
    joining(workspace, &bootstrap, Held::Join, None, None)
        .map(drop)
        .map_err(|ended| ended.to_string())
}

fn joining(
    workspace: &Workspace,
    bootstrap: &Bootstrap,
    held: Held,
    stop: Option<&mut oneshot::Receiver<()>>,
    vouch: Option<&Vouch>,
) -> Result<Joining, Ended> {
    let Some(node) = bootstrap.join.clone() else {
        return Ok(Joining::Joined);
    };
    let hosted = stop.is_some();
    let comes_back = !hosted && workspace.unlisted().is_some();
    let stays = !comes_back && workspace.halo_node().map_err(said)?.is_some();
    if stays {
        return Ok(Joining::Joined);
    }
    let sources = Source::handed(&node).map_err(said)?;
    if let [Source::Address(at)] = sources.as_slice() {
        let is_http = at.starts_with("http://") || at.starts_with("https://");
        if !is_http {
            return Err(Ended::Failed(format!(
                "{at:?} is neither an invite nor a node's http address"
            )));
        }
    }
    let owner = bootstrap.owner;
    let taken;
    let hold = match held {
        Held::Run(hold) => hold,
        Held::Join => {
            taken = workspace.hold(Holder::Join).map_err(said)?;
            &taken
        }
    };
    if comes_back {
        left(workspace)?;
    }
    let workspace = workspace.clone();
    let runtime = Config::new().with_storage_directory(workspace.runtime_dir());
    Runner::new(runtime).start(|mut context| async move {
        let key = workspace.identity_or_create(&mut context).map_err(said)?;
        let joining = crate::join::joined_through_any(
            &context, &workspace, &key, &sources, owner, hold, vouch,
        );
        let joined = match stop {
            None => joining.await,
            Some(stop) => tokio::select! {
                joined = joining => joined,
                _ = stop => return Ok(Joining::Stopped),
            },
        };
        joined
            .map(|_| Joining::Joined)
            .map_err(|error| Ended::Failed(said(error)))
    })
}

pub fn left(workspace: &Workspace) -> Result<(), String> {
    let book = crate::mesh::book::FILE;
    workspace.leave_as_halo_node(&[book]).map_err(said)
}

/// How a halo that the service manager just started stands once it stands somewhere.
#[derive(Debug, PartialEq, Eq)]
pub enum Settled {
    /// The network lists it.
    Listed(HaloStands),
    /// The network does not list it, by an invite it did not take or by taking it off its list, now
    /// or before, and why: it runs again only once it joins anew.
    Unlisted(String),
    /// It ended first, and what it said.
    Ended(String),
}

pub fn settled(
    workspace: &Workspace,
    base: String,
    halo: &Workspace,
    pid: u32,
) -> Result<Settled, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(said)?;
    let (tell, mut gone) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = tell.send(node_home::service::exited(pid));
    });
    let listed = runtime.block_on(async {
        let listed = async {
            let node = node_client::Client::new(base);
            node.listed().await.map_err(said)?;
            let at = halo.http().map_err(said)?;
            let halo = node_client::Client::new(format!("http://{at}"));
            halo.halo_stands().await.map_err(said)
        };
        let told = tokio::select! {
            listed = listed => listed,
            _ = &mut gone => return Err(ENDED.to_owned()),
        };
        let ends_itself = told.as_ref().is_err_and(|why| why.contains(crate::GONE));
        if ends_itself {
            let _ = gone.await;
        }
        told
    });
    match listed {
        Ok(stands) => Ok(Settled::Listed(stands)),
        Err(why) => ended(workspace, why),
    }
}

pub fn ended(workspace: &Workspace, else_why: String) -> Result<Settled, String> {
    if let Some(why) = workspace.unlisted() {
        return Ok(Settled::Unlisted(why));
    }
    let (Keeping::Free(record) | Keeping::Kept(record)) = workspace.keeping().map_err(said)?;
    let kept = match record.and_then(|record| record.end) {
        Some(End::Failed { said } | End::Lost { said }) => Some(said),
        _ => None,
    };
    Ok(Settled::Ended(kept.unwrap_or(else_why)))
}

pub const ENDED: &str = "it stopped before the network listed it";

fn said(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn named<T>(flag: &str, at: SocketAddr, bound: std::io::Result<T>) -> Result<T, String> {
    bound.on(format!("{flag} {at}")).map_err(said)
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    workspace: &Workspace,
    page: Option<&Path>,
    flags: &Settings,
    bootstrap: &Bootstrap,
    http: Option<TcpListener>,
    relay: Option<SocketAddr>,
    desktop: Option<Arc<dyn crate::Desktop>>,
    mut runner: RunBy,
    hold: &Hold,
) -> Result<(), Ended> {
    let is_a_process = matches!(runner, RunBy::Process);
    if is_a_process {
        moves::began(workspace.dir(), Role::Halo).map_err(said)?;
    }
    let joined = runner.joining(workspace, bootstrap, hold);
    let unlisted = workspace.unlisted().filter(|_| is_a_process);
    let ran = match (joined, unlisted) {
        (Ok(Joining::Joined), Some(why)) => {
            eprintln!("halo: {why}");
            Ok(())
        }
        (Ok(Joining::Joined), None) => served(
            workspace, page, flags, bootstrap, http, relay, desktop, runner, hold,
        ),
        (Ok(Joining::Stopped), _) => Ok(()),
        (Err(ended), _) => Err(ended),
    };
    if is_a_process {
        let dir = workspace.dir();
        let kept = match &ran {
            Ok(()) => moves::stops(dir, Role::Halo),
            Err(ended) => moves::fails(dir, Role::Halo, &ended.to_string()),
        };
        kept.map_err(said)?;
    }
    hold.ended(end_of(&ran)).map_err(said)?;
    ran
}

#[allow(clippy::too_many_arguments)]
fn served(
    workspace: &Workspace,
    page: Option<&Path>,
    flags: &Settings,
    bootstrap: &Bootstrap,
    http: Option<TcpListener>,
    relay: Option<SocketAddr>,
    desktop: Option<Arc<dyn crate::Desktop>>,
    runner: RunBy,
    hold: &Hold,
) -> Result<(), Ended> {
    let joined = bootstrap.over(workspace.halo_node().map_err(said)?)?;
    let mut service = crate::Service::try_from(joined)?;
    runner.off_the_run_cpus(&service)?;
    let (at, halo) = node_home::settle_sockets(workspace, flags).map_err(said)?;
    let http = match http {
        Some(http) => http,
        None => named("--http", at.at(), at.tcp())?,
    };
    let udp = named("--halo", halo.at(), halo.udp())?;
    let relay = relay.map(|at| named("--relay", at, TcpListener::bind(at)));
    let relay = relay.transpose()?;
    let bound = (
        http.local_addr().map_err(said)?,
        udp.local_addr().map_err(said)?,
    );
    workspace.write_http(bound.0).map_err(said)?;
    let address = format!("http://{}", bound.0);
    let settings = workspace.settings().map_err(said)?;
    let log = flags.log.clone().or(settings.log.clone());
    let log = log.unwrap_or_else(|| node_home::DEFAULT_LOG.to_string());
    let pairing = node_home::Pairing::settled(workspace, flags).map_err(said)?;
    let workspace = workspace.clone();
    let runtime = Config::new().with_storage_directory(workspace.runtime_dir());
    Runner::new(runtime).start(|context| async move {
        let key = workspace.identity().map_err(said)?;
        let is_a_process = matches!(runner, RunBy::Process);
        service.moves = is_a_process;
        service.asked_at = runner.asked_at();
        let kept = http.try_clone().map_err(said)?;
        let home = workspace.clone();
        let reach = runner.reach();
        let stopped = runner.started(&log, abi::hex(key.public_key().as_ref()), address)?;
        at.missed("http", bound.0);
        halo.missed("halo", bound.1);
        for setting in &settings.unread {
            tracing::warn!(target: "ducktape::halo", event = "setting_unread", setting, "node.toml names a setting this build does not have");
        }
        let web = node_home::Web::start(&workspace, page, pairing);
        hold.serving().map_err(said)?;
        let running = crate::serve(
            &context,
            workspace,
            service,
            http,
            relay,
            udp,
            tokio::sync::watch::Sender::new(crate::Registration::Unasked),
            hold,
            desktop,
            web,
            reach,
            crate::Doors::default(),
            stopped,
        );
        let stayed = match running.await {
            Err(crate::Error::Unlisted(why)) => {
                tracing::warn!(target: "ducktape::halo", event = "halo_ends_unlisted", "{why}");
                return home.mark_unlisted(&why).map_err(|error| Ended::Failed(said(error)));
            }
            Err(crate::Error::Outdated) => {
                adopted::become_in_place(&home, Role::Halo, &kept, hold, node_home::was_asked)
            }
            Err(crate::Error::AskedAgain { at }) if is_a_process => {
                if let Err(error) = moves::stops(home.dir(), Role::Halo) {
                    tracing::error!(target: "ducktape::halo", event = "core_unmarked", %error, "the workspace does not keep how this core ended");
                }
                adopted::start_again_in_place(at, &kept, hold, node_home::was_asked)
            }
            ran => return ran.map_err(Ended::from),
        };
        match stayed {
            Stayed::Asked => Ok(()),
            Stayed::Failed(why) => Err(Ended::Failed(why)),
        }
    })
}

pub fn end_of(ran: &Result<(), Ended>) -> End {
    match ran {
        Ok(()) => End::Asked,
        Err(ended @ (Ended::EndpointLost | Ended::AskedAgain { .. })) => End::Lost {
            said: ended.to_string(),
        },
        Err(Ended::Failed(said)) => End::Failed { said: said.clone() },
    }
}

pub fn coordinate(workspace: &Workspace, flags: &Settings, hold: &Hold) -> Result<(), Ended> {
    let ran = coordinated(workspace, flags, hold);
    hold.ended(end_of(&ran)).map_err(said)?;
    ran
}

fn coordinated(workspace: &Workspace, flags: &Settings, hold: &Hold) -> Result<(), Ended> {
    let (_, halo) = node_home::settle_sockets(workspace, flags).map_err(said)?;
    let halo = halo.at();
    let udp = named("--halo", halo, UdpSocket::bind(halo))?;
    let log = flags
        .log
        .clone()
        .or(workspace.settings().map_err(said)?.log);
    let log = log.unwrap_or_else(|| node_home::DEFAULT_LOG.to_string());
    let workspace = workspace.clone();
    let runtime = Config::new().with_storage_directory(workspace.runtime_dir());
    Runner::new(runtime).start(|mut context| async move {
        Logs::install(Some(&log))?;
        let signalled = node_home::signalled().map_err(said)?;
        let key = workspace.identity_or_create(&mut context).map_err(said)?;
        let coordinator =
            halo::Coordinator::start(&context, key.clone(), udp.into()).map_err(said)?;
        println!("key {}", abi::hex(key.public_key().as_ref()));
        println!("halo {}", coordinator.udp().map_err(said)?);
        hold.serving().map_err(said)?;
        tokio::select! {
            () = coordinator.endpoint_lost() => Err(Ended::EndpointLost),
            () = signalled => Ok(()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{End, Ended, RunBy, end_of};

    fn unasked() -> crate::Vouch {
        std::sync::Arc::new(|_, _| panic!("nothing asked for the account's word"))
    }

    #[test]
    fn a_hosted_run_tells_its_host_it_serves_and_stops_once_the_host_lets_it_go() {
        let (stop, stopping) = futures::channel::oneshot::channel::<()>();
        let (heard, hearing) = std::sync::mpsc::channel();
        let serving = Box::new(move |key, http| {
            let _ = heard.send((key, http));
        });
        let runner = RunBy::Host {
            stop: stopping,
            vouch: unasked(),
            serving,
            reach: std::sync::Arc::new(|_| {}),
            asked_at: Some(91),
        };
        assert_eq!(runner.asked_at(), Some(91));
        let key = "0c6f".to_owned();
        let http = "http://127.0.0.1:1".to_owned();
        let mut stopped = runner.started("info", key.clone(), http.clone()).unwrap();
        assert_eq!(hearing.try_recv(), Ok((key, http)));
        let mut asking = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(stopped.as_mut().poll(&mut asking).is_pending());
        drop(stop);
        assert!(stopped.as_mut().poll(&mut asking).is_ready());
    }

    #[test]
    fn a_hosted_run_stopped_while_its_node_never_answers_the_join_ends_as_asked() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = node_home::Workspace::at(dir.path());
        let hold = workspace.hold(node_home::Holder::Run).unwrap();
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let bootstrap = super::Bootstrap {
            owner: Some(21),
            join: Some(format!("http://{}", silent.local_addr().unwrap())),
            ..super::Bootstrap::default()
        };
        let (stop, stopping) = futures::channel::oneshot::channel::<()>();
        let mut runner = RunBy::Host {
            stop: stopping,
            vouch: unasked(),
            serving: Box::new(|_, _| panic!("a stopped join serves nothing")),
            reach: std::sync::Arc::new(|_| panic!("a stopped join reaches nothing")),
            asked_at: None,
        };
        stop.send(()).unwrap();
        let joining = runner.joining(&workspace, &bootstrap, &hold);
        assert!(matches!(joining, Ok(super::Joining::Stopped)));
        assert!(workspace.halo_node().unwrap().is_none());
    }

    #[test]
    fn a_workspace_the_network_took_off_runs_nothing_until_a_join_there_under_a_new_key_is_made() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = node_home::Workspace::at(dir.path());
        workspace.mark_unlisted(crate::GONE).unwrap();
        let settings = node_home::Settings::default();
        let run = |bootstrap: &super::Bootstrap| {
            let hold = workspace.hold(node_home::Holder::Run).unwrap();
            let process = RunBy::Process;
            super::run(
                &workspace, None, &settings, bootstrap, None, None, None, process, &hold,
            )
        };
        assert_eq!(run(&super::Bootstrap::default()), Ok(()));
        let ended = super::ended(&workspace, "gone".to_owned());
        assert_eq!(ended, Ok(super::Settled::Unlisted(crate::GONE.to_owned())));
        for left in ["identity.key", "halo-node.toml"] {
            std::fs::write(dir.path().join(left), b"old").unwrap();
        }
        let none_there = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = none_there.local_addr().unwrap();
        drop(none_there);
        let anew = super::Bootstrap {
            owner: Some(21),
            join: Some(format!("http://{address}")),
            ..super::Bootstrap::default()
        };
        assert!(matches!(run(&anew), Err(Ended::Failed(_))));
        assert!(workspace.halo_node().unwrap().is_none());
        assert!(workspace.identity().is_ok(), "a new key is minted");
        assert_eq!(run(&super::Bootstrap::default()), Ok(()));
        assert_eq!(workspace.unlisted().as_deref(), Some(crate::GONE));
    }

    #[test]
    fn a_text_that_is_neither_an_invite_nor_an_address_is_refused_in_words() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = node_home::Workspace::at(dir.path());
        let refused = super::joined(&workspace, "home".to_owned(), Some(21)).unwrap_err();
        assert!(refused.contains("neither an invite nor"), "{refused}");
        assert!(!dir.path().join("identity.key").exists());
    }

    #[test]
    fn a_run_keeps_how_it_ended_as_its_holds_end() {
        assert_eq!(end_of(&Ok(())), End::Asked);
        let lost = End::Lost {
            said: Ended::EndpointLost.to_string(),
        };
        assert_eq!(end_of(&Err(Ended::EndpointLost)), lost);
        let asked = Ended::from(crate::Error::AskedAgain { at: 91 });
        assert_eq!(asked, Ended::AskedAgain { at: 91 });
        let again = end_of(&Err(asked));
        assert!(
            matches!(again, End::Lost { .. }),
            "its host starts it again"
        );
        let failed = end_of(&Err(Ended::Failed("no owner".to_owned())));
        assert_eq!(
            failed,
            End::Failed {
                said: "no owner".to_owned()
            }
        );
    }

    #[test]
    fn a_lost_endpoint_ends_apart_from_every_other_error() {
        assert_eq!(Ended::from(crate::Error::EndpointLost), Ended::EndpointLost);
        let stopped = Ended::from(crate::Error::Stopped);
        assert_eq!(stopped, Ended::Failed("the node stopped".to_owned()));
        let refused = Ended::from("no owner".to_owned());
        assert_eq!(refused, Ended::Failed("no owner".to_owned()));
        assert_eq!(
            Ended::EndpointLost.to_string(),
            "the halo's QUIC endpoint stopped taking links"
        );
    }
}
