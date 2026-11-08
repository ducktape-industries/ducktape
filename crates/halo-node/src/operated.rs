//! A halo node's own HTTP: its web app, the node API its computer's programs attach to, and the
//! model accounts it keeps for its operator, each ask signed for its network and taken once.
use std::collections::HashMap;
use std::future::IntoFuture as _;
use std::sync::{Arc, Mutex, PoisonError};

use abi::chain::{ANCHOR_WINDOW, Layer, Submission, SubmissionId};
use abi::{Refusal, reason};
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use commonware_cryptography::Signer as _;

use crate::egress::Station;
use crate::egress::local::Settings;
use crate::{Error, Result};
use node_client::Client;
use node_client::wire::{
    AccountsAnswer, AccountsAsk, Asker, EGRESS, EgressPlan, EgressSet, MODEL_ACCOUNTS, route,
};
use node_home::egress::{Refused, Withheld, withheld};
use node_home::{HaloNode, Workspace};

use crate::Tunnel;
use halo::Class;

struct Operated {
    station: Arc<Station>,
    client: Client,
    node: Vec<u8>,
    taken: Mutex<HashMap<SubmissionId, u64>>,
}

pub async fn run_halo_node<E: commonware_runtime::Metrics>(
    context: &E,
    workspace: Workspace,
    halo_node: HaloNode,
    http: std::net::TcpListener,
    udp: std::net::UdpSocket,
    reloads: Option<tokio::sync::watch::Receiver<u64>>,
) -> Result<()> {
    let key = workspace.identity()?;
    let node = key.public_key().as_ref().to_vec();
    let page = node_home::page_service(workspace.dir());
    let tunnel = Tunnel::bind(&workspace.dir().join(crate::tunnel::MEMBER), Class::Member)?;
    let attached_tunnel = Tunnel::bind(
        &workspace.dir().join(crate::tunnel::ATTACHED),
        Class::Client,
    )?;
    let source = tunnel.client()?.asking_as(key.clone());
    let upstream = crate::egress::lane::Upstream::of(&workspace, &source)?;
    let station =
        Arc::new(Station::open(workspace).map_err(|refused| Error::Setup(refused.to_string()))?);
    let attached = crate::attached::routes(attached_tunnel.client()?);
    let operated = Arc::new(Operated {
        station: station.clone(),
        client: source,
        node,
        taken: Mutex::new(HashMap::new()),
    });
    http.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(http)?;
    let app = Router::new()
        .route(route::MODEL_ACCOUNTS, post(model_accounts))
        .route(route::EGRESS_SET, post(egress_set))
        .route(route::SETUP, post(set_up_already))
        .fallback_service(page)
        .with_state(operated)
        .merge(attached)
        .layer(node_home::cors());
    let serving = axum::serve(listener, app).into_future();
    let reloading = reloaded(station.clone(), reloads);
    let relaying = crate::egress::lane::serve_as_halo_node(
        context,
        key,
        station,
        upstream,
        udp,
        halo_node.peers,
        halo_node.chain_id,
        tunnel,
        Some(attached_tunnel),
    );
    tokio::select! {
        served = serving => served.map_err(Error::from),
        relayed = relaying => relayed,
        never = reloading => match never {},
    }
}

async fn reloaded(
    station: Arc<Station>,
    reloads: Option<tokio::sync::watch::Receiver<u64>>,
) -> std::convert::Infallible {
    if let Some(mut reloads) = reloads {
        while reloads.changed().await.is_ok() {
            let _refused_and_logged = station.reload();
        }
    }
    std::future::pending().await
}

async fn set_up_already() -> (StatusCode, &'static str) {
    (StatusCode::GONE, "this node is set up already")
}

async fn model_accounts(State(operated): State<Arc<Operated>>, body: Bytes) -> Response {
    match operated.asked(&body).await {
        Ok(answer) => (StatusCode::OK, abi::encode(&answer)).into_response(),
        Err(refusal) => (StatusCode::BAD_REQUEST, abi::encode(&refusal)).into_response(),
    }
}

async fn egress_set(State(operated): State<Arc<Operated>>, body: Bytes) -> Response {
    match operated.set(&body).await {
        Ok(plan) => (StatusCode::OK, abi::encode(&plan)).into_response(),
        Err(refusal) => (StatusCode::BAD_REQUEST, abi::encode(&refusal)).into_response(),
    }
}

enum Signer {
    Node,
    Operator,
    Granted(Vec<u8>),
    Other(Vec<u8>),
}

struct Signed {
    signer: Signer,
    payload: Vec<u8>,
    block_time_ms: u64,
}

fn refusal(refused: Refused) -> Refusal {
    Refusal::new(refused.reason(), refused.to_string())
}

impl Operated {
    async fn signed(
        &self,
        body: &[u8],
        target: &str,
        what: &str,
    ) -> std::result::Result<Signed, Refusal> {
        let status = self.client.status().await.map_err(|error| {
            let sentence = format!("this halo node's network did not answer: {error}");
            Refusal::new(reason::WRONG_STATE, sentence)
        })?;
        let submission = chain_frame::frame::verify(body, status.network.as_bytes())?;
        let addressed = submission.target == target;
        if !addressed {
            return Err(Refusal::new(
                reason::INVALID_INPUT,
                format!("{what} is addressed to {target}"),
            ));
        }
        let signer = self.signer(&submission.signer)?;
        self.take(&submission, status.height)?;
        Ok(Signed {
            signer,
            payload: submission.payload,
            block_time_ms: status.block_time_ms,
        })
    }

    fn signer(&self, key: &[u8]) -> std::result::Result<Signer, Refusal> {
        if key == self.node.as_slice() {
            return Ok(Signer::Node);
        }
        let unread = |error: std::io::Error| {
            let sentence =
                format!("the workspace's operator or egress-grants does not read: {error}");
            Refusal::new(reason::CORRUPT, sentence)
        };
        let operator = self.station.operator().map_err(unread)?;
        if operator.as_deref() == Some(key) {
            return Ok(Signer::Operator);
        }
        let grants = self.station.grants().map_err(unread)?;
        match grants.iter().any(|grant| grant.as_slice() == key) {
            true => Ok(Signer::Granted(key.to_vec())),
            false => Ok(Signer::Other(key.to_vec())),
        }
    }

    async fn member(&self, key: Vec<u8>) -> std::result::Result<Asker, Refusal> {
        if !self.station.accounts().members_add() {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "the node's model accounts take asks signed by the node's own key or its operator's: its operator has not let members add accounts",
            ));
        }
        let asked = abi::encode(&identity::Query::OfKey { key });
        let unanswered = |error: node_client::Error| {
            let sentence =
                format!("this halo node's network did not say whose key signed the ask: {error}");
            Refusal::new(reason::WRONG_STATE, sentence)
        };
        let answer = self
            .client
            .ask(Layer::Confirmed, "identity", asked)
            .await
            .map_err(unanswered)?;
        match abi::decode(&answer)? {
            identity::Reply::Number(Some(account)) => Ok(Asker::Member(account)),
            identity::Reply::Number(None) => Err(Refusal::new(
                reason::UNAUTHORIZED,
                "the key that signed the ask acts as no account of this network",
            )),
            _ => Err(Refusal::new(
                reason::CORRUPT,
                "identity answered whose key it is with something else",
            )),
        }
    }

    async fn set(&self, body: &[u8]) -> std::result::Result<EgressPlan, Refusal> {
        let signed = self.signed(body, EGRESS, "an egress set").await?;
        if let Signer::Other(_) = signed.signer {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "an egress set is signed by the node's own key, its operator's or a key egress-grants lists",
            ));
        }
        let asked: EgressSet = abi::decode(&signed.payload)?;
        let found = withheld(&asked.text).map_err(refusal)?;
        let kept_back = found.into_iter().find(|kept| match kept {
            Withheld::Secrets { .. } => true,
            Withheld::Private => !matches!(signed.signer, Signer::Node),
        });
        if let Some(kept) = kept_back {
            return Err(Refusal::new(kept.reason(), kept.to_string()));
        }
        let planned = self.station.plan(asked.text).map_err(refusal)?;
        let wait = abi::role::egress::DEFAULT_WAIT * signed.block_time_ms;
        let reach = planned.reach(std::time::Duration::from_millis(wait)).await;
        let tally = match asked.dry {
            true => planned.tally,
            false => self.station.put(planned).map_err(refusal)?,
        };
        Ok(EgressPlan {
            served: tally.served as u64,
            added: tally.added as u64,
            removed: tally.removed as u64,
            changed: tally.changed as u64,
            reach,
        })
    }

    async fn asked(&self, body: &[u8]) -> std::result::Result<AccountsAnswer, Refusal> {
        let signed = self
            .signed(body, MODEL_ACCOUNTS, "a model accounts ask")
            .await?;
        let asker = match signed.signer {
            Signer::Node | Signer::Operator => Asker::Operator,
            Signer::Granted(key) | Signer::Other(key) => self.member(key).await?,
        };
        let asked: AccountsAsk = abi::decode(&signed.payload)?;
        let local = matches!(asked, AccountsAsk::LocalTools { .. });
        if local && asker != Asker::Operator {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "only the node's operator sets the tools it serves",
            ));
        }
        if let AccountsAsk::LocalTools {
            service,
            dir,
            manager,
            agents,
        } = asked
        {
            return self.local_tools(service, dir, manager, agents).await;
        }
        crate::egress::accounts::answer(&self.station, asker, asked).await
    }

    async fn local_tools(
        &self,
        service: String,
        dir: Option<String>,
        manager: u64,
        agents: Vec<u64>,
    ) -> std::result::Result<AccountsAnswer, Refusal> {
        let settings = dir.map(|dir| Settings {
            dir: dir.into(),
            manager,
            agents,
        });
        let unfoldered = settings.as_ref().filter(|settings| !settings.dir.is_dir());
        if let Some(settings) = unfoldered {
            return Err(Refusal::new(
                reason::INVALID_INPUT,
                format!(
                    "{} is not a folder on this computer",
                    settings.dir.display()
                ),
            ));
        }
        let served = settings.as_ref().map(|_| service.clone());
        self.station
            .set_local(&service, settings.as_ref())
            .await
            .map_err(|error| Refusal::new(reason::INVALID_INPUT, error))?;
        Ok(AccountsAnswer::LocalTools { service: served })
    }

    fn take(&self, submission: &Submission, height: u64) -> std::result::Result<(), Refusal> {
        let next = height.saturating_add(1);
        let anchored = submission.anchor.anchors(next);
        if !anchored {
            return Err(Refusal::new(
                reason::ANCHOR,
                format!(
                    "the frame's anchor is not one of the {ANCHOR_WINDOW} blocks before block {next}"
                ),
            ));
        }
        let mut taken = self.taken.lock().unwrap_or_else(PoisonError::into_inner);
        taken.retain(|_, anchored_at| next.saturating_sub(*anchored_at) <= ANCHOR_WINDOW);
        let again = taken
            .insert(submission.id(), submission.anchor.height)
            .is_some();
        if again {
            return Err(Refusal::new(
                reason::DUPLICATE,
                "this halo node took this ask already",
            ));
        }
        Ok(())
    }
}
