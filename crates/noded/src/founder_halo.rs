// The founder's halo a founded node runs in its own process: the key setup minted for it, joined
// through this node with the founder's account as its owner, served from a home this process holds,
// answered at `/v1/listed`; once it has served, its end is the node's, as a halo's is its unit's.

use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::sync::Arc;

use abi::carrier;
use abi::chain::Layer;
use axum::http::StatusCode;
use commonware_cryptography::ed25519::PrivateKey;
use halo_node::{LocalMember, Service};
use node_client::Client;
use node_home::{HaloNode, Hold, Holder, Settings, Workspace};
use tokio::sync::watch;

use crate::{Context, Daemon, Error, Result};

const TARGET: &str = "ducktape::halo";
const UNOWNED: &str =
    "this node keeps a founder halo key but no founder key to own it, and its halo never joined";
const SERVED_OUT: &str = "the founder halo stopped serving";
const ENDED: &str = "the founder halo stopped serving: ";
const UNKEYED: &str = "this node runs no founder halo";
const NOT_YET: &str = "the founder halo is not listed yet";
const NODE_STOPPED: &str = "the node stopped";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FounderHalo {
    Unkeyed,
    Unlisted,
    Listed,
    Stopped(String),
    Ended(String),
}

pub(crate) enum Start {
    Unkeyed,
    Serve {
        home: Workspace,
        halo_node: HaloNode,
    },
    Join {
        home: Workspace,
        founder: Vec<u8>,
    },
    Refused(String),
}

pub(crate) fn kept(workspace: &Workspace) -> Start {
    let home = workspace.founder_halo();
    let (key, joined) = (home.identity(), home.halo_node());
    start(key, joined, workspace.operator(), home)
}

fn start(
    key: node_home::Result<PrivateKey>,
    joined: node_home::Result<Option<HaloNode>>,
    founder: node_home::Result<Option<Vec<u8>>>,
    home: Workspace,
) -> Start {
    match key {
        Ok(_) => {}
        Err(node_home::Error::NoKey(_)) => return Start::Unkeyed,
        Err(error) => return Start::Refused(error.to_string()),
    }
    match (joined, founder) {
        (Err(error), _) => Start::Refused(error.to_string()),
        (Ok(Some(halo_node)), _) => Start::Serve { home, halo_node },
        (Ok(None), Ok(Some(founder))) => Start::Join { home, founder },
        (Ok(None), Ok(None)) => Start::Refused(UNOWNED.to_owned()),
        (Ok(None), Err(error)) => Start::Refused(error.to_string()),
    }
}

pub(crate) fn before_starting(start: &Start) -> FounderHalo {
    match start {
        Start::Unkeyed => FounderHalo::Unkeyed,
        Start::Serve { .. } | Start::Join { .. } => FounderHalo::Unlisted,
        Start::Refused(why) => FounderHalo::Stopped(why.clone()),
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
        Start::Unkeyed => return,
        Start::Refused(why) => return refused(&why),
        Start::Join { home, founder } => joined(home, &founder, node, &member).await,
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
    founder: &[u8],
    node: String,
    member: &LocalMember<'_>,
) -> Result<Ready> {
    let hold = home.hold(Holder::Run)?;
    let key = home.identity()?;
    let client = Client::new(node).asking_as(key.clone());
    let owner = owner_of(&client, founder).await?;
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

async fn owner_of(client: &Client, founder: &[u8]) -> Result<u64> {
    let asked = carrier::Read::Identity(carrier::identity::Read::Account(founder.to_vec()));
    let answer = client
        .ask(Layer::Confirmed, carrier::PROGRAM, abi::encode(&asked))
        .await?;
    let carrier::Answer::Identity(carrier::identity::Answer::Account(account)) =
        abi::decode(&answer).map_err(Error::Decode)?
    else {
        return Err(Error::Setup(
            "identity answered the founder's account with another answer".to_owned(),
        ));
    };
    account.ok_or_else(|| Error::Setup("no account holds the founder's key".to_owned()))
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
    let context = daemon.context.child("founder_halo");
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
        let why = "the founder halo hosts no placements, so it cannot register";
        daemon
            .founder_halo
            .send_replace(FounderHalo::Stopped(why.into()));
    }
    serving.await.map_err(halo_failed)
}

fn listed_now<E: Context>(daemon: &Daemon<E>) {
    tracing::info!(
        target: TARGET,
        event = "founder_halo_listed",
        "the network lists this node's founder halo"
    );
    daemon.founder_halo.send_replace(FounderHalo::Listed);
}

fn refused(why: &str) {
    tracing::warn!(
        target: TARGET,
        event = "founder_halo_refused",
        error = why,
        "this node keeps a founder halo key but does not start the halo"
    );
}

fn not_started<E: Context>(daemon: &Daemon<E>, error: &Error) {
    let why = error.to_string();
    tracing::error!(
        target: TARGET,
        event = "founder_halo_not_started",
        error = %why,
        "the founder halo did not start; the node goes on without it"
    );
    daemon.founder_halo.send_replace(FounderHalo::Stopped(why));
}

fn ended<E: Context>(daemon: &Daemon<E>, served: Result<()>) {
    let why = match served {
        Ok(()) => SERVED_OUT.to_owned(),
        Err(error) => format!("{ENDED}{error}"),
    };
    tracing::error!(
        target: TARGET,
        event = "founder_halo_ended",
        error = %why,
        "the founder halo stopped serving; the node stops with it"
    );
    daemon.founder_halo.send_replace(FounderHalo::Ended(why));
}

pub(crate) async fn ended_serving(mut founder_halo: watch::Receiver<FounderHalo>) -> String {
    let ended = founder_halo
        .wait_for(|halo| matches!(halo, FounderHalo::Ended(_)))
        .await
        .map(|halo| halo.clone());
    match ended {
        Ok(FounderHalo::Ended(why)) => why,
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
    mut halo: watch::Receiver<FounderHalo>,
) -> std::result::Result<(), NotListed> {
    let settled = halo
        .wait_for(|state| *state != FounderHalo::Unlisted)
        .await
        .map_err(|_| NotListed(NODE_STOPPED.to_owned()))?;
    settled.registration()
}

impl FounderHalo {
    fn registration(&self) -> std::result::Result<(), NotListed> {
        let why = match self {
            Self::Listed => return Ok(()),
            Self::Unkeyed => UNKEYED,
            Self::Unlisted => NOT_YET,
            Self::Stopped(why) | Self::Ended(why) => why,
        };
        Err(NotListed(why.to_owned()))
    }
}

pub(crate) async fn answered(halo: watch::Receiver<FounderHalo>) -> (StatusCode, String) {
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
    use node_home::{HaloNode, Workspace};

    use super::{FounderHalo, Start, answer, before_starting, ended_serving, start};

    fn halo_node() -> HaloNode {
        HaloNode {
            chain_id: "founded".to_owned(),
            peers: vec!["127.0.0.1:9100".to_owned()],
            owner: 7,
            accepts: None,
            opens: Vec::new(),
        }
    }

    fn home() -> Workspace {
        Workspace::at("/nonexistent/halo")
    }

    fn key() -> node_home::Result<PrivateKey> {
        Ok(PrivateKey::from_seed(3))
    }

    #[test]
    fn a_node_without_a_founder_halo_key_runs_no_halo() {
        let missing = Err(node_home::Error::NoKey(
            "/nonexistent/halo/identity.key".into(),
        ));
        let started = start(missing, Ok(None), Ok(Some(vec![1; 32])), home());
        assert!(matches!(started, Start::Unkeyed));
        assert_eq!(before_starting(&started), FounderHalo::Unkeyed);
    }

    #[test]
    fn a_halo_that_joined_before_is_served_as_it_joined() {
        let started = start(key(), Ok(Some(halo_node())), Ok(None), home());
        assert!(
            matches!(&started, Start::Serve { halo_node: served, .. } if *served == halo_node())
        );
        assert_eq!(before_starting(&started), FounderHalo::Unlisted);
    }

    #[test]
    fn a_halo_that_never_joined_joins_for_the_founder_the_node_keeps() {
        let founder = PrivateKey::from_seed(41).public_key().as_ref().to_vec();
        let started = start(key(), Ok(None), Ok(Some(founder.clone())), home());
        assert!(matches!(&started, Start::Join { founder: kept, .. } if *kept == founder));
        assert_eq!(before_starting(&started), FounderHalo::Unlisted);
    }

    #[test]
    fn a_halo_with_no_founder_to_own_it_is_refused_and_says_so() {
        let started = start(key(), Ok(None), Ok(None), home());
        assert!(matches!(&started, Start::Refused(why) if why == super::UNOWNED));
        assert_eq!(
            before_starting(&started),
            FounderHalo::Stopped(super::UNOWNED.to_owned())
        );
    }

    #[test]
    fn a_halo_that_ends_after_serving_ends_the_node_with_its_reason_and_listed_says_it() {
        let lost =
            "the founder halo stopped serving: the halo's QUIC endpoint stopped taking links";
        let (sender, receiver) = tokio::sync::watch::channel(FounderHalo::Listed);
        sender.send_replace(FounderHalo::Ended(lost.to_owned()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        assert_eq!(runtime.block_on(ended_serving(receiver)), lost);
        let answered = answer(FounderHalo::Ended(lost.to_owned()).registration());
        assert_eq!(
            answered,
            (axum::http::StatusCode::SERVICE_UNAVAILABLE, lost.to_owned())
        );
    }

    #[test]
    fn listed_answers_ok_and_every_other_state_answers_why_not() {
        assert_eq!(
            answer(FounderHalo::Listed.registration()).0,
            axum::http::StatusCode::OK
        );
        let stopped = FounderHalo::Stopped("the halo could not bind".to_owned());
        assert_eq!(
            answer(stopped.registration()),
            (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "the halo could not bind".to_owned()
            )
        );
        assert_eq!(
            answer(FounderHalo::Unkeyed.registration()).0,
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
    }
}
