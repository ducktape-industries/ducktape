// The halo every node runs in its own process unless node.toml says `own_halo = false`: its key in
// the keys folder's halo, its owner settled once into the halo folder, served beside this node and
// answered at `/v1/listed`; once it has served, its end is the node's, as a halo's is its unit's.

use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::sync::Arc;

use abi::carrier;
use abi::chain::Layer;
use axum::http::StatusCode;
use commonware_cryptography::ed25519::PrivateKey;
use halo_node::{LocalMember, Service};
use node_client::Client;
use node_home::{HaloNode, HaloOwner, Hold, Holder, Settings, Workspace};
use tokio::sync::watch;

use crate::{Context, Daemon, Error, Result};

const TARGET: &str = "ducktape::halo";
const OFF: &str = "this node runs no halo of its own: node.toml says own_halo = false";
const UNKEYED: &str = "this node keeps no halo key";
const UNOWNED: &str =
    "this node's halo has no owner to ask: set halo_owner in node.toml and start the node again";
const SERVED_OUT: &str = "the node's halo stopped serving";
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
    Listed,
    Stopped(String),
    Ended(String),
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

pub(crate) enum Start {
    Off,
    Unkeyed,
    Unowned,
    Serve { home: Workspace, halo_node: HaloNode },
    Join { home: Workspace, owner: Owner },
    Refused(String),
}

pub(crate) fn kept<E: Context>(
    context: &E,
    workspace: &Workspace,
    own: OwnHalo,
    founder: Option<&[u8]>,
) -> Start {
    let OwnHalo::On { owner } = own else {
        return Start::Off;
    };
    let home = workspace.halo();
    let key = workspace.halo_identity(context.child("halo"));
    let joined = home.halo_node();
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
        (Ok(Some(halo_node)), _) => Start::Serve { home, halo_node },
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

pub(crate) fn before_starting(start: &Start) -> NodeHalo {
    match start {
        Start::Off => NodeHalo::Off,
        Start::Unkeyed => NodeHalo::Unkeyed,
        Start::Unowned => NodeHalo::Unowned,
        Start::Serve { .. } | Start::Join { .. } => NodeHalo::Unlisted,
        Start::Refused(why) => NodeHalo::Stopped(why.clone()),
    }
}

struct Ready {
    home: Workspace,
    service: Service,
    hold: Hold,
    http: TcpListener,
    udp: UdpSocket,
}

pub(crate) async fn running<E: Context>(
    daemon: Arc<Daemon<E>>,
    start: Start,
    node: String,
    bound: SocketAddr,
) {
    let member = LocalMember {
        key: daemon.halo.me(),
        network: &daemon.descriptor.network,
        bound,
    };
    let readied = match start {
        Start::Off | Start::Unkeyed => return,
        Start::Unowned => return unowned(),
        Start::Refused(why) => return refused(&why),
        Start::Join { home, owner } => joined(home, owner.held(), node, &member).await,
        Start::Serve { home, halo_node } => held(home, halo_node, &member),
    };
    match readied {
        Ok(ready) => {
            let served = served(&daemon, ready).await;
            ended(&daemon, served);
        }
        Err(error) => not_started(&daemon, &error),
    }
}

async fn joined(
    home: Workspace,
    owner: HaloOwner,
    node: String,
    member: &LocalMember<'_>,
) -> Result<Ready> {
    let hold = home.hold(Holder::Run)?;
    let key = home.identity()?;
    let client = Client::new(node).asking_as(key.clone());
    let owner = account_of(&client, owner).await?;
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
    let (http, udp) = node_home::settle_sockets(&home, &Settings::default())?;
    let (service, udp) = member.alongside(halo_node, udp);
    Ok(Ready {
        home,
        service,
        hold,
        http: TcpListener::bind(http)?,
        udp: UdpSocket::bind(udp)?,
    })
}

async fn account_of(client: &Client, owner: HaloOwner) -> Result<u64> {
    match owner {
        HaloOwner::Account(account) => Ok(account),
        HaloOwner::Key(key) => account_holding(client, key).await,
    }
}

async fn account_holding(client: &Client, key: Vec<u8>) -> Result<u64> {
    let asked = carrier::Read::Identity(carrier::identity::Read::Account(key));
    let answer = client
        .ask(Layer::Confirmed, carrier::PROGRAM, abi::encode(&asked))
        .await?;
    let carrier::Answer::Identity(carrier::identity::Answer::Account(account)) =
        abi::decode(&answer).map_err(Error::Decode)?
    else {
        return Err(Error::Setup(
            "identity answered the owner's account with another answer".to_owned(),
        ));
    };
    account.ok_or_else(|| Error::Setup("no account holds the halo owner's key".to_owned()))
}

async fn served<E: Context>(daemon: &Daemon<E>, ready: Ready) -> Result<()> {
    let Ready {
        home,
        service,
        hold,
        http,
        udp,
    } = ready;
    let (listed, mut listing) = watch::channel(false);
    let context = daemon.context.child("node_halo");
    let serving = halo_node::serve(
        &context,
        home,
        service,
        http,
        None,
        udp,
        listed,
        &hold,
        None,
        node_home::Web::unnamed(),
    );
    tokio::pin!(serving);
    let heard = tokio::select! {
        ended = &mut serving => return ended.map_err(halo_failed),
        heard = listing.wait_for(|listed| *listed) => heard.is_ok(),
    };
    if heard {
        listed_now(daemon);
    } else {
        let why = "the node's halo hosts no placements, so it cannot register";
        daemon.node_halo.send_replace(NodeHalo::Stopped(why.into()));
    }
    serving.await.map_err(halo_failed)
}

fn listed_now<E: Context>(daemon: &Daemon<E>) {
    tracing::info!(
        target: TARGET,
        event = "node_halo_listed",
        "the network lists this node's halo"
    );
    daemon.node_halo.send_replace(NodeHalo::Listed);
}

fn unowned() {
    tracing::warn!(
        target: TARGET,
        event = "node_halo_unowned",
        "{UNOWNED}"
    );
}

fn refused(why: &str) {
    tracing::warn!(
        target: TARGET,
        event = "node_halo_refused",
        error = why,
        "this node keeps a halo key but does not start the halo"
    );
}

fn not_started<E: Context>(daemon: &Daemon<E>, error: &Error) {
    let why = error.to_string();
    tracing::error!(
        target: TARGET,
        event = "node_halo_not_started",
        error = %why,
        "the node's halo did not start; the node goes on without it"
    );
    daemon.node_halo.send_replace(NodeHalo::Stopped(why));
}

fn ended<E: Context>(daemon: &Daemon<E>, served: Result<()>) {
    let why = match served {
        Ok(()) => SERVED_OUT.to_owned(),
        Err(error) => format!("{ENDED}{error}"),
    };
    tracing::error!(
        target: TARGET,
        event = "node_halo_ended",
        error = %why,
        "the node's halo stopped serving; the node stops with it"
    );
    daemon.node_halo.send_replace(NodeHalo::Ended(why));
}

pub(crate) async fn ended_serving(mut node_halo: watch::Receiver<NodeHalo>) -> String {
    let ended = node_halo
        .wait_for(|halo| matches!(halo, NodeHalo::Ended(_)))
        .await
        .map(|halo| halo.clone());
    match ended {
        Ok(NodeHalo::Ended(why)) => why,
        _ => std::future::pending().await,
    }
}

fn halo_failed(error: halo_node::Error) -> Error {
    Error::Setup(error.to_string())
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct NotListed(pub(crate) String);

pub(crate) async fn listed(
    mut halo: watch::Receiver<NodeHalo>,
) -> std::result::Result<(), NotListed> {
    let settled = halo
        .wait_for(|state| *state != NodeHalo::Unlisted)
        .await
        .map_err(|_| NotListed(NODE_STOPPED.to_owned()))?;
    settled.registration()
}

impl NodeHalo {
    fn registration(&self) -> std::result::Result<(), NotListed> {
        let why = match self {
            Self::Listed => return Ok(()),
            Self::Off => OFF,
            Self::Unkeyed => UNKEYED,
            Self::Unowned => UNOWNED,
            Self::Unlisted => NOT_YET,
            Self::Stopped(why) | Self::Ended(why) => why,
        };
        Err(NotListed(why.to_owned()))
    }
}

pub(crate) async fn answered(halo: watch::Receiver<NodeHalo>) -> (StatusCode, String) {
    answer(listed(halo).await)
}

fn answer(registration: std::result::Result<(), NotListed>) -> (StatusCode, String) {
    match registration {
        Ok(()) => (StatusCode::OK, "listed".to_owned()),
        Err(NotListed(why)) => (StatusCode::SERVICE_UNAVAILABLE, why),
    }
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;
    use node_home::{HaloNode, HaloOwner, Workspace};

    use super::{
        NodeHalo, OwnHalo, Owner, Start, answer, before_starting, ended_serving, settled, start,
        written,
    };

    fn halo_node() -> HaloNode {
        HaloNode {
            chain_id: "founded".to_owned(),
            peers: vec!["127.0.0.1:9100".to_owned()],
            owner: 7,
            accepts: None,
            opens: Vec::new(),
            light: None,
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
        assert_eq!(OwnHalo::of(Some(true), Some(7)), OwnHalo::On { owner: Some(7) });
        assert_eq!(OwnHalo::of(Some(false), Some(7)), OwnHalo::Off);
        let off = answer(NodeHalo::Off.registration());
        assert_eq!(off, (axum::http::StatusCode::SERVICE_UNAVAILABLE, super::OFF.to_owned()));
    }

    #[test]
    fn node_toml_turns_the_halo_off_and_names_its_owner() {
        let read = node_home::Settings::parse("own_halo = false\nhalo_owner = 7\n").unwrap();
        assert_eq!(OwnHalo::of(read.own_halo, read.halo_owner), OwnHalo::Off);
        let read = node_home::Settings::parse("halo_owner = 7\n").unwrap();
        assert_eq!(OwnHalo::of(read.own_halo, read.halo_owner), OwnHalo::On { owner: Some(7) });
    }

    #[test]
    fn a_node_without_a_halo_key_runs_no_halo() {
        let missing = Err(node_home::Error::NoKey(
            "/nonexistent/halo/identity.key".into(),
        ));
        let owner = Ok(Some(Owner::Kept(HaloOwner::Account(7))));
        let started = start(missing, Ok(None), owner, home());
        assert!(matches!(started, Start::Unkeyed));
        assert_eq!(before_starting(&started), NodeHalo::Unkeyed);
    }

    #[test]
    fn a_halo_that_joined_before_is_served_as_it_joined() {
        let started = start(key(), Ok(Some(halo_node())), Ok(None), home());
        assert!(
            matches!(&started, Start::Serve { halo_node: served, .. } if *served == halo_node())
        );
        assert_eq!(before_starting(&started), NodeHalo::Unlisted);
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
        assert_eq!(before_starting(&started), NodeHalo::Unowned);
        assert_eq!(
            answer(NodeHalo::Unowned.registration()),
            (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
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
    fn a_halo_that_ends_after_serving_ends_the_node_with_its_reason_and_listed_says_it() {
        let lost =
            "the node's halo stopped serving: the halo's QUIC endpoint stopped taking links";
        let (sender, receiver) = tokio::sync::watch::channel(NodeHalo::Listed);
        sender.send_replace(NodeHalo::Ended(lost.to_owned()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        assert_eq!(runtime.block_on(ended_serving(receiver)), lost);
        let answered = answer(NodeHalo::Ended(lost.to_owned()).registration());
        assert_eq!(
            answered,
            (axum::http::StatusCode::SERVICE_UNAVAILABLE, lost.to_owned())
        );
    }

    #[test]
    fn listed_answers_ok_and_every_other_state_answers_why_not() {
        assert_eq!(
            answer(NodeHalo::Listed.registration()).0,
            axum::http::StatusCode::OK
        );
        let stopped = NodeHalo::Stopped("the halo could not bind".to_owned());
        assert_eq!(
            answer(stopped.registration()),
            (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "the halo could not bind".to_owned()
            )
        );
        assert_eq!(
            answer(NodeHalo::Unkeyed.registration()).0,
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
    }
}
