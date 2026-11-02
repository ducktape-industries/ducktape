//! A halo node's own HTTP: its web app, and the model accounts it keeps for its operator, each ask
//! a frame the operator or the node signed for its network, anchored near its tip, taken once.
use std::collections::HashMap;
use std::future::IntoFuture as _;
use std::sync::{Arc, Mutex, PoisonError};

use abi::{Refusal, reason};
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use commonware_cryptography::Signer as _;
use host::{ANCHOR_WINDOW, Submission, SubmissionId};

use crate::egress::Station;
use crate::wire::{AccountsAnswer, AccountsAsk, MODEL_ACCOUNTS, route};
use crate::{Client, Error, Result, Workspace};

struct Operated {
    station: Arc<Station>,
    client: Client,
    node: Vec<u8>,
    taken: Mutex<HashMap<SubmissionId, u64>>,
}

pub async fn run_halo_node<E: commonware_runtime::Metrics>(
    context: &E,
    workspace: Workspace,
    http: std::net::TcpListener,
    udp: std::net::UdpSocket,
) -> Result<()> {
    let Some(halo_node) = workspace.halo_node()? else {
        return Err(Error::Setup(
            "this workspace joined no network as a halo node".to_owned(),
        ));
    };
    let relay_key = hex::decode(&halo_node.relay_key)
        .map_err(|error| Error::Setup(format!("halo-node.toml's relay_key: {error}")))?;
    let key = workspace.identity()?;
    let node = key.public_key().as_ref().to_vec();
    let page = crate::page::service(workspace.dir());
    let source = Client::new(halo_node.source.clone());
    let upstream = crate::egress::lane::Upstream::of(&workspace, &source)?;
    let station = Arc::new(Station::open(workspace)?);
    let operated = Arc::new(Operated {
        station: station.clone(),
        client: Client::new(halo_node.source.clone()),
        node,
        taken: Mutex::new(HashMap::new()),
    });
    http.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(http)?;
    let app = Router::new()
        .route(route::MODEL_ACCOUNTS, post(model_accounts))
        .route(route::SETUP, post(set_up_already))
        .fallback_service(page)
        .with_state(operated)
        .layer(crate::server::cors());
    let serving = axum::serve(listener, app).into_future();
    let relaying = crate::egress::lane::serve_as_halo_node(
        context,
        key,
        station,
        upstream,
        udp,
        &relay_key,
        halo_node.relay_halo,
    );
    tokio::select! {
        served = serving => served.map_err(Error::from),
        relayed = relaying => relayed,
    }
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

impl Operated {
    async fn asked(&self, body: &[u8]) -> std::result::Result<AccountsAnswer, Refusal> {
        let status = self.client.status().await.map_err(|error| {
            let sentence = format!("this halo node's network did not answer: {error}");
            Refusal::new(reason::WRONG_STATE, sentence)
        })?;
        let submission = node::verify(body, status.network.as_bytes())?;
        let addressed = submission.target == MODEL_ACCOUNTS;
        if !addressed {
            return Err(Refusal::new(
                reason::INVALID_INPUT,
                format!("a model accounts ask is addressed to {MODEL_ACCOUNTS}"),
            ));
        }
        let operator = self.station.operator().map_err(|error| {
            let sentence = format!("the workspace's operator does not read: {error}");
            Refusal::new(reason::CORRUPT, sentence)
        })?;
        let by_the_node = submission.signer == self.node;
        let by_the_operator = operator.as_deref() == Some(submission.signer.as_slice());
        let ours = by_the_node || by_the_operator;
        if !ours {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "the node's model accounts take asks signed by the node's own key or its operator's",
            ));
        }
        self.take(&submission, status.height)?;
        let asked: AccountsAsk = abi::decode(&submission.payload)?;
        crate::egress::accounts::answer(&self.station, asked).await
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
