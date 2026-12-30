// One RPC request's context, built by the server before routing: who asks, and the handles a handler
// may use. Handlers see the node only through it, in its asker's turns. It keeps no view, since one keeps
// on the disk all that blocks replace: a handler takes the newest where it reads, never where it waits.

use std::sync::Arc;

use abi::{ProgramId, Refusal};
use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use node::{Checked, Preconfirm, Source, Taken};

use crate::changes::{Subscription, Watched};
use crate::query::VerifiedAsk;
use crate::turns::{Asker, Party};
use crate::view::{Newest, View};
use crate::wire::{
    BlockAsk, Blocks, FactsAsk, FactsPage, Finalized, Located, Network, Page, TxAsk, TxEnd,
    TxEndAsk, TxFind, TxFound, TxPage, TxRange, activity,
};
use crate::{Context, Daemon, Error, Result};

pub(crate) struct Ctx<E: Context> {
    daemon: Arc<Daemon<E>>,
    asker: Asker,
}

impl<E: Context> Clone for Ctx<E> {
    fn clone(&self) -> Self {
        Ctx {
            daemon: self.daemon.clone(),
            asker: self.asker.clone(),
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
        parts: &mut Parts,
        daemon: &Arc<Daemon<E>>,
    ) -> std::result::Result<Self, Stopped> {
        let asker = crate::turns::asker(parts, &daemon.turns);
        Ctx::of(daemon, asker).map_err(Stopped)
    }
}

/// An answered query was fresh, so whoever signed it asks here now.
fn told<T>(
    answer: std::result::Result<T, Refusal>,
    asker: &Asker,
) -> std::result::Result<T, Refusal> {
    if answer.is_ok() {
        asker.recognised();
    }
    answer
}

/// What the pool is told a client's frame is. An account's own is never asked about.
async fn source_of<E: Context>(
    daemon: &Daemon<E>,
    asker: &Asker,
    checked: &Checked,
) -> Result<Source> {
    if let Party::Account(_) = asker.party().await? {
        return Ok(Source::Client);
    }
    let signer = checked.submission().signer.clone();
    let outside = crate::readers::is_outside(asker, daemon.newest()?, signer, daemon.now());
    Ok(match outside.await? {
        true => Source::Outside,
        false => Source::Client,
    })
}

impl<E: Context> Ctx<E> {
    pub(crate) fn of(daemon: &Arc<Daemon<E>>, asker: Asker) -> Result<Ctx<E>> {
        daemon.view().map(drop)?;
        Ok(Ctx {
            daemon: daemon.clone(),
            asker,
        })
    }

    pub(crate) fn asked_by(self, asker: Asker) -> Ctx<E> {
        Ctx { asker, ..self }
    }

    pub(crate) fn asker(&self) -> &Asker {
        &self.asker
    }

    /// What the daemon reads for this request, in its asker's turn.
    async fn reading<T, R>(&self, read: impl FnOnce(Arc<Daemon<E>>) -> R) -> Result<T>
    where
        T: Send + 'static,
        R: Future<Output = Result<T>> + Send + 'static,
    {
        self.asker.work(read(self.daemon.clone())).await?
    }

    /// The same, for a read that keeps its thread until it is done.
    async fn reading_through<T: Send + 'static>(
        &self,
        read: impl AsyncFnOnce(Arc<Daemon<E>>) -> T + Send + 'static,
    ) -> Result<T> {
        let daemon = self.daemon.clone();
        let through = move || tokio::runtime::Handle::current().block_on(read(daemon));
        self.asker.offload(through).await
    }

    pub(crate) fn view(&self) -> Result<Arc<View<E>>> {
        self.daemon.view()
    }

    /// The first height from which this node holds every block through `tip`, where it keeps any.
    pub(crate) fn blocks_from(&self, tip: u64) -> Option<u64> {
        let held = self.daemon.held.as_ref()?;
        Some(held.whole_from(tip))
    }

    pub(crate) fn newest(&self) -> Result<Newest<E>> {
        self.daemon.newest()
    }

    pub(crate) fn fresh(
        &self,
        submission: &host::Submission,
    ) -> Result<std::result::Result<(), Refusal>> {
        Ok(self
            .view()?
            .source()
            .fresh(submission.anchor, &submission.id())?)
    }

    pub(crate) async fn proven(
        &self,
        frame: bytes::Bytes,
    ) -> Result<std::result::Result<(host::Submission, Asker), Refusal>> {
        let asker = self.asker.asks(frame.len());
        let check = |frame: bytes::Bytes, network: &[u8]| node::verify(&frame, network);
        self.daemon.proven(&asker, frame, check).await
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
        frame: bytes::Bytes,
        preconfirm: Preconfirm,
    ) -> Result<std::result::Result<Taken, Refusal>> {
        let frame = self.daemon.arrived.keep(frame);
        let admissible = |frame: bytes::Bytes, network: &[u8]| node::admissible(frame, network);
        let proven = self.daemon.proven(&self.asker, frame, admissible);
        let (checked, asker) = match proven.await? {
            Ok(proven) => proven,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if !self.takes(&asker, &checked.submission().target)? {
            return Ok(Err(crate::readers::introduced()));
        }
        self.daemon
            .current
            .for_anchor(
                self.tips(),
                &self.daemon.finalized,
                checked.submission().anchor.height,
            )
            .await?;
        let source = source_of(&self.daemon, &asker, &checked).await?;
        let daemon = self.daemon.clone();
        let taking =
            move |from| async move { daemon.take(checked, from, source, preconfirm).await };
        asker.submit(taking).await?
    }

    /// Whether a frame to `target` goes on: of whoever an introducer led here only one that may let a key
    /// in does.
    fn takes(&self, asker: &Asker, target: &str) -> Result<bool> {
        if !asker.introduced() {
            return Ok(true);
        }
        let view = self.view()?;
        Ok(crate::readers::lets_a_key_in(&view, target))
    }

    async fn verified(
        &self,
        ask: crate::wire::Ask,
    ) -> Result<std::result::Result<(VerifiedAsk, Asker), Refusal>> {
        let frame = match ask {
            crate::wire::Ask::Signed(frame) => frame,
            crate::wire::Ask::Unsigned { target, payload } => {
                let asked = VerifiedAsk::Unsigned { target, payload };
                return Ok(Ok((asked, self.asker.clone())));
            }
        };
        let check = |frame: bytes::Bytes, network: &[u8]| node::verify_query(&frame, network);
        let proven = self.daemon.proven(&self.asker, frame.into(), check).await?;
        Ok(proven.map(|(submission, asker)| (VerifiedAsk::Signed(submission), asker)))
    }

    pub(crate) async fn query(
        &self,
        query: crate::wire::Query,
    ) -> Result<std::result::Result<(ProgramId, host::Queried), Refusal>> {
        let (asked, asker) = match self.verified(query.ask).await? {
            Ok(verified) => verified,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let (blobs, layer) = (&self.daemon.blobs, query.layer);
        let now = || self.now();
        let answering = crate::query::answer(blobs, self.daemon.chain(), layer, asked, &asker, now);
        Ok(told(answering.await?, &asker))
    }

    pub(crate) async fn scan(
        &self,
        query: crate::wire::Query,
    ) -> Result<std::result::Result<Vec<abi::Entry>, Refusal>> {
        let (asked, asker) = match self.verified(query.ask).await? {
            Ok(verified) => verified,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let at = crate::query::At::Newest(self.daemon.chain());
        let scanning = crate::query::scan(at, query.layer, asked, &asker, || self.now());
        Ok(told(scanning.await?, &asker))
    }

    pub(crate) async fn pin(&self) -> PinAnswer<E> {
        let view = self.view()?;
        let height = view.tip().height;
        self.pinned(height, crate::view::Held::Head(view)).await
    }

    /// It waits for the floor outside its asker's turn and holds no view meanwhile.
    pub(crate) async fn pin_close(&self, floor: Option<u64>) -> PinAnswer<E> {
        let tip = self.view()?.tip().height;
        let Some(close) = self.daemon.crosspond.reaching(floor, tip).await else {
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
        let head = self.reading(move |daemon| async move { daemon.head(height).await });
        let Some(head) = head.await? else {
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
        let crate::wire::Query { layer, ask } = scan.query;
        let (asked, asker) = match self.verified(ask).await? {
            Ok(verified) => verified,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let chain = self.daemon.chain();
        let at = crate::query::At::Pinned { chain, view };
        let scanning = crate::query::scan(at, layer, asked, &asker, || self.now());
        Ok(told(scanning.await?, &asker))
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

    pub(crate) async fn sync(
        &self,
        request: statesync::Request,
        form: statesync::Form,
    ) -> Result<statesync::Response> {
        let served = async move |daemon: Arc<Daemon<E>>| daemon.sync(request, form).await;
        self.reading_through(served).await?
    }

    pub(crate) async fn held_head(&self) -> Result<(statesync::Response, crate::HeldHead)> {
        let held = async move |daemon: Arc<Daemon<E>>| daemon.held_head().await;
        self.reading_through(held).await?
    }

    pub(crate) fn tips(&self) -> tokio::sync::watch::Receiver<u64> {
        self.daemon.tips.subscribe()
    }

    pub(crate) async fn network(&self) -> Result<Network> {
        self.reading(|daemon| async move { daemon.network().await })
            .await
    }

    pub(crate) async fn traffic(
        &self,
        ask: crate::wire::traffic::Ask,
    ) -> Result<std::result::Result<crate::wire::traffic::Page, Refusal>> {
        self.reading(|daemon| async move { daemon.traffic(ask).await })
            .await
    }

    pub(crate) async fn storage(
        &self,
        ask: crate::wire::storage::Ask,
    ) -> Result<crate::wire::storage::Page> {
        self.reading(|daemon| async move { daemon.storage(ask).await })
            .await
    }

    pub(crate) async fn blocks(&self, page: Blocks) -> Result<Page> {
        self.reading(|daemon| async move { daemon.blocks(page).await })
            .await
    }

    pub(crate) async fn block(&self, ask: BlockAsk) -> Result<Option<Finalized>> {
        self.reading(|daemon| async move { daemon.block(ask).await })
            .await
    }

    pub(crate) async fn block_facts(&self, ask: FactsAsk) -> Result<FactsPage> {
        self.reading(|daemon| async move { daemon.block_facts(ask).await })
            .await
    }

    pub(crate) async fn txs(&self, range: TxRange) -> Result<TxPage> {
        self.reading(|daemon| async move { daemon.txs(range).await })
            .await
    }

    pub(crate) async fn tx(&self, ask: TxAsk) -> Result<Option<Located>> {
        self.reading(|daemon| async move { daemon.tx(ask).await })
            .await
    }

    pub(crate) async fn tx_find(&self, ask: TxFind) -> Result<TxFound> {
        self.reading(|daemon| async move { daemon.tx_find(ask).await })
            .await
    }

    pub(crate) async fn tx_end(&self, ask: TxEndAsk) -> Result<Option<TxEnd>> {
        self.reading(|daemon| async move { daemon.tx_end(ask).await })
            .await
    }

    pub(crate) async fn activity(
        &self,
        query: activity::Query,
    ) -> Result<std::result::Result<activity::Reply, Refusal>> {
        let reads = self.daemon.activity.reads();
        self.asker.offload(move || reads.read(query)).await?
    }

    pub(crate) fn blobs(&self) -> &blob::service::Service {
        &self.daemon.blobs
    }

    pub(crate) async fn admit_hold(
        &self,
        frame: bytes::Bytes,
    ) -> Result<std::result::Result<crate::retain::Admitted, Refusal>> {
        self.daemon.admit_hold(&self.asker, frame).await
    }

    pub(crate) async fn prove(
        &self,
        asked: light::Prove,
    ) -> Result<std::result::Result<light::Proved, crate::crosspond::Unbuilt>> {
        let view = self.view()?;
        let proved = async move |daemon: Arc<Daemon<E>>| {
            let served = view.sync();
            let close = daemon.crosspond.newest();
            let closed = close.as_ref().map_or(served, |close| close.view.sync());
            let log = |program: &str| served.log(program, closed);
            let place_of = |program: &str| view.source().place_of(program);
            crate::crosspond::rows(&daemon.crosspond, &log, &place_of, asked).await
        };
        self.reading_through(proved).await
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
        let Some(place) = self.view()?.source().place_of(&program) else {
            return Ok(Err(crate::crosspond::Unbuilt::Unserved(program)));
        };
        let changes = |daemon: Arc<Daemon<E>>| async move {
            let history = &daemon.history;
            history.changes(place, after, limit).await
        };
        self.reading(changes).await
    }

    pub(crate) async fn kept_changes(
        &self,
        asked: crate::wire::KeptAfter,
    ) -> Result<crate::wire::KeptChanges> {
        let crate::wire::KeptAfter { after, limit } = asked;
        let kept = |daemon: Arc<Daemon<E>>| async move {
            let history = &daemon.history;
            history.kept_changes(after, limit).await
        };
        self.reading(kept).await
    }

    pub(crate) async fn prove_pinned(
        &self,
        asked: crate::wire::PinnedProve,
    ) -> Result<PinnedProof> {
        let close = match self.daemon.current.pins.close(asked.pin) {
            Ok(close) => close,
            Err(unheld) => return Ok(Err(unheld)),
        };
        let view = self.view()?;
        let proved = async move |_: Arc<Daemon<E>>| {
            let log = |program: &str| view.sync().log(program, close.view.sync());
            let place_of = |program: &str| close.view.source().place_of(program);
            let (closed, opened) = (&close.closed, &close.opened);
            crate::crosspond::rows_at(closed, opened, &log, &place_of, asked.prove).await
        };
        self.reading_through(proved).await.map(Ok)
    }

    pub(crate) fn logs(&self) -> Vec<String> {
        self.daemon.logs.lines()
    }

    pub(crate) async fn slow_blocks(
        &self,
        ask: crate::wire::tells::SlowBlocksAsk,
    ) -> Result<crate::wire::tells::SlowBlocksPage> {
        self.reading(|daemon| async move { daemon.slow_blocks(&ask) })
            .await
    }

    pub(crate) async fn health(
        &self,
        asked: crate::health::Asked,
    ) -> Result<std::result::Result<crate::health::Health, String>> {
        self.reading(|daemon| async move { daemon.health(asked).await })
            .await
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
        self.asker.offload(move || daemon.context.encode()).await
    }

    pub(crate) fn subscribe(self, program: ProgramId, keys: bool) -> Subscription {
        let connection = self.asker.connection();
        self.daemon.subscribe(program, keys, connection)
    }

    pub(crate) fn watch(
        self,
        writing: Arc<crate::changes::Writing>,
        keys: bool,
        watched: Watched,
        follow: crate::standing::Follow,
    ) -> crate::standing::Watching<E> {
        let program = follow.program.clone();
        let changes = self.daemon.changes.over(self.asker.connection());
        crate::standing::Watching {
            pull: changes.pull_on(writing, program, keys, watched),
            daemon: self.daemon,
            follow,
            asker: self.asker,
        }
    }

    pub(crate) fn subscribe_heads(self) -> Subscription {
        self.daemon.subscribe_heads(self.asker.connection())
    }

    pub(crate) fn mesh(self) -> crate::link::Carrying {
        self.daemon.mesh.clone()
    }

    pub(crate) fn live(self) -> Arc<crate::live::Relay<E>> {
        self.daemon.live.clone()
    }

    pub(crate) fn halo(self) -> Arc<halo::Halo> {
        self.daemon.halo.clone()
    }

    pub(crate) fn answered(&self, answered: crate::server::Answered) {
        let _ = self.daemon.answered.send(answered);
    }

    pub(crate) fn holds_ended(&self) -> Arc<std::sync::atomic::AtomicU64> {
        self.daemon.holds_ended.clone()
    }

    pub(crate) async fn snapshot(&self) -> Option<crate::snapshot::Held> {
        self.daemon.snapshots.lent().await
    }

    pub(crate) fn live_port(&self) -> Option<u16> {
        self.daemon.live.port()
    }

    pub(crate) async fn access(&self, after: Option<u64>) -> String {
        let daemon = &self.daemon;
        let held = daemon.introducers.listed();
        crate::access::answered(&daemon.key, &daemon.descriptor.network, held, after).await
    }

    pub(crate) fn card(&self) -> std::result::Result<finding::Signed, Refusal> {
        let card = self.daemon.card()?;
        Ok(card.sign(&self.daemon.key))
    }

    pub(crate) async fn found_since(
        &self,
        set: light::SetDigest,
    ) -> Result<std::result::Result<finding::Found, Refusal>> {
        self.reading(move |daemon| async move { daemon.found_since(set).await })
            .await
    }

    pub(crate) async fn brings(
        &self,
        offered: &finding::Offered,
    ) -> std::result::Result<crate::wire::Introduced, Refusal> {
        self.daemon.brings(offered).await
    }

    pub(crate) fn whereabouts(&self) -> crate::wire::Whereabouts {
        let written = |at: Vec<std::net::SocketAddr>| -> Vec<String> {
            at.iter().map(ToString::to_string).collect()
        };
        let halo::Here { inside, outside } = self.daemon.halo.here();
        crate::wire::Whereabouts {
            computer: self.daemon.identity.clone(),
            inside: written(inside),
            outside: written(outside),
        }
    }

    pub(crate) fn halo_self(&self) -> crate::wire::HaloSelf {
        self.daemon.halo_self.borrow().clone()
    }

    pub(crate) fn halo_door(&self) -> Option<&crate::door::Told> {
        self.daemon.halo_door.as_ref()
    }

    pub(crate) fn node_halo(&self) -> tokio::sync::watch::Receiver<crate::node_halo::NodeHalo> {
        self.daemon.node_halo.subscribe()
    }
}

pub(crate) type PinAnswer<E> =
    Result<std::result::Result<(crate::view::Pinning<E>, crate::wire::Head), Refusal>>;

pub(crate) type PinnedProof =
    std::result::Result<std::result::Result<light::Proved, crate::crosspond::Unbuilt>, Refusal>;
