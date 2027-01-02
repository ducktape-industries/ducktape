//! A halo run until its runner stops it, and how it ended, kept in its workspace's hold: the node
//! API on its HTTP port, in a process of its own (`key <hex>`, then `http <url>`, on stdout) or in a
//! host's process; or `halo coordinate`, a coordinator and introducer on its UDP port alone.
use std::cell::Cell;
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

use crate::introducing;
use crate::join::By;
use crate::reach::{Holds, Source, Vouch};
use crate::renewing::{Daily, Here, Renewing};
use crate::{HaloStands, Taken};

mod words;

use words::asks;
pub use words::{ByHand, KeptBy, Lent, press_allow, words};

#[derive(Clone, Debug, Default)]
pub struct Bootstrap {
    pub peers: Option<Vec<String>>,
    pub chain_id: Option<String>,
    pub owner: Option<u64>,
    pub join: Option<String>,
    /// The members `join`'s line names beside its text, as `Source::handed` reads them.
    pub through: Vec<String>,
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
    /// Its network does not list it, and why: it runs again only once its person has it join anew.
    Unlisted(String),
    /// It could not start, or stopped on an error, said in a sentence.
    Failed(String),
}

impl std::fmt::Display for Ended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Ended::EndpointLost => write!(f, "{}", crate::Error::EndpointLost),
            Ended::AskedAgain { at } => write!(f, "{}", crate::Error::AskedAgain { at: *at }),
            Ended::Unlisted(said) | Ended::Failed(said) => write!(f, "{said}"),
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
            crate::Error::Unlisted(why) => Ended::Unlisted(why),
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
        its_person_asks: bool,
        /// Stops the run, a join through `Bootstrap::join` included, once it is sent or its sender
        /// is gone.
        stop: oneshot::Receiver<()>,
        /// Has the owner's account vouch for the halo's key to the member it joins through, so that
        /// member lets it in before any account holds that key.
        vouch: Vouch,
        /// Has the owner's account hold the halo's key, where it joins by a link that adds a device
        /// of the owner's.
        holds: Holds,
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
        let (stop, vouch, holds) = match self {
            RunBy::Process => (None, None, None),
            RunBy::Host {
                stop, vouch, holds, ..
            } => (Some(stop), Some(&*vouch), Some(&*holds)),
        };
        let by = By {
            owner: bootstrap.owner,
            vouch,
            holds,
            told: &|_| {},
        };
        joining(workspace, bootstrap, Held::Run(hold), stop, &by)
    }

    fn brings_back(&self, bootstrap: &Bootstrap) -> bool {
        let asked = match self {
            RunBy::Process => true,
            RunBy::Host {
                its_person_asks, ..
            } => *its_person_asks,
        };
        asked && bootstrap.join.is_some()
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

/// Why a join at a terminal ended short.
#[derive(Debug)]
pub struct Unjoined {
    pub why: String,
    /// Whether the network took the key the workspace keeps, by which the same line goes on.
    pub is_taken: bool,
}

/// Joins by `bootstrap` alone, saying at the terminal whom it waits for, and ends once the workspace
/// holds what it joined.
pub fn joined(workspace: &Workspace, bootstrap: &Bootstrap) -> Result<(), Unjoined> {
    let is_taken = Cell::new(false);
    let told = |taken: Taken| {
        is_taken.set(true);
        if taken.waits {
            let computer = node_home::computer_name();
            for line in asks(&taken.network, &computer, &taken.key) {
                println!("{line}");
            }
        }
    };
    let by = By {
        owner: bootstrap.owner,
        vouch: None,
        holds: None,
        told: &told,
    };
    let joined = joining(workspace, bootstrap, Held::Join, None, &by);
    let is_taken = is_taken.get();
    let why = |ended: Ended| match is_taken {
        true => format!("{ended}. Run this line again to go on"),
        false => ended.to_string(),
    };
    joined.map(drop).map_err(|ended| Unjoined {
        why: why(ended),
        is_taken,
    })
}

fn joining(
    workspace: &Workspace,
    bootstrap: &Bootstrap,
    held: Held,
    stop: Option<&mut oneshot::Receiver<()>>,
    by: &By<'_>,
) -> Result<Joining, Ended> {
    let Some(node) = bootstrap.join.clone() else {
        return Ok(Joining::Joined);
    };
    let comes_back = workspace.unlisted().is_some();
    let stays = !comes_back && workspace.halo_node().map_err(said)?.is_some();
    if stays {
        return Ok(Joining::Joined);
    }
    let sources = Source::handed(&node, &bootstrap.through).map_err(said)?;
    if let [Source::Address(at)] = sources.as_slice() {
        let is_http = at.starts_with("http://") || at.starts_with("https://");
        if !is_http {
            return Err(Ended::Failed(format!(
                "{at:?} is neither an invite nor a node's http address"
            )));
        }
    }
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
        let joining =
            crate::join::joined_through_any(&context, &workspace, &key, &sources, hold, by);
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

/// How a halo that was just started stands once it stands somewhere.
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

/// Waits until the network lists the halo that `base` leads to, and answers how it stands: none once `over` answers that
/// it ended for good, as whoever keeps it running knows. One of its runs that ends before, or that becomes another core
/// in its place, cuts the ask, and the run that follows is asked at the same address.
pub fn listed(
    workspace: &Workspace,
    base: &str,
    halo: &Workspace,
    over: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> Result<Option<HaloStands>, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(said)?;
    let (tell, told) = oneshot::channel();
    std::thread::spawn(move || {
        if over().is_ok() {
            let _ = tell.send(());
        }
    });
    runtime.block_on(async {
        let listed = async {
            loop {
                match stands(base, halo).await {
                    Ok(stands) => return Ok(Some(stands)),
                    Err(error) if !error.is_dropped() => return Err(said(error)),
                    Err(_) if workspace.unlisted().is_some() => return Ok(None),
                    Err(_) => {}
                }
            }
        };
        tokio::select! {
            listed = listed => listed,
            Ok(()) = told => Ok(None),
        }
    })
}

async fn stands(base: &str, halo: &Workspace) -> node_client::Result<HaloStands> {
    node_client::Client::new(base).listed().await?;
    let at = halo.http();
    let at = at.map_err(|error| node_client::Error::Setup(said(error)))?;
    let halo = node_client::Client::new(format!("http://{at}"));
    halo.halo_stands().await
}

/// Waits until the halo that `base` leads to stands somewhere, or until `exited` answers that the process that keeps it,
/// or runs it, has ended: a kernel that can't watch a process says nothing of its end.
pub fn settled(
    workspace: &Workspace,
    base: String,
    halo: &Workspace,
    exited: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> Result<Settled, String> {
    match listed(workspace, &base, halo, exited) {
        Ok(Some(stands)) => Ok(Settled::Listed(stands)),
        Ok(None) => ended(workspace, ENDED.to_owned()),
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

const ENDED: &str = "it stopped before the network listed it";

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
    mut runner: RunBy,
    hold: &Hold,
) -> Result<(), Ended> {
    crate::freed::goes_back();
    let is_a_process = matches!(runner, RunBy::Process);
    if is_a_process {
        moves::began(workspace.dir(), Role::Halo).map_err(said)?;
    }
    let stays_out = (workspace.unlisted()).filter(|_| !runner.brings_back(bootstrap));
    let joined = match stays_out {
        Some(why) => Err(Ended::Unlisted(why)),
        None => runner.joining(workspace, bootstrap, hold),
    };
    let ran = match joined {
        Ok(Joining::Joined) => served(workspace, page, flags, bootstrap, http, relay, runner, hold),
        Ok(Joining::Stopped) => Ok(()),
        Err(ended) => Err(ended),
    };
    if is_a_process {
        let dir = workspace.dir();
        let kept = match &ran {
            Ok(()) | Err(Ended::Unlisted(_)) => moves::stops(dir, Role::Halo),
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
        service.in_app = !is_a_process;
        service.ends_once_off_the_list = true;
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
            web,
            reach,
            crate::Doors::default(),
            stopped,
        );
        let stayed = match running.await {
            Err(crate::Error::Unlisted(why)) => {
                tracing::warn!(target: "ducktape::halo", event = "halo_ends_unlisted", "{why}");
                home.mark_unlisted(&why).map_err(said)?;
                return Err(Ended::Unlisted(why));
            }
            Err(crate::Error::Outdated) => {
                adopted::become_in_place(
                    &home,
                    Role::Halo,
                    Some((&kept, hold)),
                    node_home::was_asked,
                )
            }
            Err(crate::Error::AskedAgain { at }) if is_a_process => {
                if let Err(error) = moves::stops(home.dir(), Role::Halo) {
                    tracing::error!(target: "ducktape::halo", event = "core_unmarked", %error, "the workspace does not keep how this core ended");
                }
                adopted::start_again_in_place(
                    Some(at),
                    Some((&kept, hold)),
                    node_home::was_asked,
                )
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
        Ok(()) | Err(Ended::Unlisted(_)) => End::Asked,
        Err(ended @ (Ended::EndpointLost | Ended::AskedAgain { .. })) => End::Lost {
            said: ended.to_string(),
        },
        Err(Ended::Failed(said)) => End::Failed { said: said.clone() },
    }
}

/// What a coordinator logs unless told otherwise, which names nobody who links to it: quinn's own
/// warning of a send that failed says the address it was for.
const COORDINATOR_LOG: &str = "info,quinn_udp=off";

/// What a coordinator's operator lets it do.
pub struct Coordinating {
    pub carries: halo::Carries,
    pub keeps: usize,
    /// When it moves to a later release, where it may.
    pub updates_at: Option<Daily>,
}

/// How a coordinator that did its work goes on.
enum Goes {
    Stops,
    /// As the release it chose.
    On,
}

pub fn coordinate(
    workspace: &Workspace,
    flags: &Settings,
    lets: Coordinating,
    hold: &Hold,
) -> Result<(), Ended> {
    let dir = workspace.dir();
    if lets.updates_at.is_some() {
        moves::began(dir, Role::Halo).map_err(said)?;
    }
    let stayed = match coordinated(workspace, flags, lets, hold) {
        Ok(Goes::Stops) => {
            moves::stops(dir, Role::Halo).map_err(said)?;
            Ok(Stayed::Asked)
        }
        Ok(Goes::On) => Ok(adopted::become_in_place(
            workspace,
            Role::Halo,
            None,
            node_home::was_asked,
        )),
        Err(ended) => goes_back(dir, ended),
    };
    let ran = match stayed {
        Ok(Stayed::Asked) => Ok(()),
        Ok(Stayed::Failed(why)) => Err(Ended::Failed(why)),
        Err(ended) => Err(ended),
    };
    hold.ended(end_of(&ran)).map_err(said)?;
    ran
}

/// Has a release that ended before it had worked here give way to the core before it, in the same process.
fn goes_back(workspace: &Path, ended: Ended) -> Result<Stayed, Ended> {
    if !moves::is_tried_here(workspace, Role::Halo).map_err(said)? {
        return Err(ended);
    }
    moves::fails(workspace, Role::Halo, &ended.to_string()).map_err(said)?;
    Ok(adopted::start_again_in_place(
        None,
        None,
        node_home::was_asked,
    ))
}

fn coordinated(
    workspace: &Workspace,
    flags: &Settings,
    lets: Coordinating,
    hold: &Hold,
) -> Result<Goes, Ended> {
    let introducer = introducing::introducer(workspace, lets.carries, lets.keeps).map_err(said)?;
    let (_, halo) = node_home::settle_sockets(workspace, flags).map_err(said)?;
    let halo = halo.at();
    let udp = named("--halo", halo, UdpSocket::bind(halo))?;
    let log = flags
        .log
        .clone()
        .or(workspace.settings().map_err(said)?.log);
    let log = log.unwrap_or_else(|| COORDINATOR_LOG.to_string());
    let workspace = workspace.clone();
    let runtime = Config::new().with_storage_directory(workspace.runtime_dir());
    Runner::new(runtime).start(|mut context| async move {
        Logs::install(Some(&log))?;
        let signalled = node_home::signalled().map_err(said)?;
        let key = workspace.identity_or_create(&mut context).map_err(said)?;
        let coordinator = halo::Coordinator::start(&context, key.clone(), udp.into(), introducer)
            .map_err(said)?;
        println!("key {}", abi::hex(key.public_key().as_ref()));
        let udp = coordinator.udp().map_err(said)?;
        println!("halo {udp}");
        hold.serving().map_err(said)?;
        let renewed = async {
            let Some(at) = lets.updates_at else {
                return std::future::pending().await;
            };
            let here = Here::at(udp, key.public_key());
            let renewing = Renewing::new(context, workspace, at, here);
            renewing.goes_on().await
        };
        let goes = tokio::select! {
            () = coordinator.endpoint_lost() => Err(Ended::EndpointLost),
            () = signalled => Ok(Goes::Stops),
            chose = renewed => chose.map(|()| Goes::On).map_err(Ended::from),
        };
        coordinator.stopped().await;
        goes
    })
}

#[cfg(test)]
mod tests {
    use super::{End, Ended, HaloStands, RunBy, end_of};

    fn unasked() -> crate::Vouch {
        std::sync::Arc::new(|_, _| panic!("nothing asked for the account's word"))
    }

    fn unheld() -> crate::Holds {
        std::sync::Arc::new(|_| panic!("nothing asked the account to hold a key"))
    }

    #[test]
    fn a_hosted_run_tells_its_host_it_serves_and_stops_once_the_host_lets_it_go() {
        let (stop, stopping) = futures::channel::oneshot::channel::<()>();
        let (heard, hearing) = std::sync::mpsc::channel();
        let serving = Box::new(move |key, http| {
            let _ = heard.send((key, http));
        });
        let runner = RunBy::Host {
            its_person_asks: false,
            stop: stopping,
            vouch: unasked(),
            holds: unheld(),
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
            its_person_asks: true,
            stop: stopping,
            vouch: unasked(),
            holds: unheld(),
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
    fn a_computer_the_network_took_off_comes_back_by_a_join_its_person_asks_for_and_by_no_other_start()
     {
        let nobody_listens = tokio::net::TcpSocket::new_v4().unwrap();
        nobody_listens.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let join = super::Bootstrap {
            owner: Some(21),
            join: Some(format!("http://{}", nobody_listens.local_addr().unwrap())),
            ..super::Bootstrap::default()
        };
        let hosts = std::cell::RefCell::new(Vec::new());
        let hosted = |its_person_asks| {
            let (stop, stopping) = futures::channel::oneshot::channel::<()>();
            hosts.borrow_mut().push(stop);
            RunBy::Host {
                its_person_asks,
                stop: stopping,
                vouch: unasked(),
                holds: unheld(),
                serving: Box::new(|_, _| panic!("nothing joined, so nothing serves")),
                reach: std::sync::Arc::new(|_| panic!("nothing joined, so nothing is reached")),
                asked_at: None,
            }
        };
        type Start<'a> = &'a dyn Fn() -> (RunBy, super::Bootstrap);
        let service_starts = || (RunBy::Process, super::Bootstrap::default());
        let person_joins = || (RunBy::Process, join.clone());
        let app_opens = || (hosted(false), join.clone());
        let person_presses = || (hosted(true), join.clone());
        let starts: [[Start; 2]; 2] = [
            [&service_starts, &person_joins],
            [&app_opens, &person_presses],
        ];
        for [by_itself, by_its_person] in starts {
            let dir = tempfile::tempdir().unwrap();
            let workspace = node_home::Workspace::at(dir.path());
            let key = dir.path().join("identity.key");
            for left in [&key, &dir.path().join("halo-node.toml")] {
                std::fs::write(left, b"old").unwrap();
            }
            workspace.mark_unlisted(crate::GONE).unwrap();
            let run = |start: Start| {
                let (runner, bootstrap) = start();
                let settings = node_home::Settings::default();
                let hold = workspace.hold(node_home::Holder::Run).unwrap();
                super::run(
                    &workspace, None, &settings, &bootstrap, None, None, runner, &hold,
                )
            };
            let stays_out = Err(Ended::Unlisted(crate::GONE.to_owned()));
            assert_eq!(run(by_itself), stays_out);
            assert_eq!(std::fs::read(&key).unwrap(), b"old");
            let settled = super::ended(&workspace, "gone".to_owned());
            let unlisted = super::Settled::Unlisted(crate::GONE.to_owned());
            assert_eq!(settled, Ok(unlisted));
            assert!(matches!(run(by_its_person), Err(Ended::Failed(_))));
            assert!(workspace.halo_node().unwrap().is_none());
            assert!(workspace.identity().is_ok(), "a new key is minted");
            assert_eq!(run(by_itself), stays_out, "the join was not made");
        }
    }

    /// Answers as a halo that its network lists does, one ask after another.
    fn listed(http: std::net::TcpListener, stands: HaloStands) {
        use std::io::{BufRead as _, BufReader, Write as _};
        for asked in http.incoming() {
            let mut asked = asked.unwrap();
            let mut lines = BufReader::new(&asked).lines().map(Result::unwrap);
            let route = lines.next().unwrap();
            lines.find(String::is_empty).unwrap();
            let body = match route.contains(crate::LISTED) {
                true => abi::hex(&stands.key).into_bytes(),
                false => abi::encode(&stands),
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
                body.len()
            );
            let answer = [head.into_bytes(), body].concat();
            asked.write_all(&answer).unwrap();
        }
    }

    #[test]
    fn a_halo_stands_where_its_network_lists_it_also_where_its_process_cannot_be_watched() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = node_home::Workspace::at(dir.path());
        let http = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = http.local_addr().unwrap();
        workspace.write_http(at).unwrap();
        let stands = HaloStands {
            key: vec![0xab; 32],
            owned: true,
            lacks: Vec::new(),
        };
        let answers = stands.clone();
        std::thread::spawn(move || listed(http, answers));
        let unwatched = || Err("this kernel watches no process".to_owned());
        let settled = super::settled(&workspace, format!("http://{at}"), &workspace, unwatched);
        assert_eq!(settled, Ok(super::Settled::Listed(stands)));
    }

    #[test]
    fn a_halo_whose_run_ends_as_it_is_asked_is_asked_again_in_the_run_that_follows() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = node_home::Workspace::at(dir.path());
        let http = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = http.local_addr().unwrap();
        workspace.write_http(at).unwrap();
        let stands = HaloStands {
            key: vec![0xab; 32],
            owned: true,
            lacks: Vec::new(),
        };
        let answers = stands.clone();
        std::thread::spawn(move || {
            drop(http.accept().unwrap());
            listed(http, answers);
        });
        let goes_on = || Err("it is kept running".to_owned());
        let settled = super::settled(&workspace, format!("http://{at}"), &workspace, goes_on);
        assert_eq!(settled, Ok(super::Settled::Listed(stands)));
    }

    #[test]
    fn a_halo_that_ends_since_the_network_took_it_off_is_asked_no_more() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = node_home::Workspace::at(dir.path());
        let http = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", http.local_addr().unwrap());
        let ends = workspace.clone();
        let asked = std::thread::spawn(move || {
            let asked = http.accept().unwrap();
            ends.mark_unlisted(crate::GONE).unwrap();
            drop(asked);
            http
        });
        let unwatched = || Err("this kernel watches no process".to_owned());
        let settled = super::settled(&workspace, base, &workspace, unwatched);
        let unlisted = super::Settled::Unlisted(crate::GONE.to_owned());
        assert_eq!(settled, Ok(unlisted));
        let http = asked.join().unwrap();
        http.set_nonblocking(true).unwrap();
        let again = http.accept().unwrap_err().kind();
        assert_eq!(again, std::io::ErrorKind::WouldBlock);
    }

    #[test]
    fn a_halo_whose_process_ends_before_its_network_lists_it_stands_nowhere() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = node_home::Workspace::at(dir.path());
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", silent.local_addr().unwrap());
        let settled = super::settled(&workspace, base, &workspace, || Ok(()));
        assert_eq!(settled, Ok(super::Settled::Ended(super::ENDED.to_owned())));
    }

    #[test]
    fn a_text_that_is_neither_an_invite_nor_an_address_is_refused_in_words() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = node_home::Workspace::at(dir.path());
        let bootstrap = super::Bootstrap {
            join: Some("home".to_owned()),
            owner: Some(21),
            ..super::Bootstrap::default()
        };
        let refused = super::joined(&workspace, &bootstrap).unwrap_err();
        assert!(refused.why.contains("neither an invite nor"), "{refused:?}");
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
        let unlisted = Ended::from(crate::Error::Unlisted(crate::GONE.to_owned()));
        assert_eq!(end_of(&Err(unlisted)), End::Asked);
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
