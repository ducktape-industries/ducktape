// The halo every node runs in its own process unless node.toml says `own_halo = false`: its key in
// the keys folder's halo, its owner settled once into the halo folder, served beside this node and
// answered at `/v1/listed`; a start that failed waits to be asked again, a listed halo's end is the node's, and a node
// that ends has its halo close its links first.

use std::future::Future;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::sync::Arc;

use abi::AccountNumber;
use abi::carrier::identity;
use axum::http::StatusCode;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::future::BoxFuture;
use halo_node::{LocalMember, Registration, Service};
use node_client::Client;
use node_home::{HaloNode, HaloOwner, Hold, Holder, On as _, Place, Settings, Workspace};
use tokio::runtime::Runtime;
use tokio::sync::watch;

use crate::{Context, Daemon, Error, Result};

mod one_computer;

const TARGET: &str = "ducktape::halo";
const OFF: &str = "this node runs no halo of its own: node.toml says own_halo = false";
const UNKEYED: &str = "this node keeps no halo key";
const UNOWNED: &str =
    "this node's halo has no owner to ask: set halo_owner in node.toml and start the node again";
const SERVED_OUT: &str = "the node's halo stopped serving";
const UNHOSTED: &str = "the node's halo hosts no placements, so it cannot register";
const ENDED: &str = "the node's halo stopped serving: ";
const NOT_YET: &str = "the node's halo is not listed yet";
const NODE_STOPPED: &str = "the node stopped";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnHalo {
    Off,
    On { owner: Option<u64> },
}

impl OwnHalo {
    pub(crate) fn of(on: Option<bool>, owner: Option<u64>) -> OwnHalo {
        match on {
            Some(false) => OwnHalo::Off,
            Some(true) | None => OwnHalo::On { owner },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NodeHalo {
    Off,
    Unkeyed,
    Unowned,
    Unlisted,
    Listed { halo: Vec<u8> },
    TakenOff,
    Stopped(String),
    Ended(Ending),
}

/// How the halo of a node ended that ends the node with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Ending {
    Failed(String),
    AskedAgain { at: u64 },
}

impl std::fmt::Display for Ending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Ending::Failed(why) => write!(f, "{why}"),
            Ending::AskedAgain { at } => write!(f, "{}", Error::AskedAgain { at: *at }),
        }
    }
}

impl NodeHalo {
    fn at(registration: Registration, halo: &[u8]) -> NodeHalo {
        match registration {
            Registration::Unasked => NodeHalo::Unlisted,
            Registration::Asked | Registration::Held => NodeHalo::Listed {
                halo: halo.to_vec(),
            },
            Registration::TakenOff => NodeHalo::TakenOff,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Owner {
    Kept(HaloOwner),
    Settled(HaloOwner),
}

impl Owner {
    fn held(self) -> HaloOwner {
        match self {
            Owner::Kept(owner) | Owner::Settled(owner) => owner,
        }
    }
}

pub(crate) struct Kept {
    pub(crate) workspace: Workspace,
    pub(crate) own: OwnHalo,
    pub(crate) founder: Option<Vec<u8>>,
    pub(crate) cpus: Vec<usize>,
    pub(crate) node: String,
    pub(crate) bound: SocketAddr,
    pub(crate) stop: HaloStop,
}

/// How a node has its halo stop before the process ends, which closes no link: whoever the halo was linked with, on this
/// network or another, would think it on until QUIC's idle limit. A halo listens for it exactly while it serves.
#[derive(Clone)]
pub(crate) struct HaloStop(Arc<watch::Sender<bool>>);

impl HaloStop {
    pub(crate) fn unasked() -> HaloStop {
        HaloStop(Arc::new(watch::Sender::new(false)))
    }

    /// Asks the halo to stop and ends once its links are closed, at once where none serves.
    pub(crate) async fn stopped(&self) {
        self.0.send_replace(true);
        self.0.closed().await;
    }

    fn is_asked(&self) -> bool {
        *self.0.borrow()
    }

    /// How `serve` ends by itself. One that was asked to has closed the links, and the node that asked ends all else.
    async fn unless_asked<T, S>(&self, serve: impl FnOnce(BoxFuture<'static, ()>) -> S) -> T
    where
        S: Future<Output = T>,
    {
        let listening = self.0.subscribe();
        let mut asked = listening.clone();
        let asked = Box::pin(async move { drop(asked.wait_for(|asked| *asked).await) });
        let ended = serve(asked).await;
        drop(listening);
        match self.is_asked() {
            true => std::future::pending().await,
            false => ended,
        }
    }
}

enum Start {
    Off,
    Unkeyed,
    Unowned,
    Serve {
        home: Workspace,
        halo_node: Box<HaloNode>,
    },
    Join {
        home: Workspace,
        owner: Owner,
    },
    Refused(String),
}

fn found<E: Context>(context: &E, kept: &Kept) -> Start {
    let OwnHalo::On { owner } = kept.own else {
        return Start::Off;
    };
    let home = kept.workspace.halo();
    let key = kept.workspace.halo_identity(context.child("halo"));
    let joined = home.halo_node();
    let founder = kept.founder.as_deref();
    let owner = home.halo_owner().map(|kept| settled(kept, owner, founder));
    written(start(key, joined, owner, home))
}

fn settled(kept: Option<HaloOwner>, setting: Option<u64>, founder: Option<&[u8]>) -> Option<Owner> {
    match (kept, setting, founder) {
        (Some(kept), _, _) => Some(Owner::Kept(kept)),
        (None, Some(account), _) => Some(Owner::Settled(HaloOwner::Account(account))),
        (None, None, Some(founder)) => Some(Owner::Settled(HaloOwner::Key(founder.to_vec()))),
        (None, None, None) => None,
    }
}

fn start(
    key: node_home::Result<PrivateKey>,
    joined: node_home::Result<Option<HaloNode>>,
    owner: node_home::Result<Option<Owner>>,
    home: Workspace,
) -> Start {
    match key {
        Ok(_) => {}
        Err(node_home::Error::NoKey(_)) => return Start::Unkeyed,
        Err(error) => return Start::Refused(error.to_string()),
    }
    match (joined, owner) {
        (Err(error), _) => Start::Refused(error.to_string()),
        (Ok(Some(joined)), _) => Start::Serve {
            home,
            halo_node: Box::new(joined),
        },
        (Ok(None), Ok(Some(owner))) => Start::Join { home, owner },
        (Ok(None), Ok(None)) => Start::Unowned,
        (Ok(None), Err(error)) => Start::Refused(error.to_string()),
    }
}

fn written(start: Start) -> Start {
    match start {
        Start::Join {
            home,
            owner: Owner::Settled(owner),
        } => match home.set_halo_owner(&owner) {
            Ok(()) => Start::Join {
                home,
                owner: Owner::Kept(owner),
            },
            Err(error) => Start::Refused(error.to_string()),
        },
        start => start,
    }
}

struct Ready {
    home: Workspace,
    halo: PrivateKey,
    service: Service,
    hold: Hold,
    http: TcpListener,
    udp: UdpSocket,
}

enum Served {
    NotStarted(Error),
    Again,
    Ended(Ending),
}

pub(crate) async fn running<E: Context>(daemon: Arc<Daemon<E>>, kept: Kept) {
    let kept = Arc::new(kept);
    let attempt = || attempted(daemon.clone(), kept.clone());
    started_until_over(&daemon.node_halo, attempt).await;
}

async fn started_until_over<F, A>(state: &watch::Sender<NodeHalo>, attempt: F)
where
    F: Fn() -> A,
    A: Future<Output = NodeHalo>,
{
    let mut asked = state.subscribe();
    loop {
        let stood = attempt().await;
        let over = matches!(stood, NodeHalo::Off | NodeHalo::Ended(_));
        state.send_replace(stood);
        if over {
            return;
        }
        let again = asked.wait_for(|halo| *halo == NodeHalo::Unlisted).await;
        if again.is_err() {
            return;
        }
    }
}

pub(crate) fn start_again(state: &watch::Sender<NodeHalo>) {
    state.send_if_modified(|halo| {
        let starts = matches!(
            halo,
            NodeHalo::Unkeyed | NodeHalo::Unowned | NodeHalo::TakenOff | NodeHalo::Stopped(_)
        );
        if starts {
            *halo = NodeHalo::Unlisted;
        }
        starts
    });
}

async fn attempted<E: Context>(daemon: Arc<Daemon<E>>, kept: Arc<Kept>) -> NodeHalo {
    let member = LocalMember {
        key: daemon.halo.me(),
        network: &daemon.descriptor.network,
        bound: kept.bound,
    };
    let readied = match found(&daemon.context, &kept) {
        Start::Off => return NodeHalo::Off,
        Start::Unkeyed => return NodeHalo::Unkeyed,
        Start::Unowned => return unowned(),
        Start::Refused(why) => return refused(why),
        Start::Join { home, owner } => match account_of(&daemon, owner.held()).await {
            Ok(owner) => joined(home, owner, kept.node.clone(), &member).await,
            Err(error) => Err(error),
        },
        Start::Serve { home, halo_node } => held(home, *halo_node, &member),
    };
    let served = match readied {
        Ok(ready) => {
            let serving = served(daemon.clone(), kept.node.clone(), ready, kept.stop.clone());
            apart(kept.cpus.clone(), serving).await
        }
        Err(error) => Ok(Served::NotStarted(error)),
    };
    match served {
        Ok(Served::NotStarted(error)) => not_started(&error),
        Ok(Served::Again) => NodeHalo::Unlisted,
        Ok(Served::Ended(why)) => ended(why),
        Err(broken) if matches!(*daemon.node_halo.borrow(), NodeHalo::Listed { .. }) => {
            ended(Ending::Failed(format!("{ENDED}{broken}")))
        }
        Err(broken) => not_started(&broken),
    }
}

struct Apart(Option<Runtime>);

impl Drop for Apart {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

async fn apart<T: Send + 'static>(
    cpus: Vec<usize>,
    work: impl Future<Output = T> + Send + 'static,
) -> Result<T> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(cpus.len().max(1))
        .thread_name("node-halo")
        .on_thread_start(move || beside_blocks(&cpus))
        .enable_all()
        .build()?;
    let running = runtime.spawn(work);
    let mut apart = Apart(Some(runtime));
    let ran = running.await;
    let ending = apart.0.take();
    let gone = tokio::task::spawn_blocking(move || drop(ending)).await;
    gone.map_err(broken_off)?;
    ran.map_err(broken_off)
}

fn beside_blocks(cpus: &[usize]) {
    if let Err(error) = node_home::cpus::pin(cpus) {
        tracing::warn!(
            target: TARGET,
            event = "node_halo_unplaced",
            %error,
            "a thread of the node's halo stays on the CPUs it started with"
        );
    }
}

fn broken_off(error: tokio::task::JoinError) -> Error {
    Error::Setup(format!("the halo's run broke off: {error}"))
}

async fn joined(
    home: Workspace,
    owner: AccountNumber,
    node: String,
    member: &LocalMember<'_>,
) -> Result<Ready> {
    let hold = home.hold(Holder::Run)?;
    let key = home.identity()?;
    let client = Client::new(node).asking_as(key.clone());
    let halo_node = member
        .join(&home, &key, &client, owner, &hold)
        .await
        .map_err(halo_failed)?;
    ready(home, halo_node, hold, member)
}

fn held(home: Workspace, halo_node: HaloNode, member: &LocalMember<'_>) -> Result<Ready> {
    let hold = home.hold(Holder::Run)?;
    ready(home, halo_node, hold, member)
}

fn ready(
    home: Workspace,
    halo_node: HaloNode,
    hold: Hold,
    member: &LocalMember<'_>,
) -> Result<Ready> {
    let (http_at, udp_at) = node_home::settle_sockets(&home, &Settings::default())?;
    // whoever named them: nothing starts this halo again while its node runs
    let (http_at, udp_at) = (Place::Usual(http_at.at()), Place::Usual(udp_at.at()));
    let (service, udp_at) = member.alongside(halo_node, udp_at).map_err(halo_failed)?;
    let http = http_at
        .tcp()
        .on(format!("the halo's http {}", http_at.at()))?;
    let udp = udp_at.udp().on(format!("the halo's udp {}", udp_at.at()))?;
    let serves_at = http.local_addr()?;
    home.write_http(serves_at)?;
    http_at.missed("http", serves_at);
    udp_at.missed("halo", udp.local_addr()?);
    Ok(Ready {
        halo: home.identity()?,
        home,
        service,
        hold,
        http,
        udp,
    })
}

async fn account_of<E: Context>(daemon: &Daemon<E>, owner: HaloOwner) -> Result<AccountNumber> {
    let key = match owner {
        HaloOwner::Account(account) => return Ok(account),
        HaloOwner::Key(key) => key,
    };
    let account = daemon.account(identity::Read::Account(key)).await?;
    account.ok_or_else(|| Error::Setup("no account holds the halo owner's key".to_owned()))
}

async fn served<E: Context>(
    daemon: Arc<Daemon<E>>,
    node: String,
    ready: Ready,
    stop: HaloStop,
) -> Served {
    let Ready {
        home,
        halo,
        service,
        hold,
        http,
        udp,
    } = ready;
    let (registers, registration) = watch::channel(Registration::Unasked);
    let context = daemon.context.child("node_halo");
    let paired = one_computer::paired(&daemon, node, &halo, registration.clone());
    let key = halo.public_key();
    let followed = stop.unless_asked(|asked| {
        let serving = halo_node::serve(
            &context,
            home,
            service,
            http,
            None,
            udp,
            registers,
            &hold,
            node_home::Web::unnamed(),
            Arc::new(|_| {}),
            daemon.doors.clone(),
            asked,
        );
        followed(
            serving,
            registration,
            key.as_ref(),
            &daemon.node_halo,
            &stop,
        )
    });
    tokio::pin!(followed);
    tokio::select! {
        served = &mut followed => served,
        () = paired => followed.await,
    }
}

async fn followed(
    serving: impl Future<Output = halo_node::Result<()>>,
    mut registration: watch::Receiver<Registration>,
    halo: &[u8],
    state: &watch::Sender<NodeHalo>,
    stop: &HaloStop,
) -> Served {
    tokio::pin!(serving);
    loop {
        let at = *registration.borrow_and_update();
        stands(state, NodeHalo::at(at, halo));
        let moved = tokio::select! {
            ended = &mut serving => return over(*registration.borrow(), ended),
            () = asked_again(state, at) => return Served::Again,
            moved = registration.changed() => moved,
        };
        if moved.is_err() {
            return match at {
                Registration::Unasked if !stop.is_asked() => {
                    Served::NotStarted(Error::Setup(UNHOSTED.to_owned()))
                }
                at => over(at, serving.await),
            };
        }
    }
}

async fn asked_again(state: &watch::Sender<NodeHalo>, at: Registration) {
    if at != Registration::TakenOff {
        return std::future::pending().await;
    }
    let mut asked = state.subscribe();
    drop(asked.wait_for(|halo| *halo == NodeHalo::Unlisted).await);
}

fn over(at: Registration, ended: halo_node::Result<()>) -> Served {
    if let Err(halo_node::Error::AskedAgain { at }) = ended {
        return Served::Ended(Ending::AskedAgain { at });
    }
    match at {
        Registration::Asked | Registration::Held => Served::Ended(failed(ended)),
        Registration::Unasked | Registration::TakenOff => while_unlisted(ended),
    }
}

fn while_unlisted(ended: halo_node::Result<()>) -> Served {
    match ended {
        Err(halo_node::Error::EndpointLost) => Served::Ended(failed(ended)),
        Err(error) => Served::NotStarted(halo_failed(error)),
        Ok(()) => Served::NotStarted(Error::Setup(SERVED_OUT.to_owned())),
    }
}

fn failed(ended: halo_node::Result<()>) -> Ending {
    Ending::Failed(match ended {
        Ok(()) => SERVED_OUT.to_owned(),
        Err(error) => format!("{ENDED}{error}"),
    })
}

fn stands(state: &watch::Sender<NodeHalo>, now: NodeHalo) {
    let listed = matches!(now, NodeHalo::Listed { .. });
    let moved = state.send_if_modified(|halo| {
        let moves = *halo != now;
        *halo = now;
        moves
    });
    if moved && listed {
        tracing::info!(
            target: TARGET,
            event = "node_halo_listed",
            "the network lists this node's halo"
        );
    }
}

fn unowned() -> NodeHalo {
    tracing::warn!(
        target: TARGET,
        event = "node_halo_unowned",
        "{UNOWNED}"
    );
    NodeHalo::Unowned
}

fn refused(why: String) -> NodeHalo {
    tracing::warn!(
        target: TARGET,
        event = "node_halo_refused",
        error = %why,
        "this node keeps a halo key but does not start the halo"
    );
    NodeHalo::Stopped(why)
}

fn not_started(error: &Error) -> NodeHalo {
    let why = error.to_string();
    tracing::error!(
        target: TARGET,
        event = "node_halo_not_started",
        error = %why,
        "the node's halo is not running; the node goes on without it"
    );
    NodeHalo::Stopped(why)
}

fn ended(ending: Ending) -> NodeHalo {
    match &ending {
        Ending::Failed(why) => tracing::error!(
            target: TARGET,
            event = "node_halo_ended",
            error = %why,
            "the node's halo stopped serving; the node stops with it"
        ),
        Ending::AskedAgain { at } => tracing::info!(
            target: TARGET,
            event = "node_starts_again",
            at,
            "the node stops and starts again, as its owner asked on the network"
        ),
    }
    NodeHalo::Ended(ending)
}

pub(crate) async fn ended_serving(mut node_halo: watch::Receiver<NodeHalo>) -> Ending {
    let ended = node_halo
        .wait_for(|halo| matches!(halo, NodeHalo::Ended(_)))
        .await
        .map(|halo| halo.clone());
    match ended {
        Ok(NodeHalo::Ended(ending)) => ending,
        _ => std::future::pending().await,
    }
}

pub(crate) fn halo_failed(error: halo_node::Error) -> Error {
    Error::Setup(error.to_string())
}

#[derive(Debug, thiserror::Error)]
#[error("{why}")]
pub(crate) struct NotListed {
    pub(crate) why: String,
    runs_none: bool,
}

type Header = [(&'static str, &'static str); 1];

pub(crate) type Answer = (StatusCode, Option<Header>, String);

pub(crate) const RUNS_NONE: Header = [(crate::wire::HALO_HEADER, crate::wire::NO_HALO)];

pub(crate) async fn listed(
    mut halo: watch::Receiver<NodeHalo>,
) -> std::result::Result<Vec<u8>, NotListed> {
    let settled = halo
        .wait_for(|state| *state != NodeHalo::Unlisted)
        .await
        .map_err(|_| NotListed {
            why: NODE_STOPPED.to_owned(),
            runs_none: false,
        })?;
    settled.registration()
}

impl NodeHalo {
    fn registration(&self) -> std::result::Result<Vec<u8>, NotListed> {
        let why = match self {
            Self::Listed { halo } => return Ok(halo.clone()),
            Self::Off => OFF.to_owned(),
            Self::Unkeyed => UNKEYED.to_owned(),
            Self::Unowned => UNOWNED.to_owned(),
            Self::Unlisted => NOT_YET.to_owned(),
            Self::TakenOff => halo_node::TAKEN_OFF.to_owned(),
            Self::Stopped(why) => why.clone(),
            Self::Ended(ending) => ending.to_string(),
        };
        Err(NotListed {
            why,
            runs_none: matches!(self, Self::Off | Self::Unkeyed | Self::Unowned),
        })
    }
}

/// A node that ends answers nobody: its end cuts what it was asked, and the node that follows answers whoever asks again.
pub(crate) async fn answered(mut halo: watch::Receiver<NodeHalo>) -> Answer {
    let stands = halo
        .wait_for(|state| *state != NodeHalo::Unlisted)
        .await
        .ok()
        .filter(|state| !matches!(**state, NodeHalo::Ended(_)))
        .map(|state| state.registration());
    match stands {
        Some(registration) => answer(registration),
        None => std::future::pending().await,
    }
}

fn answer(registration: std::result::Result<Vec<u8>, NotListed>) -> Answer {
    match registration {
        Ok(halo) => (StatusCode::OK, None, crate::wire::listed_as(&halo)),
        Err(NotListed { why, runs_none }) => {
            let set_so = runs_none.then_some(RUNS_NONE);
            (StatusCode::SERVICE_UNAVAILABLE, set_so, why)
        }
    }
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;
    use node_home::{HaloNode, HaloOwner, Workspace};

    use super::{
        Ending, HaloStop, Holder, LocalMember, NodeHalo, OwnHalo, Owner, Registration, Served,
        Start, answer, answered, apart, ended_serving, followed, listed, over, ready, settled,
        start, start_again, started_until_over, written,
    };

    const HALO: [u8; 32] = [7; 32];

    fn listed_now() -> NodeHalo {
        NodeHalo::Listed {
            halo: HALO.to_vec(),
        }
    }

    fn halo_node() -> HaloNode {
        HaloNode {
            chain_id: "founded".to_owned(),
            peers: vec!["127.0.0.1:9100".to_owned()],
            owner: 7,
            accepts: None,
            opens: Vec::new(),
            run_cpus: None,
            light: None,
            invited: None,
        }
    }

    fn home() -> Workspace {
        Workspace::at("/nonexistent/halo")
    }

    fn key() -> node_home::Result<PrivateKey> {
        Ok(PrivateKey::from_seed(3))
    }

    fn founder() -> Vec<u8> {
        PrivateKey::from_seed(41).public_key().as_ref().to_vec()
    }

    #[test]
    fn every_node_runs_its_halo_unless_node_toml_turns_it_off() {
        assert_eq!(OwnHalo::of(None, None), OwnHalo::On { owner: None });
        assert_eq!(
            OwnHalo::of(Some(true), Some(7)),
            OwnHalo::On { owner: Some(7) }
        );
        assert_eq!(OwnHalo::of(Some(false), Some(7)), OwnHalo::Off);
        let off = answer(NodeHalo::Off.registration());
        assert_eq!(
            off,
            (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                Some(super::RUNS_NONE),
                super::OFF.to_owned()
            )
        );
    }

    #[test]
    fn node_toml_turns_the_halo_off_and_names_its_owner() {
        let read = node_home::Settings::parse("own_halo = false\nhalo_owner = 7\n").unwrap();
        assert_eq!(OwnHalo::of(read.own_halo, read.halo_owner), OwnHalo::Off);
        let read = node_home::Settings::parse("halo_owner = 7\n").unwrap();
        assert_eq!(
            OwnHalo::of(read.own_halo, read.halo_owner),
            OwnHalo::On { owner: Some(7) }
        );
    }

    #[test]
    fn a_node_without_a_halo_key_runs_no_halo() {
        let missing = Err(node_home::Error::NoKey(
            "/nonexistent/halo/identity.key".into(),
        ));
        let owner = Ok(Some(Owner::Kept(HaloOwner::Account(7))));
        let started = start(missing, Ok(None), owner, home());
        assert!(matches!(started, Start::Unkeyed));
    }

    #[test]
    fn a_halo_that_joined_before_is_served_as_it_joined() {
        let started = start(key(), Ok(Some(halo_node())), Ok(None), home());
        assert!(
            matches!(&started, Start::Serve { halo_node: served, .. } if **served == halo_node())
        );
    }

    #[test]
    fn a_misspelled_grant_refuses_the_halo_before_it_serves_so_the_node_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let home = Workspace::at(dir.path());
        let free = "http = \"127.0.0.1:0\"\nhalo = \"127.0.0.1:0\"\n";
        std::fs::write(home.settings_file(), free).unwrap();
        let hold = home.hold(Holder::Run).unwrap();
        let misspelled = HaloNode {
            accepts: Some(vec!["shel".to_owned()]),
            ..halo_node()
        };
        let key = PrivateKey::from_seed(3).public_key();
        let member = LocalMember {
            key: &key,
            network: "founded",
            bound: "127.0.0.1:9100".parse().unwrap(),
        };
        let said = ready(home, misspelled, hold, &member)
            .err()
            .map(|error| error.to_string());
        assert!(
            said.is_some_and(|said| said.contains("accepts shel, which names no grant")),
            "the halo was readied to serve with a grant that does not exist"
        );
    }

    #[test]
    fn a_halo_whose_ports_another_program_holds_is_readied_on_free_ones() {
        let dir = tempfile::tempdir().unwrap();
        let home = Workspace::at(dir.path());
        let mut rng = commonware_utils::test_rng();
        home.identity_or_create(&mut rng).unwrap();
        let http = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let udp = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        let (http_at, udp_at) = (http.local_addr().unwrap(), udp.local_addr().unwrap());
        let usual = format!("http = \"{http_at}\"\nhalo = \"{udp_at}\"\n");
        std::fs::write(home.settings_file(), &usual).unwrap();
        let hold = home.hold(Holder::Run).unwrap();
        let key = PrivateKey::from_seed(3).public_key();
        let member = LocalMember {
            key: &key,
            network: "founded",
            bound: "127.0.0.1:9100".parse().unwrap(),
        };
        let settings = home.settings_file();
        let readied = ready(home, halo_node(), hold, &member).unwrap();
        assert_ne!(readied.http.local_addr().unwrap(), http_at);
        let told = readied.home.http().unwrap();
        assert_eq!(told, readied.http.local_addr().unwrap());
        assert_ne!(readied.udp.local_addr().unwrap(), udp_at);
        let kept = std::fs::read_to_string(settings).unwrap();
        assert!(kept.starts_with(&usual), "{kept}");
    }

    #[tokio::test]
    async fn a_halo_that_failed_to_start_starts_again_only_when_asked_and_is_heard_anew() {
        let state = tokio::sync::watch::Sender::new(NodeHalo::Unlisted);
        let tries = std::sync::atomic::AtomicUsize::new(0);
        let tried = || tries.load(std::sync::atomic::Ordering::SeqCst);
        let attempt = || {
            let first = tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            let state = &state;
            async move {
                if first {
                    return NodeHalo::Stopped("another process holds it".to_owned());
                }
                state.send_replace(listed_now());
                std::future::pending().await
            }
        };
        let running = started_until_over(&state, attempt);
        tokio::pin!(running);
        assert!(futures::poll!(&mut running).is_pending());
        let refused = listed(state.subscribe()).await.unwrap_err();
        assert_eq!(refused.why, "another process holds it");
        assert!(futures::poll!(&mut running).is_pending());
        assert_eq!(tried(), 1);
        start_again(&state);
        assert!(futures::poll!(&mut running).is_pending());
        assert!(listed(state.subscribe()).await.is_ok());
        assert_eq!(tried(), 2);
        start_again(&state);
        assert_eq!(*state.borrow(), listed_now());
    }

    #[test]
    fn only_a_lost_endpoint_ends_the_node_while_the_network_does_not_list_the_halo() {
        for at in [Registration::Unasked, Registration::TakenOff] {
            let refused = halo_node::Error::Setup("no peer answered".to_owned());
            assert!(matches!(over(at, Err(refused)), Served::NotStarted(_)));
            assert!(matches!(over(at, Ok(())), Served::NotStarted(_)));
            let lost = over(at, Err(halo_node::Error::EndpointLost));
            assert!(matches!(lost, Served::Ended(_)));
        }
        for at in [Registration::Asked, Registration::Held] {
            assert!(matches!(over(at, Ok(())), Served::Ended(_)));
        }
    }

    #[tokio::test]
    async fn a_halo_asked_to_start_again_ends_the_node_for_it_however_it_stands() {
        for at in [Registration::Unasked, Registration::Held] {
            let ended = over(at, Err(halo_node::Error::AskedAgain { at: 91 }));
            assert!(matches!(
                ended,
                Served::Ended(Ending::AskedAgain { at: 91 })
            ));
        }
        let state = tokio::sync::watch::Sender::new(NodeHalo::Unlisted);
        let asked = Ending::AskedAgain { at: 91 };
        let ends = || async { NodeHalo::Ended(Ending::AskedAgain { at: 91 }) };
        started_until_over(&state, ends).await;
        assert_eq!(ended_serving(state.subscribe()).await, asked);
    }

    #[tokio::test]
    async fn the_node_follows_its_halos_listing_and_one_taken_off_starts_again_when_asked() {
        let state = tokio::sync::watch::Sender::new(NodeHalo::Unlisted);
        let registers = tokio::sync::watch::Sender::new(Registration::Unasked);
        let serving = std::future::pending::<halo_node::Result<()>>();
        let stop = HaloStop::unasked();
        let following = followed(serving, registers.subscribe(), &HALO, &state, &stop);
        tokio::pin!(following);
        assert!(futures::poll!(&mut following).is_pending());
        assert_eq!(*state.borrow(), NodeHalo::Unlisted);
        registers.send_replace(Registration::Held);
        assert!(futures::poll!(&mut following).is_pending());
        assert_eq!(listed(state.subscribe()).await.unwrap(), HALO);
        let named = answer(state.borrow().registration());
        let halo = crate::wire::listed_halo(named.2.as_bytes());
        assert_eq!(
            (named.0, halo),
            (axum::http::StatusCode::OK, Some(HALO.to_vec()))
        );
        registers.send_replace(Registration::TakenOff);
        assert!(futures::poll!(&mut following).is_pending());
        let taken_off = listed(state.subscribe()).await.unwrap_err();
        assert_eq!(taken_off.why, halo_node::TAKEN_OFF);
        start_again(&state);
        assert!(matches!(following.await, Served::Again));
    }

    #[tokio::test]
    async fn a_node_that_ends_waits_until_its_halo_closed_its_links_and_tells_it_as_it_stood() {
        for stood in [Registration::Unasked, Registration::Held] {
            let stop = HaloStop::unasked();
            let state = tokio::sync::watch::Sender::new(NodeHalo::Unlisted);
            let (registers, registration) = tokio::sync::watch::channel(stood);
            let (closed, closing) = tokio::sync::oneshot::channel();
            let following = stop.unless_asked(|asked| {
                let serving = async move {
                    asked.await;
                    drop(registers);
                    closing.await.unwrap();
                    Ok(())
                };
                followed(serving, registration, &HALO, &state, &stop)
            });
            let stopped = stop.stopped();
            tokio::pin!(following, stopped);
            assert!(futures::poll!(&mut following).is_pending());
            let before = state.borrow().clone();
            assert!(futures::poll!(&mut stopped).is_pending());
            assert!(futures::poll!(&mut following).is_pending());
            assert!(futures::poll!(&mut stopped).is_pending(), "{stood:?}");
            closed.send(()).unwrap();
            assert!(futures::poll!(&mut following).is_pending());
            assert!(futures::poll!(&mut stopped).is_ready());
            assert_eq!(*state.borrow(), before);
        }
    }

    #[tokio::test]
    async fn a_node_that_ends_waits_for_no_halo_that_is_not_serving() {
        HaloStop::unasked().stopped().await;
        let stop = HaloStop::unasked();
        assert_eq!(stop.unless_asked(|_| async { 7 }).await, 7);
        stop.stopped().await;
    }

    #[tokio::test]
    async fn what_an_attempt_left_running_is_gone_once_it_ended() {
        let cpus = node_home::cpus::usable().unwrap();
        let (held, mut holding) = tokio::sync::mpsc::channel::<()>(1);
        let ran = apart(cpus, async move {
            tokio::spawn(async move {
                let _held = held;
                std::future::pending::<()>().await
            });
            7
        });
        assert_eq!(ran.await.unwrap(), 7);
        assert_eq!(
            holding.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        );
    }

    #[test]
    fn the_owner_the_halo_folder_keeps_is_the_one_asked_whatever_is_set_later() {
        let kept = settled(Some(HaloOwner::Account(7)), Some(9), Some(&founder()));
        assert_eq!(kept, Some(Owner::Kept(HaloOwner::Account(7))));
    }

    #[test]
    fn a_first_start_settles_halo_owner_before_the_founder_and_the_founder_without_it() {
        let set = settled(None, Some(9), Some(&founder()));
        assert_eq!(set, Some(Owner::Settled(HaloOwner::Account(9))));
        let founded = settled(None, None, Some(&founder()));
        assert_eq!(founded, Some(Owner::Settled(HaloOwner::Key(founder()))));
        assert_eq!(settled(None, None, None), None);
    }

    #[test]
    fn a_halo_with_no_owner_to_ask_is_unowned_and_says_so() {
        let started = start(key(), Ok(None), Ok(None), home());
        assert!(matches!(started, Start::Unowned));
        assert_eq!(
            answer(NodeHalo::Unowned.registration()),
            (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                Some(super::RUNS_NONE),
                super::UNOWNED.to_owned()
            )
        );
    }

    #[test]
    fn the_founder_a_first_start_settles_outlives_the_founding_record() {
        let dir = tempfile::tempdir().unwrap();
        let home = Workspace::at(dir.path()).halo();
        let settled_now = settled(None, None, Some(&founder())).unwrap();
        let started = written(start(key(), Ok(None), Ok(Some(settled_now)), home.clone()));
        assert!(
            matches!(&started, Start::Join { owner: Owner::Kept(HaloOwner::Key(kept)), .. } if *kept == founder())
        );
        let after_founding = settled(home.halo_owner().unwrap(), None, None);
        assert_eq!(after_founding, Some(Owner::Kept(HaloOwner::Key(founder()))));
    }

    #[test]
    fn a_halo_that_ends_after_serving_ends_the_node_with_its_reason_and_no_reader_hears_more() {
        let why = "the node's halo stopped serving: the halo's QUIC endpoint stopped taking links";
        let lost = Ending::Failed(why.to_owned());
        let (sender, receiver) = tokio::sync::watch::channel(listed_now());
        sender.send_replace(NodeHalo::Ended(lost.clone()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        assert_eq!(runtime.block_on(ended_serving(receiver)), lost);
        for ends in [Some(&sender), None] {
            let state = tokio::sync::watch::Sender::new(NodeHalo::Unlisted);
            let asked = ends.unwrap_or(&state).subscribe();
            drop(state);
            let unanswered = runtime.block_on(async {
                let answered = answered(asked);
                tokio::pin!(answered);
                futures::poll!(answered).is_pending()
            });
            assert!(unanswered);
        }
    }

    #[test]
    fn listed_answers_ok_and_every_other_state_answers_why_not() {
        assert_eq!(
            answer(listed_now().registration()).0,
            axum::http::StatusCode::OK
        );
        let stopped = NodeHalo::Stopped("the halo could not bind".to_owned());
        assert_eq!(
            answer(stopped.registration()),
            (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                None,
                "the halo could not bind".to_owned()
            )
        );
        let taken_off = answer(NodeHalo::TakenOff.registration());
        assert_eq!(
            (taken_off.0, taken_off.1),
            (axum::http::StatusCode::SERVICE_UNAVAILABLE, None),
            "a halo the network took off is still this node's"
        );
        let unkeyed = answer(NodeHalo::Unkeyed.registration());
        assert_eq!(
            (unkeyed.0, unkeyed.1),
            (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                Some(super::RUNS_NONE)
            )
        );
    }
}
