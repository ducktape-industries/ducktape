// One RPC request's context, built by the server before routing: the newest view, taken once, and
// the handles a handler may use. Handlers see the node only through it, or through an `UnreadCtx`,
// which takes no view until its handler asks for one.

use std::convert::Infallible;
use std::sync::Arc;

use abi::{ProgramId, Refusal};
use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use node::{Preconfirm, Source, Taken};

use crate::changes::{Subscription, Watched};
use crate::view::View;
use crate::wire::{
    BlockAsk, Blocks, FactsAsk, FactsPage, Finalized, Located, Network, Page, TxAsk, TxFind,
    TxFound, TxPage, TxRange, activity,
};
use crate::{Context, Daemon, Error, Result};

pub(crate) struct Ctx<E: Context> {
    view: Arc<View<E>>,
    daemon: Arc<Daemon<E>>,
}

impl<E: Context> Clone for Ctx<E> {
    fn clone(&self) -> Self {
        Ctx {
            view: self.view.clone(),
            daemon: self.daemon.clone(),
        }
    }
}

pub(crate) struct Stopped(Error);

impl IntoResponse for Stopped {
    fn into_response(self) -> Response {
        (StatusCode::INTERNAL_SERVER_ERROR, self.0.to_string()).into_response()
    }
}

impl<E: Context> FromRequestParts<Arc<Daemon<E>>> for Ctx<E> {
    type Rejection = Stopped;

    async fn from_request_parts(
        _: &mut Parts,
        daemon: &Arc<Daemon<E>>,
    ) -> std::result::Result<Self, Stopped> {
        Ctx::of(daemon).map_err(Stopped)
    }
}

/// The context of a request that has read nothing of this node's state yet, and keeps none of it: an
/// upload comes in as slowly as its sender likes.
pub(crate) struct UnreadCtx<E: Context>(Arc<Daemon<E>>);

impl<E: Context> FromRequestParts<Arc<Daemon<E>>> for UnreadCtx<E> {
    type Rejection = Infallible;

    async fn from_request_parts(
        _: &mut Parts,
        daemon: &Arc<Daemon<E>>,
    ) -> std::result::Result<Self, Infallible> {
        Ok(UnreadCtx(daemon.clone()))
    }
}

impl<E: Context> UnreadCtx<E> {
    pub(crate) fn read(&self) -> Result<Ctx<E>> {
        Ctx::of(&self.0)
    }

    pub(crate) fn blobs(&self) -> &blob::service::Service {
        &self.0.blobs
    }

    pub(crate) fn catalog(&self) -> &crate::catalog::online::Online {
        &self.0.catalog
    }

    pub(crate) fn answered(&self, answered: crate::server::Answered) {
        let _ = self.0.answered.send(answered);
    }
}

impl<E: Context> Ctx<E> {
    pub(crate) fn of(daemon: &Arc<Daemon<E>>) -> Result<Ctx<E>> {
        let view = daemon.view()?;
        Ok(Ctx {
            view,
            daemon: daemon.clone(),
        })
    }

    pub(crate) fn view(&self) -> &Arc<View<E>> {
        &self.view
    }

    pub(crate) fn consent(
        &self,
        asked: &crate::wire::ConsentAsk,
    ) -> std::result::Result<crate::wire::Consented, abi::Refusal> {
        let network = &self.daemon.descriptor.network;
        Ok(crate::server::consented(&self.daemon.key, network, asked))
    }

    pub(crate) fn catalog(&self) -> &crate::catalog::online::Online {
        &self.daemon.catalog
    }

    pub(crate) fn network_id(&self) -> Vec<u8> {
        self.daemon.descriptor.id()
    }

    pub(crate) fn identity(&self) -> &[u8] {
        &self.daemon.identity
    }

    pub(crate) fn now(&self) -> u64 {
        self.daemon.now()
    }

    pub(crate) async fn submit(
        &self,
        frame: Vec<u8>,
        preconfirm: Preconfirm,
    ) -> Result<std::result::Result<Taken, Refusal>> {
        let checked = match self.daemon.admit(frame.into()).await? {
            Ok(checked) => checked,
            Err(refusal) => return Ok(Err(refusal)),
        };
        self.daemon
            .current
            .for_anchor(
                self.tips(),
                &self.daemon.finalized,
                checked.submission().anchor.height,
            )
            .await?;
        self.daemon.take(checked, Source::Client, preconfirm).await
    }

    pub(crate) async fn query(
        &self,
        query: crate::wire::Query,
    ) -> Result<std::result::Result<(ProgramId, host::Queried), Refusal>> {
        crate::query::answer(
            &self.daemon.current,
            self.tips(),
            &self.daemon.finalized,
            query,
            self.network_id(),
            || self.now(),
        )
        .await
    }

    pub(crate) async fn scan(
        &self,
        query: crate::wire::Query,
    ) -> Result<std::result::Result<Vec<abi::Entry>, Refusal>> {
        crate::query::scan(
            &self.daemon.current,
            self.tips(),
            &self.daemon.finalized,
            query,
            self.network_id(),
            || self.now(),
        )
        .await
    }

    pub(crate) async fn pin(&self) -> PinAnswer<E> {
        let height = self.view.tip().height;
        let held = crate::view::Held::Head(self.view.clone());
        self.pinned(height, held).await
    }

    pub(crate) async fn pin_close(&self) -> PinAnswer<E> {
        let Some(close) = self.daemon.crosspond.newest() else {
            let unstamped = "this node holds no close a later block stamped since it started";
            return Ok(Err(Refusal::new(
                abi::reason::NOT_YET,
                unstamped.to_owned(),
            )));
        };
        let height = close.closed.height;
        self.pinned(height, crate::view::Held::Close(close)).await
    }

    async fn pinned(&self, height: u64, held: crate::view::Held<E>) -> PinAnswer<E> {
        let Some(head) = self.daemon.head(height).await? else {
            let unkept = format!("this node keeps no block at {height}, the height its reads see");
            return Ok(Err(Refusal::new(abi::reason::NOT_FOUND, unkept)));
        };
        let pin = rand_core::Rng::next_u64(&mut self.daemon.context.child("pin"));
        let pinning = self.daemon.current.pins.pin(pin, held);
        Ok(Ok((pinning, head)))
    }

    pub(crate) async fn scan_pinned(
        &self,
        scan: crate::wire::PinnedScan,
    ) -> Result<std::result::Result<Vec<abi::Entry>, Refusal>> {
        let view = match self.daemon.current.pins.view(scan.pin) {
            Ok(view) => view,
            Err(unheld) => return Ok(Err(unheld)),
        };
        crate::query::scan_pinned(
            &self.daemon.current,
            self.tips(),
            &self.daemon.finalized,
            view,
            scan.query,
            self.network_id(),
            || self.now(),
        )
        .await
    }

    pub(crate) async fn play(
        &self,
        body: node::Body,
        preconfirm: Preconfirm,
    ) -> Result<std::result::Result<Taken, Refusal>> {
        self.daemon.play(body, preconfirm).await
    }

    pub(crate) async fn advance(&self, height: u64) -> Result<u64> {
        self.daemon.advance(height).await
    }

    pub(crate) async fn sync(&self, request: statesync::Request) -> Result<statesync::Response> {
        self.daemon.sync(request).await
    }

    pub(crate) async fn held_head(&self) -> Result<(statesync::Response, crate::HeldHead)> {
        self.daemon.held_head().await
    }

    pub(crate) fn tips(&self) -> tokio::sync::watch::Receiver<u64> {
        self.daemon.tips.subscribe()
    }

    pub(crate) async fn network(&self) -> Result<Network> {
        self.daemon.network().await
    }

    pub(crate) async fn traffic(
        &self,
        ask: crate::wire::traffic::Ask,
    ) -> Result<std::result::Result<crate::wire::traffic::Page, Refusal>> {
        self.daemon.traffic(ask).await
    }

    pub(crate) async fn storage(
        &self,
        ask: crate::wire::storage::Ask,
    ) -> Result<crate::wire::storage::Page> {
        self.daemon.storage(ask).await
    }

    pub(crate) async fn blocks(&self, page: Blocks) -> Result<Page> {
        self.daemon.blocks(page).await
    }

    pub(crate) async fn block(&self, ask: BlockAsk) -> Result<Option<Finalized>> {
        self.daemon.block(ask).await
    }

    pub(crate) async fn block_facts(&self, ask: FactsAsk) -> Result<FactsPage> {
        self.daemon.block_facts(ask).await
    }

    pub(crate) async fn txs(&self, range: TxRange) -> Result<TxPage> {
        self.daemon.txs(range).await
    }

    pub(crate) async fn tx(&self, ask: TxAsk) -> Result<Option<Located>> {
        self.daemon.tx(ask).await
    }

    pub(crate) async fn tx_find(&self, ask: TxFind) -> Result<TxFound> {
        self.daemon.tx_find(ask).await
    }

    pub(crate) async fn activity(
        &self,
        query: activity::Query,
    ) -> Result<std::result::Result<activity::Reply, Refusal>> {
        let reads = self.daemon.activity.reads();
        crate::offload(move || reads.read(query)).await?
    }

    pub(crate) fn blobs(&self) -> &blob::service::Service {
        &self.daemon.blobs
    }

    pub(crate) async fn admit_hold(
        &self,
        frame: &[u8],
    ) -> std::result::Result<crate::retain::Admitted, abi::Refusal> {
        self.daemon.admit_hold(frame).await
    }

    pub(crate) async fn prove(
        &self,
        asked: light::Prove,
    ) -> std::result::Result<light::Proved, crate::crosspond::Unbuilt> {
        let served = self.view.sync();
        let close = self.daemon.crosspond.newest();
        let closed = close.as_ref().map_or(served, |close| close.view.sync());
        let log = |program: &str| served.log(program, closed);
        let place_of = |program: &str| self.view.source().place_of(program);
        crate::crosspond::rows(&self.daemon.crosspond, &log, &place_of, asked).await
    }

    pub(crate) async fn prove_protocol(
        &self,
        at: crate::wire::ProtocolAt,
    ) -> Result<Option<crate::wire::ProtocolProof>> {
        if at.network != self.daemon.descriptor.network {
            return Ok(None);
        }
        self.daemon.history.protocol_at(at).await
    }

    pub(crate) async fn prove_changes(
        &self,
        asked: abi::prove::ProveChanges,
    ) -> Result<std::result::Result<abi::prove::Changes, crate::crosspond::Unbuilt>> {
        let abi::prove::ProveChanges {
            program,
            after,
            limit,
        } = asked;
        let Some(place) = self.view.source().place_of(&program) else {
            return Ok(Err(crate::crosspond::Unbuilt::Unserved(program)));
        };
        self.daemon.history.changes(place, after, limit).await
    }

    pub(crate) async fn prove_pinned(&self, asked: crate::wire::PinnedProve) -> PinnedProof {
        let close = self.daemon.current.pins.close(asked.pin)?;
        let log = |program: &str| self.view.sync().log(program, close.view.sync());
        let place_of = |program: &str| close.view.source().place_of(program);
        let (closed, opened) = (&close.closed, &close.opened);
        let proved = crate::crosspond::rows_at(closed, opened, &log, &place_of, asked.prove);
        Ok(proved.await)
    }

    pub(crate) fn logs(&self) -> Vec<String> {
        self.daemon.logs.lines()
    }

    pub(crate) async fn health(
        &self,
        since: Option<u64>,
    ) -> Result<std::result::Result<crate::health::Health, String>> {
        self.daemon.health(since).await
    }

    pub(crate) fn retune(&self, directives: &str) -> std::result::Result<(), String> {
        self.daemon.logs.retune(directives)
    }

    pub(crate) fn shut_down(&self) {
        node_home::stop_asked();
        self.daemon.shutdown.send_replace(true);
    }

    pub(crate) fn signs_as_node(&self, signer: &[u8]) -> bool {
        signer == self.daemon.identity.as_slice()
    }

    pub(crate) async fn metrics(self) -> Result<String> {
        let daemon = self.daemon;
        crate::offload(move || daemon.context.encode()).await
    }

    pub(crate) fn subscribe(self, program: ProgramId, keys: bool) -> Subscription {
        self.daemon.subscribe(program, keys)
    }

    pub(crate) fn watch(
        self,
        writing: Arc<crate::changes::Writing>,
        keys: bool,
        watched: Watched,
        follow: crate::standing::Follow,
    ) -> crate::standing::Watching<E> {
        let program = follow.program.clone();
        let changes = &self.daemon.changes;
        crate::standing::Watching {
            pull: changes.pull_on(writing, program, keys, watched),
            daemon: self.daemon,
            follow,
        }
    }

    pub(crate) fn subscribe_heads(self) -> Subscription {
        self.daemon.subscribe_heads()
    }

    pub(crate) fn mesh(self) -> std::net::SocketAddr {
        self.daemon.mesh
    }

    pub(crate) fn live(self) -> Arc<crate::live::Relay<E>> {
        self.daemon.live.clone()
    }

    pub(crate) fn halo(self) -> Arc<halo::Halo> {
        self.daemon.halo.clone()
    }

    pub(crate) fn queried(&self, queried: crate::census::Queried) {
        let _ = self.daemon.queried.send(queried);
    }

    pub(crate) fn holds_ended(&self) -> Arc<std::sync::atomic::AtomicU64> {
        self.daemon.holds_ended.clone()
    }

    pub(crate) fn snapshot(&self) -> Option<Arc<crate::snapshot::Kept>> {
        self.daemon.snapshot.load_full()
    }

    pub(crate) fn live_port(&self) -> Option<u16> {
        self.daemon.live.port()
    }

    pub(crate) async fn access(&self, after: Option<u64>) -> String {
        let daemon = &self.daemon;
        let held = daemon.coordinators.subscribe();
        crate::access::answered(&daemon.key, &daemon.descriptor.network, held, after).await
    }

    pub(crate) fn halo_self(&self) -> crate::wire::HaloSelf {
        self.daemon.halo_self.borrow().clone()
    }

    pub(crate) fn node_halo(&self) -> tokio::sync::watch::Receiver<crate::node_halo::NodeHalo> {
        self.daemon.node_halo.subscribe()
    }
}

pub(crate) type PinAnswer<E> =
    Result<std::result::Result<(crate::view::Pinning<E>, crate::wire::Head), Refusal>>;

pub(crate) type PinnedProof =
    std::result::Result<std::result::Result<light::Proved, crate::crosspond::Unbuilt>, Refusal>;
