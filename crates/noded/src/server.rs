mod coding;
mod session;
mod traffic;
pub(crate) use traffic::HttpLog;
pub use traffic::HttpTraffic;

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use abi::Receipt;
use abi::chain::Frame;
use abi::{BlobId, ProgramId, Refusal, reason, role};
use axum::Router;
use axum::body::{Body, Bytes, HttpBody as _};
use axum::extract::ws::{CloseFrame, Message, close_code};
use axum::extract::{FromRequest, MatchedPath, Path, RawQuery, Request};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Version};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::serve::ListenerExt as _;
use borsh::BorshSerialize;
use connections::Connections;
use connections::http::{Caller, Listening, Port, Socket, Upgrade};
use futures::pin_mut;
use futures::{SinkExt as _, StreamExt as _};
use http_body_util::{BodyExt as _, LengthLimitError, Limited};
use node::{BLOCK_BYTES, Preconfirm, Taken};
use statesync::Request as SyncRequest;

use crate::catalog::online::Framed;
use crate::changes::{self, Fanout, Newest, Published, Subscription, Watched, Writing};
use crate::ctx::{Ctx, Stopped};
use crate::readers::{Pass, Read as Reading};
use crate::snapshot::Parts;
use crate::spending::Spending;
use crate::standing::{Watching, reads_still, shared};
use crate::turns::Asker;
use crate::view::View;
use crate::wire::tells::{self, Tell};
use crate::wire::{
    Admin, BlockAsk, Blocks, CORE_KIND, CatalogAsk, ConsentAsk, Consented, CoreAsk, CoreOffer,
    CoreSource, FactsAsk, FactsPage, Finalized, Follow, Located, MissingAsk, MissingPage, Page,
    PartPut, Play, Query, SOCKET_PROTOCOL, SUBMIT_BODY_BYTES, Submit, Submitted, TxAsk, TxEnd,
    TxEndAsk, TxFind, TxFound, TxPage, TxRange, Writes, route,
};
use crate::{Context, Daemon};

const SUBMIT_BYTES: usize = BLOCK_BYTES;

pub(crate) struct Rpc(Option<tokio::runtime::Runtime>);

impl Rpc {
    pub(crate) fn start<E: Context>(
        daemon: Arc<Daemon<E>>,
        listener: std::net::TcpListener,
        fanout: Fanout<E>,
        answers: tokio::sync::mpsc::UnboundedReceiver<Answered>,
        queries: tokio::sync::mpsc::UnboundedReceiver<crate::census::Queried>,
        blocks: tokio::sync::mpsc::UnboundedReceiver<crate::work::Block>,
        rpc_cpus: Option<Vec<usize>>,
    ) -> crate::Result<Rpc> {
        let pinned = rpc_cpus.is_some();
        let cpus = match rpc_cpus {
            Some(cpus) => cpus,
            None => node_home::cpus::usable()?,
        };
        let threads = cpus.len();
        let spending = daemon.spending.clone();
        let listed = node_home::CpuList::of(cpus.clone());
        tracing::info!(target: "ducktape::http", event = "rpc_cores", rpc = threads, cpus = %listed, pinned, "the rpc runtime runs beside the block threads");
        let cpus = Arc::new(cpus);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(threads)
            .thread_name("rpc")
            .on_thread_start(move || yielding(&cpus))
            .on_thread_park(move || spending.parks())
            .enable_all()
            .build()?;
        let paced = daemon.clone();
        let router = router(daemon.clone());
        runtime.spawn(slow_lines(
            move || paced.block_time(),
            answers,
            daemon.tips.subscribe(),
            daemon.holds_ended.clone(),
        ));
        runtime.spawn(crate::loans::bounded(
            daemon.loans.clone(),
            daemon.dir.clone(),
            daemon.tips.subscribe(),
        ));
        runtime.spawn(measuring(
            daemon.halo.connections().clone(),
            daemon.tips.subscribe(),
        ));
        runtime.spawn(changes::fan(fanout));
        runtime.spawn(crate::census::census(daemon.clone(), queries));
        runtime.spawn(crate::work::summed(daemon.clone(), blocks));
        for _ in 0..threads {
            let door = listener.try_clone()?;
            runtime.spawn(accepting(
                door,
                daemon.halo.connections().clone(),
                router.clone(),
                daemon.shutdown.subscribe(),
            ));
        }
        Ok(Rpc(Some(runtime)))
    }

    pub(crate) fn handle(&self) -> Option<tokio::runtime::Handle> {
        self.0.as_ref().map(|runtime| runtime.handle().clone())
    }
}

/// Measures what the computer has left at each block, since the node's own files and memory grow with
/// them.
async fn measuring(connections: Arc<Connections>, mut tips: tokio::sync::watch::Receiver<u64>) {
    while tips.changed().await.is_ok() {
        connections.measure();
    }
}

async fn accepting(
    door: std::net::TcpListener,
    connections: Arc<Connections>,
    router: Router,
    mut down: tokio::sync::watch::Receiver<bool>,
) {
    let listener = match crate::transport::served(door) {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!(target: "ducktape::http", %error, "the http server stopped");
            return;
        }
    };
    // any connection here may turn out to carry a member's link
    let listener = listener.tap_io(|stream| {
        if let Err(error) = crate::transport::prompt(stream) {
            tracing::debug!(target: "ducktape::http", %error, "a connection keeps its delay");
        }
    });
    let port = Port {
        listener,
        connections,
    };
    let served = axum::serve(
        Listening(port),
        router.into_make_service_with_connect_info::<Caller>(),
    )
    .with_graceful_shutdown(async move {
        let _ = down.wait_for(|down| *down).await;
    })
    .await;
    if let Err(error) = served {
        tracing::error!(target: "ducktape::http", %error, "the http server stopped");
    }
}

fn yielding(cpus: &[usize]) {
    lowest_priority();
    if let Err(error) = node_home::cpus::pin(cpus) {
        tracing::debug!(target: "ducktape::http", %error, "an rpc thread runs on every cpu");
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn lowest_priority() {
    const LOWEST: i32 = 19;
    let thread = rustix::thread::gettid();
    if let Err(error) = rustix::process::setpriority_process(Some(thread), LOWEST) {
        tracing::debug!(target: "ducktape::http", %error, "an rpc thread keeps its priority");
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn lowest_priority() {}

impl Drop for Rpc {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

pub(crate) struct Answered {
    route: String,
    spent: Duration,
}

#[derive(Default)]
struct Slowed {
    count: u64,
    max_ms: u64,
    slowest: String,
}

impl Slowed {
    fn observe(&mut self, answered: Answered, slow: Duration) {
        if answered.spent <= slow {
            return;
        }
        let elapsed_ms = answered.spent.as_millis() as u64;
        self.count += 1;
        if elapsed_ms >= self.max_ms {
            self.max_ms = elapsed_ms;
            self.slowest = answered.route;
        }
    }
}

enum Heard {
    Tip,
    Answered(Answered),
    Ended,
}

fn router<E: Context>(daemon: Arc<Daemon<E>>) -> Router {
    let (http, spending) = (daemon.http.clone(), daemon.spending.clone());
    let web = daemon.web.clone();
    let following = Following(daemon.clone());
    let routes = api(&daemon)
        .route(halo::RELAY_ROUTE, get(halo_relay::<E>))
        .route(halo::SEEN_ROUTE, get(seen))
        .merge(halo_node::door_routes(daemon.doors.clone()))
        .fallback(unrouted)
        .layer(axum::middleware::from_fn_with_state(
            daemon.clone(),
            timed::<E>,
        ))
        .with_state(daemon);
    let routes = web.served(routes).layer(node_home::cors());
    let routes = outward(routes, http, spending.clone());
    called(session::sessioned(routes, following, spending))
}

/// Every door's router, with what its connections hold counted.
pub(crate) fn called(routes: Router) -> Router {
    routes.layer(axum::middleware::from_fn(connections::http::carried))
}

fn outward(routes: Router, http: HttpLog, spending: Arc<Spending>) -> Router {
    let made = routes.layer(axum::middleware::from_fn(crate::spending::made));
    let spent = axum::middleware::from_fn_with_state(spending, crate::spending::counted);
    let counted = axum::middleware::from_fn_with_state(http, traffic::counted);
    coding::coded(made).layer(spent).layer(counted)
}

fn api<E: Context>(daemon: &Arc<Daemon<E>>) -> Router<Arc<Daemon<E>>> {
    let routes = answered_to_anyone::<E>()
        .merge(but_over_an_introduced_link(to_whoever_is_linked_with()))
        .merge(judged_by_what_they_name())
        .merge(judged_by_who_asks())
        .merge(judged_as_blobs(daemon, blob_reads()))
        .merge(judged_as_the_chain(daemon, chain_reads()));
    let routes = match &daemon.founding {
        Some(open) => routes.merge(open.route()),
        None => routes,
    };
    let routes = match daemon.forked() {
        true => routes.merge(but_over_an_introduced_link(fork_steps())),
        false => routes.merge(judged_as_the_chain(daemon, copies())),
    };
    routes
        .layer(axum::middleware::from_fn_with_state(
            daemon.turns.clone(),
            crate::turns::weighed,
        ))
        .layer(axum::middleware::from_fn_with_state(
            daemon.loans.clone(),
            crate::loans::lent,
        ))
        .merge(but_over_an_introduced_link(uploads()))
        .layer(axum::middleware::from_fn(connections::http::whole))
}

fn judged_as_blobs<E: Context>(
    daemon: &Arc<Daemon<E>>,
    reads: Router<Arc<Daemon<E>>>,
) -> Router<Arc<Daemon<E>>> {
    reads.route_layer(axum::middleware::from_fn_with_state(
        daemon.clone(),
        blob_read::<E>,
    ))
}

fn judged_as_the_chain<E: Context>(
    daemon: &Arc<Daemon<E>>,
    reads: Router<Arc<Daemon<E>>>,
) -> Router<Arc<Daemon<E>>> {
    reads.route_layer(axum::middleware::from_fn_with_state(
        daemon.clone(),
        chain_read::<E>,
    ))
}

fn answered_to_anyone<E: Context>() -> Router<Arc<Daemon<E>>> {
    Router::new()
        .route(route::STATUS, get(status::<E>))
        .route(route::CAPABILITIES, get(capabilities))
        .route(route::CONSENT, post(consent::<E>))
        .route(route::SUBMIT, post(submit::<E>))
        .route(route::HEADS, get(heads::<E>))
        .route(route::ACCESS, get(access::<E>))
        .route(route::CARD, get(card::<E>))
        .route(route::MEET, post(meet::<E>))
}

/// What says how this node stands or keeps a connection for long: for whoever reaches it by itself.
fn to_whoever_is_linked_with<E: Context>() -> Router<Arc<Daemon<E>>> {
    Router::new()
        .route(route::NETWORK, get(network::<E>))
        .route(tells::Network::ROUTE, post(network::<E>))
        .route(route::HALO_DOOR, get(halo_door::<E>))
        .route(route::LISTED, get(listed::<E>))
        .route(route::BLOBS_HOLD, post(blobs_hold::<E>))
        .route(route::ADMIN, post(admin::<E>))
        .route(route::P2P, get(p2p::<E>))
        .route(live_wire::PORT_ROUTE, get(live_port::<E>))
        .route(live_wire::ROUTE, get(live_socket::<E>))
}

fn judged_by_what_they_name<E: Context>() -> Router<Arc<Daemon<E>>> {
    Router::new()
        .route(route::LANE_CALL, post(lane_call::<E>))
        .route(route::PROGRAMS, get(programs::<E>))
        .route(route::BLOBS, post(blobs::<E>))
        .route(route::BLOBS_RANGES, post(blobs_ranges::<E>))
        .route(route::BLOBS_RANGES_ZSTD, post(blobs_ranges_zstd::<E>))
        .route(route::BLOBS_SECTIONS, post(blobs_sections::<E>))
        .route(route::BLOBS_SIZES, post(blobs_sizes::<E>))
        .route(route::TX_FIND, post(tx_find::<E>))
        .route(route::TX_END, post(tx_end::<E>))
        .route(route::PROVE, post(prove::<E>))
        .route(route::PROVE_PINNED, post(prove_pinned::<E>))
        .route(route::QUERY, post(query::<E>))
        .route(route::SCAN, post(scan_rows::<E>))
        .route(route::SCAN_PINNED, post(scan_pinned::<E>))
        .route(
            &format!("{}/{{*program}}", route::CHANGES),
            get(changes::<E>),
        )
        .route(
            &format!("{}/{{*program}}", route::WATCH),
            get(watching::<E>),
        )
}

fn judged_by_who_asks<E: Context>() -> Router<Arc<Daemon<E>>> {
    Router::new().route(route::WHEREABOUTS, get(whereabouts::<E>))
}

fn blob_reads<E: Context>() -> Router<Arc<Daemon<E>>> {
    Router::new()
        .route(route::BLOB_GET, post(blob_get::<E>))
        .route(route::CATALOG, post(catalog::<E>))
        .route(route::BLOBS_ZSTD, post(blobs_zstd::<E>))
        .route(route::BLOBS_HELD, post(blobs_held::<E>))
        .route(route::BLOBS_MISSING, post(blobs_missing::<E>))
        .route(route::PACK, post(pack::<E>))
        .route(route::CORE, post(core_offered::<E>))
        .route(route::CORE_SOURCE, get(core_source::<E>))
        .route(tells::Catalog::ROUTE, post(catalog::<E>))
        .route(tells::Pack::ROUTE, post(pack::<E>))
        .route(tells::Core::ROUTE, post(core_told::<E>))
        .route(tells::CoreSource::ROUTE, post(core_source::<E>))
}

fn chain_reads<E: Context>() -> Router<Arc<Daemon<E>>> {
    Router::new()
        .route(route::BLOCK, post(block::<E>))
        .route(route::TX, post(tx::<E>))
        .route(route::PROVE_CHANGES, post(prove_changes::<E>))
        .route(route::KEPT_CHANGES, post(kept_changes::<E>))
        .route(route::BLOCKS, post(blocks::<E>))
        .route(route::BLOCK_FACTS, post(block_facts::<E>))
        .route(route::TXS, post(txs::<E>))
        .route(route::ACTIVITY, post(activity::<E>))
        .route(route::HALO_SELF, get(halo_self::<E>))
        .route(route::LOGS, get(logs::<E>))
        .route(route::HEALTH, get(health::<E>))
        .route(route::TRAFFIC, post(traffic::<E>))
        .route(route::STORAGE, post(storage::<E>))
        .route(tells::SlowBlocks::ROUTE, post(slow_blocks::<E>))
        .route(tells::Traffic::ROUTE, post(traffic::<E>))
        .route(tells::Storage::ROUTE, post(storage::<E>))
        .route(route::METRICS, get(metrics::<E>))
        .route(route::PIN, post(pin::<E>))
        .route(route::PIN_CLOSE, post(pin_close::<E>))
}

fn copies<E: Context>() -> Router<Arc<Daemon<E>>> {
    Router::new()
        .route(route::SYNC, post(sync::<E>))
        .route(route::SYNC_HOLD, post(sync_hold::<E>))
        .route(route::SNAPSHOT, post(snapshot::<E>))
}

fn fork_steps<E: Context>() -> Router<Arc<Daemon<E>>> {
    Router::new()
        .route(route::FORK_AS, post(fork_as::<E>))
        .route(route::FORK_ADVANCE, post(fork_advance::<E>))
}

fn uploads<E: Context>() -> Router<Arc<Daemon<E>>> {
    Router::new()
        .route(route::CATALOG_PUT, post(catalog_put::<E>))
        .route(route::BLOB_PUT, post(blob_put::<E>))
        .route(route::BLOB_PUT_PART, post(blob_put_part::<E>))
}

pub(crate) fn halo_lane_router<E: Context>(daemon: Arc<Daemon<E>>) -> Router {
    let (http, spending) = (daemon.http.clone(), daemon.spending.clone());
    let following = Following(daemon.clone());
    let routes = api(&daemon)
        .fallback(unrouted)
        .layer(axum::middleware::from_fn_with_state(
            daemon.clone(),
            timed::<E>,
        ))
        .with_state(daemon);
    let routes = outward(routes, http, spending.clone());
    called(session::sessioned(routes, following, spending))
}

struct Following<E: Context>(Arc<Daemon<E>>);

impl<E: Context> Clone for Following<E> {
    fn clone(&self) -> Self {
        Following(self.0.clone())
    }
}

impl<E: Context> Following<E> {
    async fn entered(
        &self,
        caller: &Caller,
        pass: Option<String>,
    ) -> Result<(Ctx<E>, Vec<u8>), Response> {
        let Following(daemon) = self;
        let asker = daemon.turns.asked(0).over(caller.held());
        let Pass { reader, asker } = Pass::checked(daemon, asker, pass).await?;
        let ctx = Ctx::of(daemon, asker).map_err(|error| failed::<()>(error).into_response())?;
        Ok((ctx, reader))
    }
}

impl<E: Context> session::Followed for Following<E> {
    fn heads(&self, writing: Arc<Writing>) -> Newest {
        self.0.changes.newest_on(writing)
    }

    fn follow(&self, writing: Arc<Writing>, asked: session::Asked) -> session::Telling {
        let session::Asked {
            caller,
            pass,
            follow,
            kept,
            asks,
        } = asked;
        let following = self.clone();
        session::telling(async move {
            let (ctx, reader) = following.entered(&caller, pass).await?;
            let watching = watched(ctx, writing, follow, reader).await?;
            Ok(session::followed(caller.held(), |line| {
                drop(kept);
                shared(line, asks, watching)
            }))
        })
    }

    fn lane(&self, writing: Arc<Writing>, asked: session::Listened) -> session::Telling {
        let session::Listened {
            caller,
            pass,
            call,
            kept,
        } = asked;
        let following = self.clone();
        session::telling(async move {
            let (ctx, reader) = following.entered(&caller, pass).await?;
            let call = admitted(&ctx, reader.clone(), call, |_| Reading::Lane).await?;
            let asker = ctx.asker().clone();
            let stream = crate::lane_call::listened(&ctx.halo(), call)
                .await
                .map_err(|refusal| Reply::<()>::Refused(refusal).into_response())?;
            drop(kept);
            let Following(daemon) = following;
            let newest = daemon.changes.newest_on(writing);
            let reads = move || {
                let (daemon, asker, reader) = (daemon.clone(), asker.clone(), reader.clone());
                async move { reads_still(&daemon, &asker, reader, (), |()| Reading::Lane).await }
            };
            Ok(session::listened(stream, newest, reads))
        })
    }
}

async fn unrouted(method: axum::http::Method, uri: axum::http::Uri) -> Response {
    let sentence = format!(
        "this node serves no {method} {}: a client built before the node dropped that route asked for it; use a ducktape CLI built from current core",
        uri.path()
    );
    (StatusCode::NOT_FOUND, sentence).into_response()
}

/// Whoever comes so came by a link alone: over one an introducer carries, a few megabytes and no longer
/// than it takes to be let in, or as a browser that shows what its link opens.
fn but_over_an_introduced_link<S>(routes: Router<S>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    routes.route_layer(axum::middleware::from_fn(not_introduced))
}

async fn not_introduced(
    caller: Caller,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    match caller.held().introduced() {
        true => Reply::<()>::Refused(crate::readers::introduced()).into_response(),
        false => next.run(request).await,
    }
}

async fn chain_read<E: Context>(
    ctx: Ctx<E>,
    pass: Pass,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    read_judged(ctx, pass, || Reading::Chain, request, next).await
}

async fn blob_read<E: Context>(
    ctx: Ctx<E>,
    pass: Pass,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    read_judged(ctx, pass, || Reading::Blob, request, next).await
}

async fn read_judged<E: Context>(
    ctx: Ctx<E>,
    Pass { reader, asker }: Pass,
    read: fn() -> Reading<'static>,
    mut request: Request,
    next: axum::middleware::Next,
) -> Response {
    let ctx = ctx.asked_by(asker);
    if let Err(refused) = admitted(&ctx, reader, (), move |()| read()).await {
        return refused;
    }
    request.extensions_mut().insert(ctx.asker().clone());
    next.run(request).await
}

async fn admitted<E: Context, T: Send + 'static>(
    ctx: &Ctx<E>,
    reader: Vec<u8>,
    asked: T,
    read: impl for<'a> FnOnce(&'a T) -> Reading<'a> + Send + 'static,
) -> Result<T, Response> {
    let newest = match ctx.newest() {
        Ok(newest) => newest,
        Err(error) => return Err(failed::<()>(error).into_response()),
    };
    match crate::readers::admit(ctx.asker(), newest, reader, ctx.now(), asked, read).await {
        Ok(Ok(asked)) => Ok(asked),
        Ok(Err(refusal)) => Err(Reply::<()>::Refused(refusal).into_response()),
        Err(error) => Err(failed::<()>(error).into_response()),
    }
}

fn whole(program: &ProgramId) -> Reading<'_> {
    Reading::Program(program)
}

fn of_blobs(ids: &[BlobId]) -> Reading<'_> {
    Reading::Blobs(ids)
}

fn of_sections(ids: &[BlobId]) -> Reading<'_> {
    Reading::Sections(ids)
}

fn rows(asked: &light::Prove) -> Reading<'_> {
    Reading::proven(asked)
}

pub(crate) fn route_of(request: &Request) -> String {
    let matched = request.extensions().get::<MatchedPath>();
    matched.map_or("unrouted", MatchedPath::as_str).to_owned()
}

async fn timed<E: Context>(
    ctx: Result<Ctx<E>, Stopped>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    let route = route_of(&request);
    let method = request.method().clone();
    let started = Instant::now();
    let response = next.run(request).await;
    let spent = started.elapsed();
    let status = response.status().as_u16();
    let elapsed_ms = spent.as_millis() as u64;
    tracing::debug!(
        target: "ducktape::http",
        route = route.as_str(),
        %method,
        status,
        elapsed_ms,
        "a request answered its head"
    );
    if let Ok(ctx) = ctx {
        ctx.answered(Answered { route, spent });
    }
    response
}

async fn slow_lines(
    block_time: impl Fn() -> Duration,
    mut answers: tokio::sync::mpsc::UnboundedReceiver<Answered>,
    mut tips: tokio::sync::watch::Receiver<u64>,
    holds_ended: Arc<AtomicU64>,
) {
    let mut window = Slowed::default();
    loop {
        let heard = tokio::select! {
            biased;
            changed = tips.changed() => match changed {
                Ok(()) => Heard::Tip,
                Err(_) => Heard::Ended,
            },
            Some(answered) = answers.recv() => Heard::Answered(answered),
        };
        let slow = block_time();
        match heard {
            Heard::Tip => window = tipped(window, slow, &mut answers, &mut tips, &holds_ended),
            Heard::Answered(answered) => window.observe(answered, slow),
            Heard::Ended => return,
        }
    }
}

fn tipped(
    window: Slowed,
    slow: Duration,
    answers: &mut tokio::sync::mpsc::UnboundedReceiver<Answered>,
    tips: &mut tokio::sync::watch::Receiver<u64>,
    holds_ended: &AtomicU64,
) -> Slowed {
    let height = *tips.borrow_and_update();
    let window = closed(window, slow, answers, height);
    holds_closed(holds_ended, height);
    window
}

fn closed(
    mut window: Slowed,
    slow: Duration,
    answers: &mut tokio::sync::mpsc::UnboundedReceiver<Answered>,
    height: u64,
) -> Slowed {
    while let Ok(answered) = answers.try_recv() {
        window.observe(answered, slow);
    }
    if window.count > 0 {
        let slowed = window;
        tracing::warn!(
            target: "ducktape::http",
            event = "request_slow",
            height,
            count = slowed.count,
            max_ms = slowed.max_ms,
            slowest = slowed.slowest,
            block_time_ms = slow.as_millis() as u64,
            reason = "block_time_exceeded",
            "requests took longer than a block time to answer their heads since the block before"
        );
    }
    Slowed::default()
}

fn holds_closed(ended: &AtomicU64, height: u64) {
    let count = ended.swap(0, Ordering::Relaxed);
    if count > 0 {
        tracing::info!(
            target: "ducktape::sync",
            event = "sync_holds_ended",
            height,
            count,
            "joins' holds on this node's state ended since the block before"
        );
    }
}

/// A request's body whole, its connection's for as long as anybody holds it.
struct Capped<const MAX: usize = SUBMIT_BODY_BYTES>(Bytes);

impl<S: Send + Sync, const MAX: usize> FromRequest<S> for Capped<MAX> {
    type Rejection = Reply<()>;

    async fn from_request(request: Request, _: &S) -> Result<Self, Reply<()>> {
        let caller = Caller::found(request.extensions()).unwrap_or_default();
        let (kept, body) = arrived(&caller, request.into_body(), MAX).await?;
        Ok(Capped(kept.with(body)))
    }
}

/// What a tell is asked, whichever route it is asked at. What follows the fields this node knows is a
/// later client's, and is not read.
struct Asked<T: Tell>(T::Ask);

impl<S: Send + Sync, T: Tell> FromRequest<S> for Asked<T> {
    type Rejection = Reply<()>;

    async fn from_request(request: Request, state: &S) -> Result<Self, Reply<()>> {
        let Capped(body): Capped = Capped::from_request(request, state).await?;
        match abi::open::read(&body) {
            Some(asked) => Ok(Asked(asked)),
            None => Err(Reply::Refused(Refusal::new(
                reason::INVALID_INPUT,
                format!("the body is no ask of what `{}` tells", T::NAME),
            ))),
        }
    }
}

type Told<T> = Reply<<T as Tell>::Answer>;

/// A body whole, and what its connection is counted for it.
async fn arrived(
    caller: &Caller,
    body: Body,
    most: usize,
) -> Result<(connections::Kept, Bytes), Reply<()>> {
    let mut kept = caller.held().keeps(0);
    let arriving = body.map_frame(|frame| {
        kept.more(frame.data_ref().map_or(0, Bytes::len) as u64);
        frame
    });
    let read = Limited::new(arriving, most).collect().await;
    match read {
        Ok(body) => Ok((kept, body.to_bytes())),
        Err(error) if error.is::<LengthLimitError>() => Err(Reply::Refused(Refusal::new(
            reason::CAPACITY,
            format!("the request is over the {most} bytes this route reads"),
        ))),
        Err(error) => Err(cut(error)),
    }
}

/// `request` with a body whose length is known. One that states none, as through a proxy that drops it,
/// is read whole first; only a `POST` here has a body that is read.
pub(crate) async fn measured(request: Request) -> Result<Request, Reply<()>> {
    let stated = request.body().size_hint().exact().is_some();
    if stated || request.method() != Method::POST {
        return Ok(request);
    }
    let (head, body) = request.into_parts();
    let caller = Caller::found(&head.extensions).unwrap_or_default();
    let (_kept, read) = arrived(&caller, body, SUBMIT_BODY_BYTES).await?;
    Ok(Request::from_parts(head, caller.waiting(read)))
}

fn cut(error: impl std::fmt::Display) -> Reply<()> {
    Reply::Refused(Refusal::new(
        reason::INVALID_INPUT,
        format!("the request body did not arrive whole: {error}"),
    ))
}

pub enum Reply<T> {
    Answered(T),
    Refused(Refusal),
    Full(String),
    Failed(String),
}

impl<T> From<Refusal> for Reply<T> {
    fn from(refusal: Refusal) -> Self {
        Reply::Refused(refusal)
    }
}

impl<T: BorshSerialize> IntoResponse for Reply<T> {
    fn into_response(self) -> Response {
        match self {
            Reply::Answered(value) => (StatusCode::OK, abi::encode(&value)).into_response(),
            Reply::Refused(refusal) => {
                (StatusCode::BAD_REQUEST, abi::encode(&refusal)).into_response()
            }
            Reply::Full(sentence) => (StatusCode::TOO_MANY_REQUESTS, sentence).into_response(),
            Reply::Failed(sentence) => {
                (StatusCode::INTERNAL_SERVER_ERROR, sentence).into_response()
            }
        }
    }
}

pub(crate) fn failed<T>(error: impl Into<crate::Error>) -> Reply<T> {
    let error = error.into();
    let sentence = error.to_string();
    match error {
        crate::Error::Full => Reply::Full(sentence),
        _ => Reply::Failed(sentence),
    }
}

fn answered<T, E: Into<crate::Error>>(read: crate::Result<Result<T, E>>) -> Reply<T> {
    match read {
        Ok(Ok(value)) => Reply::Answered(value),
        Ok(Err(error)) => failed(error),
        Err(error) => failed(error),
    }
}

struct Encoded(Bytes);

impl IntoResponse for Encoded {
    fn into_response(self) -> Response {
        (StatusCode::OK, self.0).into_response()
    }
}

async fn status<E: Context>(ctx: Ctx<E>) -> Response {
    let view = match ctx.view() {
        Ok(view) => view,
        Err(error) => return failed::<()>(error).into_response(),
    };
    let from = ctx.blocks_from(view.tip().height);
    let told = from.map(|from| [(crate::wire::BLOCKS_FROM_HEADER, from.to_string())]);
    (told, Encoded(view.status())).into_response()
}

async fn capabilities() -> Reply<Vec<String>> {
    Reply::Answered(crate::wire::capabilities::served())
}

async fn access<E: Context>(ctx: Ctx<E>, RawQuery(query): RawQuery) -> String {
    ctx.access(crate::access::after(query.as_deref())).await
}

async fn card<E: Context>(ctx: Ctx<E>, RawQuery(query): RawQuery) -> Response {
    let since = match crate::card::since(query.as_deref()) {
        Ok(since) => since,
        Err(refusal) => return Reply::<()>::Refused(refusal).into_response(),
    };
    let Some(set) = since else {
        let card = ctx.card().map_or_else(Reply::Refused, Reply::Answered);
        return card.into_response();
    };
    match ctx.found_since(set).await {
        Ok(found) => found
            .map_or_else(Reply::Refused, Reply::Answered)
            .into_response(),
        Err(error) => failed::<()>(error).into_response(),
    }
}

async fn meet<E: Context>(
    ctx: Ctx<E>,
    Capped(body): Capped<{ finding::MOST_OFFERED }>,
) -> Reply<abi::open::Open<crate::wire::Introduced>> {
    let offered = match abi::decode(&body) {
        Ok(offered) => offered,
        Err(refusal) => return Reply::Refused(refusal),
    };
    match ctx.brings(&offered).await {
        Ok(introduced) => Reply::Answered(introduced.into()),
        Err(refusal) => Reply::Refused(refusal),
    }
}

async fn whereabouts<E: Context>(
    ctx: Ctx<E>,
    Pass { reader, asker }: Pass,
) -> Reply<abi::open::Open<crate::wire::Whereabouts>> {
    let ctx = ctx.asked_by(asker);
    let newest = match ctx.newest() {
        Ok(newest) => newest,
        Err(error) => return failed(error),
    };
    match crate::readers::known(ctx.asker(), newest, reader, ctx.now()).await {
        Ok(Ok(())) => Reply::Answered(ctx.whereabouts().into()),
        Ok(Err(refusal)) => Reply::Refused(refusal),
        Err(error) => failed(error),
    }
}

async fn network<E: Context>(ctx: Ctx<E>, pass: Pass) -> Told<tells::Network> {
    match ctx.asked_by(pass.asker).network().await {
        Ok(network) => Reply::Answered(network),
        Err(error) => failed(error),
    }
}

async fn submit<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<Submitted> {
    submit_body(&ctx, &body).await
}

pub(crate) async fn submit_body<E: Context>(ctx: &Ctx<E>, body: &[u8]) -> Reply<Submitted> {
    let Submit { frame, preconfirm } = match abi::decode(body) {
        Ok(submit) => submit,
        Err(refusal) => return Reply::Refused(refusal),
    };
    taken(ctx.submit(frame.into(), preconfirm).await)
}

async fn fork_as<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<Submitted> {
    let Play { body, preconfirm } = match abi::decode(&body) {
        Ok(play) => play,
        Err(refusal) => return Reply::Refused(refusal),
    };
    taken(ctx.play(body, preconfirm).await)
}

async fn fork_advance<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<u64> {
    let height: u64 = match abi::decode(&body) {
        Ok(height) => height,
        Err(refusal) => return Reply::Refused(refusal),
    };
    match ctx.advance(height).await {
        Ok(reached) => Reply::Answered(reached),
        Err(error) => failed(error),
    }
}

fn taken(taken: crate::Result<Result<Taken, Refusal>>) -> Reply<Submitted> {
    match taken {
        Ok(Ok(taken)) => Reply::Answered(submitted(taken.into_prediction())),
        Ok(Err(refusal)) => Reply::Refused(refusal),
        Err(error) => failed(error),
    }
}

fn submitted(prediction: Option<Receipt>) -> Submitted {
    match prediction {
        Some(receipt) => Submitted::Preconfirmed(receipt),
        None => Submitted::Pooled,
    }
}

async fn query<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<Vec<u8>> {
    let query: Query = match abi::decode(&body) {
        Ok(query) => query,
        Err(refusal) => return Reply::Refused(refusal),
    };
    match ctx.query(query).await {
        Ok(Ok((program, queried))) => ran(&program, queried),
        Ok(Err(refusal)) => Reply::Refused(refusal),
        Err(error) => failed(error),
    }
}

async fn pin<E: Context>(ctx: Ctx<E>) -> Response {
    held_pin(ctx.pin().await)
}

async fn pin_close<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Response {
    let floor = match abi::open::read::<crate::wire::PinClose>(&body) {
        Some(asked) => Some(asked.floor),
        None if body.is_empty() => None,
        None => {
            let unread = "the body is neither empty nor a `PinClose`";
            let refused = Refusal::new(reason::INVALID_INPUT, unread);
            return Reply::<()>::Refused(refused).into_response();
        }
    };
    held_pin(ctx.pin_close(floor).await)
}

fn held_pin<E: Context>(pinned: crate::ctx::PinAnswer<E>) -> Response {
    let (pinning, head) = match pinned {
        Ok(Ok(pinned)) => pinned,
        Ok(Err(refusal)) => return Reply::<()>::Refused(refusal).into_response(),
        Err(error) => return failed::<()>(error).into_response(),
    };
    let pinned = crate::wire::Pinned {
        pin: pinning.pin,
        head,
    };
    let told = Bytes::from(length_framed(&abi::encode(&pinned)));
    let first = futures::stream::once(async move { Ok::<_, std::io::Error>(told) });
    let held = pinning.held();
    coding::as_it_is((StatusCode::OK, Body::from_stream(first.chain(held))))
}

async fn scan_pinned<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<Vec<abi::Entry>> {
    let scan: crate::wire::PinnedScan = match abi::decode(&body) {
        Ok(scan) => scan,
        Err(refusal) => return Reply::Refused(refusal),
    };
    match ctx.scan_pinned(scan).await {
        Ok(Ok(entries)) => Reply::Answered(entries),
        Ok(Err(refusal)) => Reply::Refused(refusal),
        Err(error) => failed(error),
    }
}

async fn scan_rows<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<Vec<abi::Entry>> {
    let query: Query = match abi::decode(&body) {
        Ok(query) => query,
        Err(refusal) => return Reply::Refused(refusal),
    };
    match ctx.scan(query).await {
        Ok(Ok(entries)) => Reply::Answered(entries),
        Ok(Err(refusal)) => Reply::Refused(refusal),
        Err(error) => failed(error),
    }
}

fn ran(program: &str, queried: host::Queried) -> Reply<Vec<u8>> {
    tracing::debug!(
        target: "ducktape::query",
        %program,
        fuel = queried.fuel,
        ran_out = queried.ran_out,
        "a query ran"
    );
    match queried.answer {
        Ok(bytes) => Reply::Answered(bytes),
        Err(refusal) => Reply::Refused(refusal),
    }
}

async fn blob_get<E: Context>(
    ctx: Ctx<E>,
    headers: axum::http::HeaderMap,
    Capped(body): Capped,
) -> Response {
    let id: BlobId = match abi::decode(&body) {
        Ok(id) => id,
        Err(refusal) => return Reply::<()>::Refused(refusal).into_response(),
    };
    let view = match ctx.view() {
        Ok(view) => view,
        Err(error) => return failed::<()>(error).into_response(),
    };
    let ids: Arc<[BlobId]> = Arc::new([id]);
    let stays = stays_as_kept(&ctx, &view, &headers, &ids).await;
    let answer = framed(&ctx, &view, id).await;
    match stays {
        true => coding::as_it_is(answer),
        false => answer.into_response(),
    }
}

async fn framed<E: Context>(
    ctx: &Ctx<E>,
    view: &Arc<View<E>>,
    id: BlobId,
) -> Reply<Option<Vec<u8>>> {
    match served(ctx, view, id).await {
        Ok(Read::Bytes(framed)) => Reply::Answered(Some(framed)),
        Ok(Read::Unnamed) => Reply::Answered(None),
        Ok(Read::Fetching) => Reply::Refused(unheld(id)),
        Ok(Read::Unstored(refusal)) => Reply::Refused(refusal),
        Err(error) => failed(error),
    }
}

#[derive(Clone, Copy)]
enum Records {
    Outcomes,
    Options,
}

impl Records {
    fn asked(headers: &axum::http::HeaderMap) -> Records {
        match headers.contains_key(node_client::wire::OUTCOMES_HEADER) {
            true => Records::Outcomes,
            false => Records::Options,
        }
    }

    fn of(self, served: node_client::wire::Served) -> node_client::wire::Served {
        use node_client::wire::Served;
        match (self, served) {
            (Records::Options, Served::Failed(_)) => Served::Absent,
            (_, served) => served,
        }
    }
}

async fn blobs<E: Context>(
    ctx: Ctx<E>,
    Pass { reader, asker }: Pass,
    headers: axum::http::HeaderMap,
    Capped(body): Capped,
) -> Response {
    let ctx = ctx.asked_by(asker);
    let ids: Vec<BlobId> = match abi::decode(&body) {
        Ok(ids) => ids,
        Err(refusal) => return Reply::<()>::Refused(refusal).into_response(),
    };
    let ids = match admitted(&ctx, reader, ids, |ids| Reading::Blobs(ids)).await {
        Ok(ids) => ids,
        Err(refused) => return refused,
    };
    let view = match ctx.view() {
        Ok(view) => view,
        Err(error) => return failed::<()>(error).into_response(),
    };
    let ids: Arc<[BlobId]> = ids.into();
    let stays = stays_as_kept(&ctx, &view, &headers, &ids).await;
    let answer = parts(pieces(ctx, view, ids, Records::asked(&headers)));
    let answer = (StatusCode::OK, Body::from_stream(answer));
    match stays {
        true => coding::as_it_is(answer),
        false => answer.into_response(),
    }
}

/// Whether coding an answer that carries these blobs would send about as many bytes, for which the
/// store is asked only where the request takes a coding. One it cannot tell of is coded.
async fn stays_as_kept<E: Context>(
    ctx: &Ctx<E>,
    view: &Arc<View<E>>,
    headers: &axum::http::HeaderMap,
    ids: &Arc<[BlobId]>,
) -> bool {
    if !coding::taken(headers) {
        return false;
    }
    let (at, view, ids) = (ctx.clone(), view.clone(), ids.clone());
    let stays = move || {
        let mut told = Vec::with_capacity(ids.len());
        for id in ids.iter() {
            if named(&at, &view, id)? {
                told.push(*id);
            }
        }
        stay_as_kept(at.blobs().store(), &told)
    };
    matches!(ctx.asker().offload(stays).await, Ok(Ok(true)))
}

/// What the store tells of its own bodies, and nothing where one of them is not here.
fn stay_as_kept(store: &blob::Blobs, ids: &[BlobId]) -> crate::Result<bool> {
    let mut kept = coding::Kept::default();
    for id in ids {
        let Some(size) = store.size(id)? else {
            return Ok(false);
        };
        kept.holds(size, store.weighs(id)?);
    }
    Ok(kept.stays())
}

/// Each part of each piece; a piece this node had no room to read ends the answer, since a record of
/// it would say something of the blob.
fn parts(
    pieces: impl futures::Stream<Item = crate::Result<Vec<Bytes>>> + Send + 'static,
) -> impl futures::Stream<Item = crate::Result<Bytes>> + Send + 'static {
    use futures::TryStreamExt as _;
    pieces
        .map_ok(|piece| futures::stream::iter(piece.into_iter().map(Ok)))
        .try_flatten()
}

async fn blobs_ranges<E: Context>(
    ctx: Ctx<E>,
    pass: Pass,
    headers: axum::http::HeaderMap,
    Capped(body): Capped,
) -> Response {
    let ranges: Ranges = match abi::decode(&body) {
        Ok(ranges) => ranges,
        Err(refusal) => return Reply::<()>::Refused(refusal).into_response(),
    };
    match ranges_read(ctx, pass, Records::asked(&headers), ranges).await {
        Ok(records) => (StatusCode::OK, Body::from_stream(parts(records))).into_response(),
        Err(refused) => refused,
    }
}

async fn blobs_ranges_zstd<E: Context>(
    ctx: Ctx<E>,
    pass: Pass,
    headers: axum::http::HeaderMap,
    Capped(body): Capped,
) -> Response {
    let ranges: Ranges = match abi::decode(&body) {
        Ok(ranges) => ranges,
        Err(refusal) => return Reply::<()>::Refused(refusal).into_response(),
    };
    let asked = ranges.iter().map(|(_, _, len)| *len);
    let compressor = match Compressor::of_code(asked.fold(0, u64::saturating_add)) {
        Ok(compressor) => compressor,
        Err(error) => return failed::<()>(error).into_response(),
    };
    let asker = pass.asker.clone();
    match ranges_read(ctx, pass, Records::asked(&headers), ranges).await {
        Ok(records) => {
            let answer = compressed(records, compressor, asker);
            coding::as_it_is((StatusCode::OK, Body::from_stream(answer)))
        }
        Err(refused) => refused,
    }
}

type Ranges = Vec<(BlobId, u64, u64)>;

async fn ranges_read<E: Context>(
    ctx: Ctx<E>,
    pass: Pass,
    records: Records,
    ranges: Ranges,
) -> Result<impl futures::Stream<Item = crate::Result<Vec<Bytes>>> + Send + 'static, Response> {
    let kept = Arc::new(blob::Decoded::default());
    let asked = ranges.into_iter().map(|(id, offset, len)| {
        let kept = kept.clone();
        (id, Part::Range { offset, len, kept })
    });
    let record = move |read| ranged(records.of(read));
    parts_read(ctx, pass, asked.collect(), of_blobs, record).await
}

async fn blobs_sections<E: Context>(ctx: Ctx<E>, pass: Pass, Capped(body): Capped) -> Response {
    let sections: Vec<(BlobId, String)> = match abi::decode(&body) {
        Ok(sections) => sections,
        Err(refusal) => return Reply::<()>::Refused(refusal).into_response(),
    };
    let kept = Arc::new(blob::Decoded::default());
    let asked = sections.into_iter().map(|(id, name)| {
        let (name, kept) = (name.into(), kept.clone());
        (id, Part::Section { name, kept })
    });
    match parts_read(ctx, pass, asked.collect(), of_sections, encoded).await {
        Ok(records) => (StatusCode::OK, Body::from_stream(parts(records))).into_response(),
        Err(refused) => refused,
    }
}

async fn blobs_sizes<E: Context>(ctx: Ctx<E>, pass: Pass, Capped(body): Capped) -> Response {
    let ids: Vec<BlobId> = match abi::decode(&body) {
        Ok(ids) => ids,
        Err(refusal) => return Reply::<()>::Refused(refusal).into_response(),
    };
    let asked = ids.into_iter().map(|id| (id, Part::Size));
    match parts_read(ctx, pass, asked.collect(), of_blobs, encoded).await {
        Ok(records) => (StatusCode::OK, Body::from_stream(parts(records))).into_response(),
        Err(refused) => refused,
    }
}

/// How many parts are asked for, then the record of each in the order asked.
async fn parts_read<E: Context>(
    ctx: Ctx<E>,
    Pass { reader, asker }: Pass,
    asked: Vec<(BlobId, Part)>,
    read: for<'a> fn(&'a [BlobId]) -> Reading<'a>,
    record: impl Fn(node_client::wire::Served) -> Vec<Bytes> + Clone + Send + 'static,
) -> Result<impl futures::Stream<Item = crate::Result<Vec<Bytes>>> + Send + 'static, Response> {
    let ctx = ctx.asked_by(asker);
    let ids: Vec<BlobId> = asked.iter().map(|(id, _)| *id).collect();
    admitted(&ctx, reader, ids, move |ids| read(ids)).await?;
    let view = ctx
        .view()
        .map_err(|error| failed::<()>(error).into_response())?;
    let count = Bytes::copy_from_slice(&(asked.len() as u32).to_le_bytes());
    let reads = futures::stream::iter(asked).then(move |(id, part)| {
        let (ctx, view, record) = (ctx.clone(), view.clone(), record.clone());
        async move {
            let read = served_part(&ctx, &view, id, part).await;
            Ok(record(outcome(id, read)?))
        }
    });
    Ok(futures::stream::once(async move { Ok(vec![count]) }).chain(reads))
}

/// What a read of a blob asks for: its framed bytes, a range of its body, a custom section's
/// `Carried`, in borsh, of the module it is, or how many bytes its body is, a borsh u64.
#[derive(Clone)]
enum Part {
    Framed,
    Range {
        offset: u64,
        len: u64,
        kept: Arc<blob::Decoded>,
    },
    Section {
        name: Arc<str>,
        kept: Arc<blob::Decoded>,
    },
    Size,
}

impl Part {
    fn held(&self, store: &blob::Blobs, id: &BlobId) -> crate::Result<Option<Vec<u8>>> {
        match self {
            Part::Framed => Ok(store.framed_once(id)?),
            Part::Range { offset, len, kept } => {
                let Some(header) = store.stat(id)? else {
                    return Ok(None);
                };
                within(header.len, *offset, *len)?;
                Ok(store.read(id, *offset, *len, kept)?)
            }
            Part::Section { name, kept } => {
                carried_section(name, |offset, want| Ok(store.read(id, offset, want, kept)?))
            }
            Part::Size => Ok(store.stat(id)?.map(|header| abi::encode(&header.len))),
        }
    }

    fn of(self, framed: Vec<u8>) -> crate::Result<Option<Vec<u8>>> {
        let body = || blob::parse(&framed).map(|(_, body)| body);
        match self {
            Part::Framed => Ok(Some(framed)),
            Part::Range { offset, len, .. } => {
                let Some(body) = body() else {
                    return Ok(None);
                };
                let range = within(body.len() as u64, offset, len)?;
                Ok(body.get(range).map(<[u8]>::to_vec))
            }
            Part::Section { name, .. } => {
                let Some(body) = body() else {
                    return Ok(None);
                };
                carried_section(&name, |offset, want| {
                    let (start, end) = blob::window(body.len() as u64, offset, want);
                    Ok(Some(body[start as usize..end as usize].to_vec()))
                })
            }
            Part::Size => Ok(body().map(|body| abi::encode(&(body.len() as u64)))),
        }
    }
}

fn carried_section(
    name: &str,
    read_up_to: impl Fn(u64, u64) -> crate::Result<Option<Vec<u8>>>,
) -> crate::Result<Option<Vec<u8>>> {
    let carried = crate::section::carried(name, read_up_to)?;
    Ok(carried.map(|section| abi::encode(&section)))
}

fn within(body: u64, offset: u64, len: u64) -> std::io::Result<std::ops::Range<usize>> {
    let beyond = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "blob range extends beyond its body",
        )
    };
    let end = offset.checked_add(len).filter(|end| *end <= body);
    let end = end.ok_or_else(beyond)?;
    Ok(offset as usize..end as usize)
}

fn pieces<E: Context>(
    ctx: Ctx<E>,
    view: Arc<View<E>>,
    ids: Arc<[BlobId]>,
    records: Records,
) -> impl futures::Stream<Item = crate::Result<Vec<Bytes>>> + Send + 'static {
    let count = Bytes::copy_from_slice(&(ids.len() as u32).to_le_bytes());
    let reads = futures::stream::try_unfold(0, move |from| {
        let (ctx, view, ids) = (ctx.clone(), view.clone(), ids.clone());
        async move {
            let Some(&first) = ids.get(from) else {
                return Ok(None);
            };
            let run = match held_from(&ctx, &view, &ids, from).await {
                Err(crate::Error::Full) => return Err(crate::Error::Full),
                Ok(run) if !run.is_empty() => run,
                _ => vec![served(&ctx, &view, first).await],
            };
            let next = from + run.len();
            let mut piece = Vec::with_capacity(2 * run.len());
            for (&id, read) in ids[from..next].iter().zip(run) {
                piece.extend(encoded(records.of(outcome(id, read)?)));
            }
            Ok(Some((piece, next)))
        }
    });
    futures::stream::once(async move { Ok(vec![count]) }).chain(reads)
}

async fn held_from<E: Context>(
    ctx: &Ctx<E>,
    view: &Arc<View<E>>,
    ids: &Arc<[BlobId]>,
    from: usize,
) -> crate::Result<Vec<crate::Result<Read>>> {
    let (at, view, ids) = (ctx.clone(), view.clone(), ids.clone());
    let reading = move || run_of(&ids[from..], |id| held(&at, &view, id, &Part::Framed));
    ctx.asker().offload(reading).await
}

fn run_of(
    ids: &[BlobId],
    mut held: impl FnMut(&BlobId) -> crate::Result<Option<Read>>,
) -> Vec<crate::Result<Read>> {
    const MOST_IN_ONE_TURN: usize = 64;
    let compressor_job = zstd::zstd_safe::CCtx::in_size();
    let mut bytes = 0;
    let mut run = Vec::new();
    for id in ids.iter().take(MOST_IN_ONE_TURN) {
        let Some(read) = held(id).transpose() else {
            break;
        };
        if let Ok(Read::Bytes(framed)) = &read {
            bytes += framed.len();
        }
        run.push(read);
        if bytes >= compressor_job {
            break;
        }
    }
    run
}

struct Compressor {
    encoder: zstd::stream::raw::Encoder<'static>,
    room: Vec<u8>,
}

async fn blobs_zstd<E: Context>(
    ctx: Ctx<E>,
    headers: axum::http::HeaderMap,
    Capped(body): Capped,
) -> Response {
    let ids: Vec<BlobId> = match abi::decode(&body) {
        Ok(ids) => ids,
        Err(refusal) => return Reply::<()>::Refused(refusal).into_response(),
    };
    let view = match ctx.view() {
        Ok(view) => view,
        Err(error) => return failed::<()>(error).into_response(),
    };
    let compressor = match Compressor::new() {
        Ok(compressor) => compressor,
        Err(error) => return failed::<()>(error).into_response(),
    };
    let asker = ctx.asker().clone();
    let answer = compressed(
        pieces(ctx, view, ids.into(), Records::asked(&headers)),
        compressor,
        asker,
    );
    coding::as_it_is((StatusCode::OK, Body::from_stream(answer)))
}

fn compressed(
    pieces: impl futures::Stream<Item = crate::Result<Vec<Bytes>>> + Send + 'static,
    compressor: Compressor,
    asker: Asker,
) -> impl futures::Stream<Item = crate::Result<Bytes>> + Send + 'static {
    let mut batches = compression_batches(pieces).boxed();
    futures::stream::once(async move {
        let first = batches.next().await;
        let begun = Some((batches, compressor, first, asker));
        futures::stream::unfold(begun, |state| async move {
            let (mut batches, compressor, held, asker) = state?;
            let plain = match held {
                Some(Ok(plain)) => plain,
                Some(Err(error)) => return Some((Err(error), None)),
                None => {
                    let last = settled(asker.offload(move || compressor.finish()).await);
                    return Some((last.map(Bytes::from), None));
                }
            };
            let compressing = asker.offload(move || compressor.compress(&plain));
            let (done, next) = futures::join!(compressing, batches.next());
            match settled(done) {
                Ok((compressor, out)) => {
                    let rest = (batches, compressor, next, asker);
                    Some((Ok(Bytes::from(out)), Some(rest)))
                }
                Err(error) => Some((Err(error), None)),
            }
        })
    })
    .flatten()
}

fn compression_batches(
    pieces: impl futures::Stream<Item = crate::Result<Vec<Bytes>>> + Send + 'static,
) -> impl futures::Stream<Item = crate::Result<Vec<Bytes>>> + Send + 'static {
    let input_size = zstd::zstd_safe::CCtx::in_size();
    futures::stream::unfold(Some(pieces.boxed()), move |state| async move {
        let mut pieces = state?;
        let mut plain = Vec::new();
        let mut bytes = 0usize;
        while let Some(piece) = pieces.next().await {
            let piece = match piece {
                Ok(piece) => piece,
                Err(error) => return Some((Err(error), None)),
            };
            for part in piece {
                bytes = bytes.saturating_add(part.len());
                plain.push(part);
            }
            let ready = bytes >= input_size;
            if ready {
                return Some((Ok(plain), Some(pieces)));
            }
        }
        if plain.is_empty() {
            return None;
        }
        Some((Ok(plain), None))
    })
}

fn settled<T>(done: crate::Result<std::io::Result<T>>) -> crate::Result<T> {
    Ok(done??)
}

/// Programs built from the same crates repeat one another megabytes apart, so a repeat is looked for that far
/// back. Both sides of an answer hold as much memory as that, and one side may be a phone.
const CODE_WINDOW_BYTES: std::ops::RangeInclusive<u64> = 1 << 10..=1 << 24;

impl Compressor {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            encoder: zstd::stream::raw::Encoder::new(zstd::DEFAULT_COMPRESSION_LEVEL)?,
            room: vec![0; zstd::zstd_safe::CCtx::out_size()],
        })
    }

    fn of_code(bytes: u64) -> std::io::Result<Self> {
        use zstd::zstd_safe::CParameter;
        let (least, most) = (*CODE_WINDOW_BYTES.start(), *CODE_WINDOW_BYTES.end());
        let window = bytes.clamp(least, most).next_power_of_two();
        let mut compressor = Self::new()?;
        let encoder = &mut compressor.encoder;
        encoder.set_parameter(CParameter::WindowLog(window.ilog2()))?;
        encoder.set_parameter(CParameter::EnableLongDistanceMatching(true))?;
        Ok(compressor)
    }

    fn compress(mut self, plain: &[Bytes]) -> std::io::Result<(Self, Vec<u8>)> {
        use zstd::stream::raw::{InBuffer, Operation, OutBuffer};
        let mut out = Vec::new();
        for part in plain {
            let mut input = InBuffer::around(part);
            while input.pos() < part.len() {
                let mut output = OutBuffer::around(&mut self.room[..]);
                self.encoder.run(&mut input, &mut output)?;
                let wrote = output.pos();
                out.extend_from_slice(&self.room[..wrote]);
            }
        }
        Ok((self, out))
    }

    fn finish(mut self) -> std::io::Result<Vec<u8>> {
        use zstd::stream::raw::{Operation, OutBuffer};
        let mut out = Vec::new();
        loop {
            let mut output = OutBuffer::around(&mut self.room[..]);
            let left = self.encoder.finish(&mut output, true)?;
            let wrote = output.pos();
            out.extend_from_slice(&self.room[..wrote]);
            if left == 0 {
                return Ok(out);
            }
        }
    }
}

pub(crate) enum Read {
    Bytes(Vec<u8>),
    Unnamed,
    Fetching,
    /// No block reads it, this node has not its body, and neither a storage nor a member gave it.
    Unstored(Refusal),
}

async fn served<E: Context>(ctx: &Ctx<E>, view: &Arc<View<E>>, id: BlobId) -> crate::Result<Read> {
    served_part(ctx, view, id, Part::Framed).await
}

/// Whether this node answers what a blob is: the state names it, or something here does.
fn named<E: Context>(ctx: &Ctx<E>, view: &View<E>, id: &BlobId) -> crate::Result<bool> {
    let source = view.source();
    let readable = tokio::runtime::Handle::current().block_on(source.readable(id, ctx.now()))?;
    let retained = ctx.blobs().store().retention().kept(id)?;
    Ok(readable || retained || ctx.blobs().opened(id))
}

fn held<E: Context>(
    ctx: &Ctx<E>,
    view: &View<E>,
    id: &BlobId,
    part: &Part,
) -> crate::Result<Option<Read>> {
    if !named(ctx, view, id)? {
        return Ok(Some(Read::Unnamed));
    }
    let store = ctx.blobs().store();
    if !store.has(id)? {
        return Ok(None);
    }
    let read = part.held(store, id)?;
    Ok(Some(read.map_or(Read::Unnamed, Read::Bytes)))
}

async fn served_part<E: Context>(
    ctx: &Ctx<E>,
    view: &Arc<View<E>>,
    id: BlobId,
    part: Part,
) -> crate::Result<Read> {
    let (at, view, of) = (ctx.clone(), view.clone(), part.clone());
    let here = ctx.asker().offload(move || held(&at, &view, &id, &of));
    if let Some(read) = here.await?? {
        return Ok(read);
    }
    match ctx.blobs().stored(id).await {
        Ok(Some(framed)) => return Ok(part.of(framed)?.map_or(Read::Unnamed, Read::Bytes)),
        Ok(None) => {}
        Err(refusal) => return Ok(Read::Unstored(refusal)),
    }
    if !ctx.blobs().seek(id).await {
        return Ok(Read::Fetching);
    }
    let store = ctx.blobs().store().clone();
    let read = ctx
        .asker()
        .offload(move || part.held(&store, &id))
        .await??;
    Ok(read.map_or(Read::Unnamed, Read::Bytes))
}

/// What a record says of a blob, but where this node had no room to read it, which says nothing of it.
pub(crate) fn outcome(
    id: BlobId,
    read: crate::Result<Read>,
) -> crate::Result<node_client::wire::Served> {
    use node_client::wire::Served;
    Ok(match read {
        Err(crate::Error::Full) => return Err(crate::Error::Full),
        Ok(Read::Bytes(framed)) => Served::Held(framed),
        Ok(Read::Unnamed) => Served::Absent,
        Ok(Read::Fetching) => Served::Failed(unheld(id)),
        Ok(Read::Unstored(refusal)) => Served::Failed(refusal),
        Err(crate::Error::Io(error)) if error.kind() == std::io::ErrorKind::InvalidInput => {
            Served::Failed(Refusal::new(reason::INVALID_INPUT, error.to_string()))
        }
        Err(error) => Served::Failed(Refusal::new(
            reason::CORRUPT,
            format!(
                "this node could not read blob {}: {error}",
                abi::hex(id.digest())
            ),
        )),
    })
}

fn unheld(id: BlobId) -> Refusal {
    Refusal::new(
        reason::NOT_FOUND,
        format!(
            "this node does not hold blob {} yet; no member gave it, and the node keeps asking",
            abi::hex(id.digest())
        ),
    )
}

fn encoded(served: node_client::wire::Served) -> Vec<Bytes> {
    use node_client::wire::Served;
    let framed = match served {
        Served::Held(framed) => framed,
        other => return vec![Bytes::from(abi::encode(&other))],
    };
    let Ok(len) = u32::try_from(framed.len()) else {
        let over = Refusal::new(
            reason::CAPACITY,
            "a framed blob is longer than a u32 length says",
        );
        return encoded(Served::Failed(over));
    };
    let mut head = vec![1];
    head.extend_from_slice(&len.to_le_bytes());
    vec![Bytes::from(head), Bytes::from(framed)]
}

fn ranged(served: node_client::wire::Served) -> Vec<Bytes> {
    use node_client::wire::Served;
    match served {
        Served::Held(bytes) => vec![Bytes::from_static(&[1]), Bytes::from(bytes)],
        other => vec![Bytes::from(abi::encode(&other))],
    }
}

async fn blob_put<E: Context>(ctx: Ctx<E>, caller: Caller, request: Request) -> Response {
    let mut upload = Upload::of(request);
    let reply = put(&ctx, &caller, &mut upload.body).await;
    upload.answer(reply)
}

async fn put<E: Context>(
    ctx: &Ctx<E>,
    caller: &Caller,
    body: &mut (impl tokio::io::AsyncRead + Unpin),
) -> Reply<Submitted> {
    let mut body = body;
    let put = match verified_put(ctx, caller, &mut body).await {
        Ok(put) => put,
        Err(unput) => return unput.reply(),
    };
    let _staging = caller.held().keeps_files(1);
    let _gathering = caller
        .held()
        .keeps(blob::service::most_gathered(&put.entries));
    let staged = match ctx
        .blobs()
        .stage(&put.entries, &mut body, put.last_landing)
        .await
    {
        Ok(staged) => staged,
        Err(refusal) => return Reply::Refused(refusal),
    };
    submit_staged(ctx, put.asker, put.frame, staged).await
}

async fn catalog<E: Context>(
    ctx: Ctx<E>,
    Asked(asked): Asked<tells::Catalog>,
) -> Told<tells::Catalog> {
    match shelf_for(&ctx, &asked)
        .await
        .and_then(|shelf| shelf.page(&asked))
    {
        Ok(page) => Reply::Answered(page),
        Err(refusal) => Reply::Refused(refusal),
    }
}

async fn pack<E: Context>(ctx: Ctx<E>, Asked(asked): Asked<tells::Pack>) -> Told<tells::Pack> {
    match shelf_for(&ctx, &asked)
        .await
        .and_then(|shelf| shelf.pack(&asked))
    {
        Ok(page) => Reply::Answered(page),
        Err(refusal) => Reply::Refused(refusal),
    }
}

async fn shelf_for<E: Context>(
    ctx: &Ctx<E>,
    asked: &CatalogAsk,
) -> Result<Arc<crate::catalog::Shelf>, Refusal> {
    match &asked.after {
        None => ctx.catalog().newest().await,
        Some(_) => ctx.catalog().listed().await,
    }
}

async fn core_offered<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<CoreOffer> {
    let asked: CoreAsk = match abi::decode(&body) {
        Ok(asked) => asked,
        Err(refusal) => return Reply::Refused(refusal),
    };
    core(ctx, &asked.take).await
}

async fn core_told<E: Context>(ctx: Ctx<E>) -> Told<tells::Core> {
    core(ctx, &[]).await
}

async fn core<E: Context>(ctx: Ctx<E>, take: &[BlobId]) -> Reply<CoreOffer> {
    let built = node_home::build_time();
    let held = |blobs| async {
        let held = held_each(&ctx, blobs).await.and_then(|held| Ok(held?));
        held.map_err(failed)
    };
    match ctx.catalog().core(take, built, held).await {
        Ok(offered) => Reply::Answered(CoreOffer {
            node: ctx.identity().to_vec(),
            executes: host::protocol::CURRENT,
            commit: offered.commit,
            platforms: offered.platforms,
        }),
        Err(unoffered) => unoffered,
    }
}

async fn core_source<E: Context>(ctx: Ctx<E>) -> Told<tells::CoreSource> {
    match ctx.catalog().core_source().await {
        Ok(source) => Reply::Answered(CoreSource {
            source: source.map(abi::open::Open::from),
        }),
        Err(refusal) => Reply::Refused(refusal),
    }
}

async fn catalog_put<E: Context>(ctx: Ctx<E>, caller: Caller, request: Request) -> Response {
    let mut upload = Upload::of(request);
    let reply = catalog_upload(&ctx, &caller, &mut upload.body).await;
    upload.answer(reply)
}

async fn catalog_upload<E: Context>(
    ctx: &Ctx<E>,
    caller: &Caller,
    body: &mut (impl tokio::io::AsyncRead + Unpin),
) -> Reply<Submitted> {
    let put = match verified_put(ctx, caller, body).await {
        Ok(put) => put,
        Err(unput) => return unput.reply(),
    };
    if let Err(refusal) = names_each_once(&put.entries) {
        return Reply::Refused(refusal);
    }
    let of_a_core = put.entries.iter().all(|entry| entry.kind == CORE_KIND);
    let framed = match of_a_core {
        true => Ok(ctx.catalog().framed_core(&put.entries).await),
        false => framed_apps(ctx, &put.asker, put.entries.clone()).await,
    };
    let mut framed = match framed {
        Ok(Ok(framed)) => framed,
        Ok(Err(refusal)) => return Reply::Refused(refusal),
        Err(error) => return failed(error),
    };
    let staged = ctx
        .blobs()
        .stage(&put.entries, &mut framed, put.last_landing);
    let staged = match staged.await {
        Ok(staged) => staged,
        Err(refusal) => return Reply::Refused(refusal),
    };
    submit_staged(ctx, put.asker, put.frame, staged).await
}

/// A put from the disk carries no bytes, so one that repeated a blob would cost its sender nothing and
/// this node the blob each time.
fn names_each_once(entries: &[blob::contract::Entry]) -> Result<(), Refusal> {
    let blobs: BTreeSet<BlobId> = entries.iter().map(|entry| entry.id).collect();
    if blobs.len() < entries.len() {
        let twice = "a put from this node's catalog names each blob once";
        return Err(Refusal::new(reason::INVALID_INPUT, twice));
    }
    Ok(())
}

async fn framed_apps<E: Context>(
    ctx: &Ctx<E>,
    asker: &Asker,
    entries: Vec<blob::contract::Entry>,
) -> crate::Result<Result<Framed, Refusal>> {
    let shelf = match ctx.catalog().listed().await {
        Ok(shelf) => shelf,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let framed = asker.offload(move || shelf.framed_for(&entries)).await?;
    Ok(framed.map(|framed| -> Framed { Box::new(std::io::Cursor::new(framed)) }))
}

async fn blob_put_part<E: Context>(ctx: Ctx<E>, caller: Caller, request: Request) -> Response {
    let mut upload = Upload::of(request);
    let reply = put_part(&ctx, &caller, &mut upload.body).await;
    upload.answer(reply)
}

async fn put_part<E: Context>(
    ctx: &Ctx<E>,
    caller: &Caller,
    body: &mut (impl tokio::io::AsyncRead + Unpin),
) -> Reply<PartPut> {
    use tokio::io::AsyncReadExt as _;
    let mut body = body;
    let put = match verified_put(ctx, caller, &mut body).await {
        Ok(put) => put,
        Err(unput) => return unput.reply(),
    };
    let from = match body.read_u64_le().await {
        Ok(from) => from,
        Err(error) => {
            return Reply::Refused(Refusal::new(
                reason::INVALID_INPUT,
                format!("the part does not say where in the put it starts: {error}"),
            ));
        }
    };
    let _staging = caller.held().keeps_files(1);
    let _gathering = caller
        .held()
        .keeps(blob::service::most_gathered(&put.entries));
    let parted = ctx
        .blobs()
        .stage_part(put.id, &put.entries, from, &mut body, put.last_landing)
        .await;
    let (staged, settling) = match parted {
        Ok(blob::service::Parted::Held(held)) => return Reply::Answered(PartPut::Held(held)),
        Ok(blob::service::Parted::Whole { staged, settling }) => (staged, settling),
        Ok(blob::service::Parted::Taken(settled)) => return taken_before(settled),
        Err(refusal) => return Reply::Refused(refusal),
    };
    let submitted = submit_staged(ctx, put.asker, put.frame, staged).await;
    settling.settle(submit_outcome(&submitted));
    match submitted {
        Reply::Answered(submitted) => Reply::Answered(PartPut::Submitted(submitted)),
        Reply::Refused(refusal) => Reply::Refused(refusal),
        Reply::Full(sentence) => Reply::Full(sentence),
        Reply::Failed(sentence) => Reply::Failed(sentence),
    }
}

fn taken_before(settled: Result<(), Refusal>) -> Reply<PartPut> {
    match settled {
        Ok(()) => Reply::Answered(PartPut::Submitted(Submitted::Pooled)),
        Err(refusal) => Reply::Refused(refusal),
    }
}

fn submit_outcome(submitted: &Reply<Submitted>) -> Result<(), Refusal> {
    match submitted {
        Reply::Answered(_) => Ok(()),
        Reply::Refused(refusal) => Err(refusal.clone()),
        Reply::Full(sentence) | Reply::Failed(sentence) => {
            Err(Refusal::new(reason::NOT_FOUND, sentence.clone()))
        }
    }
}

type UploadChunk = fn(Result<Bytes, axum::Error>) -> std::io::Result<Bytes>;

type UploadStream =
    futures::stream::Fuse<futures::stream::Map<axum::body::BodyDataStream, UploadChunk>>;

struct Upload {
    version: Version,
    body: tokio_util::io::StreamReader<UploadStream, Bytes>,
}

impl Upload {
    fn of(request: Request) -> Upload {
        let version = request.version();
        let chunk: UploadChunk = upload_chunk;
        let stream = request.into_body().into_data_stream().map(chunk).fuse();
        Upload {
            version,
            body: tokio_util::io::StreamReader::new(stream),
        }
    }

    fn answer<T: BorshSerialize>(self, reply: Reply<T>) -> Response {
        use futures::stream::FusedStream as _;
        let mut response = reply.into_response();
        let read_to_its_end = self.body.get_ref().is_terminated();
        let shares_its_connection = self.version < Version::HTTP_2;
        let ends_its_connection = !read_to_its_end && shares_its_connection;
        if ends_its_connection {
            response.headers_mut().insert(
                axum::http::header::CONNECTION,
                HeaderValue::from_static("close"),
            );
        }
        response
    }
}

fn upload_chunk(chunk: Result<Bytes, axum::Error>) -> std::io::Result<Bytes> {
    chunk.map_err(std::io::Error::other)
}

struct VerifiedPut {
    asker: Asker,
    frame: Bytes,
    id: host::SubmissionId,
    entries: Vec<blob::contract::Entry>,
    last_landing: u64,
}

enum Unput {
    Refused(Refusal),
    Failed(crate::Error),
}

impl Unput {
    fn reply<T>(self) -> Reply<T> {
        match self {
            Unput::Refused(refusal) => Reply::Refused(refusal),
            Unput::Failed(error) => failed(error),
        }
    }
}

/// Takes the node's state only once the put is read, and lets it go before the blobs follow: an
/// upload comes in as slowly as its sender likes.
/// Whoever may read no blob of this network leaves none here either, not even until their put is
/// refused.
async fn verified_put<E: Context>(
    ctx: &Ctx<E>,
    caller: &Caller,
    body: &mut (impl tokio::io::AsyncRead + Unpin),
) -> Result<VerifiedPut, Unput> {
    let frame = framed_put(caller.held(), body)
        .await
        .map_err(Unput::Refused)?;
    let proven = ctx.proven(frame.clone()).await;
    let (submission, asker) = proven.map_err(Unput::Failed)?.map_err(Unput::Refused)?;
    let view = ctx.view().map_err(Unput::Failed)?;
    let role = view
        .source()
        .roles()
        .bound(role::BLOBS)
        .cloned()
        .map_err(Unput::Refused)?;
    let entries = put_entries(&role, &submission).map_err(Unput::Refused)?;
    let id = submission.id();
    let fresh = view
        .source()
        .fresh(submission.anchor, &id)
        .map_err(|error| Unput::Failed(error.into()))?;
    fresh.map_err(Unput::Refused)?;
    let newest = ctx.newest().map_err(Unput::Failed)?;
    let key = submission.signer.clone();
    let judging = crate::readers::admit(&asker, newest, key, ctx.now(), (), |()| Reading::Blob);
    let judged = judging.await.map_err(Unput::Failed)?;
    judged.map_err(Unput::Refused)?;
    asker.recognised();
    Ok(VerifiedPut {
        asker,
        frame,
        id,
        entries,
        last_landing: submission.anchor.height + host::ANCHOR_WINDOW,
    })
}

async fn submit_staged<E: Context>(
    ctx: &Ctx<E>,
    asker: Asker,
    frame: Bytes,
    staged: blob::service::Staged,
) -> Reply<Submitted> {
    let ctx = ctx.clone().asked_by(asker);
    let submitted = ctx.submit(frame, Preconfirm::Off).await;
    if let Ok(Err(_)) = &submitted {
        staged.refused();
    }
    taken(submitted)
}

async fn framed_put(
    held: &connections::Held,
    body: &mut (impl tokio::io::AsyncRead + Unpin),
) -> Result<Bytes, Refusal> {
    use tokio::io::AsyncReadExt as _;
    let unread = |error: std::io::Error| {
        Refusal::new(
            reason::INVALID_INPUT,
            format!("the upload does not open with a framed put: {error}"),
        )
    };
    let len = body.read_u32_le().await.map_err(unread)? as usize;
    let fits = len <= SUBMIT_BYTES;
    if !fits {
        return Err(Refusal::new(
            reason::CAPACITY,
            format!("the put frame is {len} bytes and a frame is at most {SUBMIT_BYTES}"),
        ));
    }
    let kept = held.keeps(len as u64);
    let mut frame = vec![0u8; len];
    body.read_exact(&mut frame).await.map_err(unread)?;
    Ok(kept.with(Bytes::from(frame)))
}

fn put_entries(
    role: &str,
    submission: &host::Submission,
) -> Result<Vec<blob::contract::Entry>, Refusal> {
    let to_the_blobs_program = submission.target == role;
    if !to_the_blobs_program {
        return Err(Refusal::new(
            reason::INVALID_INPUT,
            format!(
                "an upload carries a put to {role}, not to {}",
                submission.target
            ),
        ));
    }
    match abi::decode(&submission.payload)? {
        blob::contract::Op::Put { blobs } => Ok(blobs),
        blob::contract::Op::Receipt { .. }
        | blob::contract::Op::Taken { .. }
        | blob::contract::Op::Release { .. }
        | blob::contract::Op::Index { .. }
        | blob::contract::Op::List { .. }
        | blob::contract::Op::Unlist { .. }
        | blob::contract::Op::Copies { .. }
        | blob::contract::Op::Stow { .. }
        | blob::contract::Op::Stand { .. }
        | blob::contract::Op::Offer { .. } => Err(Refusal::new(
            reason::INVALID_INPUT,
            "an upload carries a put, and this op of the blobs program is none",
        )),
    }
}

async fn blobs_held<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<Vec<bool>> {
    let ids: Vec<BlobId> = match abi::decode(&body) {
        Ok(ids) => ids,
        Err(refusal) => return Reply::Refused(refusal),
    };
    answered(held_each(&ctx, ids).await)
}

async fn held_each<E: Context>(
    ctx: &Ctx<E>,
    ids: Vec<BlobId>,
) -> crate::Result<host::Result<Vec<bool>>> {
    let view = ctx.view()?;
    let now = ctx.now();
    let reading = ctx.asker().offload(move || {
        let source = view.source();
        let handle = tokio::runtime::Handle::current();
        ids.iter()
            .map(|id| handle.block_on(source.readable(id, now)))
            .collect()
    });
    reading.await
}

async fn blobs_missing<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<MissingPage> {
    let MissingAsk { after, limit } = match abi::decode(&body) {
        Ok(ask) => ask,
        Err(refusal) => return Reply::Refused(refusal),
    };
    let most = crate::blocks::listed_limit(limit).max(1) as u64;
    let view = match ctx.view() {
        Ok(view) => view,
        Err(error) => return failed(error),
    };
    let page = move || {
        let (missing, next) = view.source().missing_among(after, most)?;
        Ok::<_, host::Error>(MissingPage { missing, next })
    };
    answered(ctx.asker().offload(page).await)
}

async fn programs<E: Context>(ctx: Ctx<E>, Pass { reader, asker }: Pass) -> Response {
    let ctx = ctx.asked_by(asker);
    let newest = match ctx.newest() {
        Ok(newest) => newest,
        Err(error) => return failed::<()>(error).into_response(),
    };
    let unread = crate::readers::unread(ctx.asker(), newest.clone(), reader, ctx.now());
    let unread = match unread.await {
        Ok(Ok(unread)) => unread,
        Ok(Err(refusal)) => return Reply::<()>::Refused(refusal).into_response(),
        Err(error) => return failed::<()>(error).into_response(),
    };
    let reading = move || newest.programs_read(&unread);
    match ctx.asker().offload(reading).await {
        Ok(Ok(encoded)) => Encoded(encoded).into_response(),
        Ok(Err(error)) => failed::<()>(error).into_response(),
        Err(error) => failed::<()>(error).into_response(),
    }
}

/// `/v1/changes/<program>`: each block that writes to `program`, as a
/// `Change`; `?keys` asks for the keys alone, every value `None` (a client
/// that re-reads what moved, as the app does, never reads the values). A
/// block that writes nothing there is a ping, and so is the block that
/// closes each epoch. Every ping carries its block's height; a client that
/// stops draining for a whole epoch is cut (`changes::written`).
async fn changes<E: Context>(
    ctx: Ctx<E>,
    Path(program): Path<ProgramId>,
    RawQuery(query): RawQuery,
    Pass { reader, asker }: Pass,
    upgrade: Upgrade,
) -> Response {
    let ctx = ctx.asked_by(asker);
    let program = match admitted(&ctx, reader.clone(), program, whole).await {
        Ok(program) => program,
        Err(refused) => return refused,
    };
    let follower = Follower {
        ctx: ctx.clone(),
        reader,
        program: program.clone(),
    };
    let keys = keys_asked(query.as_deref());
    let subscription = ctx.subscribe(program, keys);
    upgrade
        .protocols([SOCKET_PROTOCOL])
        .on_upgrade(move |socket| stream(socket, subscription, Some(follower)))
}

/// Who follows a program's changes, judged again before each is told.
struct Follower<E: Context> {
    ctx: Ctx<E>,
    reader: Vec<u8>,
    program: ProgramId,
}

impl<E: Context> Follower<E> {
    async fn refused(&self) -> Option<Message> {
        let Ok(newest) = self.ctx.newest() else {
            return Some(closing());
        };
        let (asker, now) = (self.ctx.asker(), self.ctx.now());
        let (reader, program) = (self.reader.clone(), self.program.clone());
        match crate::readers::admit(asker, newest, reader, now, program, whole).await {
            Ok(Ok(_)) => None,
            Ok(Err(refusal)) => Some(Message::Close(Some(CloseFrame {
                code: close_code::POLICY,
                reason: refusal.sentence.into(),
            }))),
            Err(_) => Some(Message::Close(None)),
        }
    }
}

/// `/v1/watch/<program>`: the program's changes and the socket's standing queries, at each block;
/// `?flushed` watches the flushed layer instead, the confirmed state and the predicted frames
/// whose ops flush: each such frame as `Pushed::Flushed` once predicted, each block once the layer
/// is rebuilt over it, and of either only the keys that moved from what the socket was told.
async fn watching<E: Context>(
    ctx: Ctx<E>,
    Path(program): Path<ProgramId>,
    RawQuery(query): RawQuery,
    Pass { reader, asker }: Pass,
    upgrade: Upgrade,
) -> Response {
    let ctx = ctx.asked_by(asker);
    let follow = match followed(query.as_deref(), program) {
        Ok(follow) => follow,
        Err(refusal) => return Reply::<()>::Refused(refusal).into_response(),
    };
    match watched(ctx, Arc::default(), follow, reader).await {
        Ok(watching) => upgrade
            .protocols([SOCKET_PROTOCOL])
            .on_upgrade(move |socket| crate::standing::serve(socket, watching)),
        Err(refused) => refused,
    }
}

async fn watched<E: Context>(
    ctx: Ctx<E>,
    writing: Arc<Writing>,
    asked: Follow,
    reader: Vec<u8>,
) -> Result<Watching<E>, Response> {
    let keys = asked.keys;
    let watched = match asked.flushed {
        true => Watched::Flushed,
        false => Watched::Confirmed,
    };
    let follow = crate::standing::Follow::of(asked, reader.clone())
        .map_err(|refusal| Reply::<()>::Refused(refusal).into_response())?;
    admitted(&ctx, reader, follow.program.clone(), whole).await?;
    Ok(ctx.watch(writing, keys, watched, follow))
}

fn followed(query: Option<&str>, program: ProgramId) -> Result<Follow, abi::Refusal> {
    let words = query.unwrap_or_default().split('&');
    let prefixes = words
        .filter_map(|word| word.strip_prefix("prefix="))
        .map(hex::decode)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| abi::Refusal::new(abi::reason::WRONG_STATE, "a prefix is not hex"))?;
    let writes = match prefixes.is_empty() {
        true => Writes::Every,
        false => Writes::Under(prefixes),
    };
    Ok(Follow {
        program,
        keys: asked(query, "keys"),
        flushed: asked(query, "flushed"),
        writes,
        seed: asked(query, "seed"),
    })
}

fn keys_asked(query: Option<&str>) -> bool {
    asked(query, "keys")
}

pub(crate) fn asked(query: Option<&str>, word: &str) -> bool {
    query.is_some_and(|query| query.split('&').any(|asked| asked == word))
}

async fn heads<E: Context>(ctx: Ctx<E>, upgrade: Upgrade) -> Response {
    let subscription = ctx.subscribe_heads();
    upgrade
        .protocols([SOCKET_PROTOCOL])
        .on_upgrade(move |socket| stream(socket, subscription, None::<Follower<E>>))
}

enum Next {
    Published(Published),
    Frame,
    Stopping,
    Stopped,
    Ended,
}

async fn stream<E>(socket: Socket, subscription: Subscription, follower: Option<Follower<E>>)
where
    E: Context,
{
    let (client, frames) = socket.split();
    streamed(client, frames, subscription, follower).await
}

async fn streamed<E, C, F, Failed>(
    mut client: C,
    mut frames: F,
    subscription: Subscription,
    follower: Option<Follower<E>>,
) where
    E: Context,
    C: futures::Sink<Message> + Unpin,
    F: futures::Stream<Item = Result<Message, Failed>> + Unpin,
{
    let Subscription {
        mut changes,
        writing,
        mut cut,
    } = subscription;
    // the node is stopping: what is queued still goes, then the goodbye
    let mut stopping = false;
    loop {
        let next = tokio::select! {
            dropped = &mut cut, if !stopping => match dropped {
                Ok(()) => Next::Stopping,
                Err(_) => Next::Ended,
            },
            published = changes.next() => published.map_or(Next::Stopped, Next::Published),
            frame = frames.next() => match frame {
                Some(Ok(_)) => Next::Frame,
                Some(Err(_)) | None => Next::Ended,
            },
        };
        let refused = match (&next, &follower) {
            (Next::Published(_), Some(follower)) => follower.refused().await,
            _ => None,
        };
        if let Some(refused) = refused {
            let _ = client.send(refused).await;
            return;
        }
        let (height, message) = match next {
            Next::Published(Published::Change(change)) => {
                (change.height, Message::Binary(abi::encode(&change).into()))
            }
            Next::Published(Published::Head(head)) => {
                (head.height, Message::Binary(abi::encode(&head).into()))
            }
            Next::Published(Published::Ping(height)) => (
                height,
                Message::Ping(Bytes::copy_from_slice(&height.to_le_bytes())),
            ),
            Next::Stopping => {
                stopping = true;
                continue;
            }
            Next::Stopped => return goodbye(client).await,
            Next::Frame => continue,
            Next::Ended => return,
        };
        // a client that stopped reading holds the send: its cut ends it
        writing.begin_queued(height);
        let send = client.send(message);
        pin_mut!(send);
        loop {
            tokio::select! {
                sent = &mut send => match sent {
                    Ok(()) => break,
                    Err(_) => return,
                },
                dropped = &mut cut, if !stopping => match dropped {
                    Ok(()) => stopping = true,
                    Err(_) => return,
                },
            }
        }
        writing.end();
    }
}

pub(crate) async fn goodbye(mut client: impl futures::Sink<Message> + Unpin) {
    let _ = client.send(closing()).await;
}

fn closing() -> Message {
    let stopped = CloseFrame {
        code: close_code::AWAY,
        reason: "the node stopped".into(),
    };
    Message::Close(Some(stopped))
}

async fn blocks<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<Page> {
    let page: Blocks = match abi::decode(&body) {
        Ok(page) => page,
        Err(refusal) => return Reply::Refused(refusal),
    };
    match ctx.blocks(page).await {
        Ok(page) => Reply::Answered(page),
        Err(error) => failed(error),
    }
}

async fn block<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<Option<Finalized>> {
    let ask: BlockAsk = match abi::decode(&body) {
        Ok(ask) => ask,
        Err(refusal) => return Reply::Refused(refusal),
    };
    match ctx.block(ask).await {
        Ok(block) => Reply::Answered(block),
        Err(error) => failed(error),
    }
}

async fn block_facts<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<FactsPage> {
    let ask: FactsAsk = match abi::decode(&body) {
        Ok(ask) => ask,
        Err(refusal) => return Reply::Refused(refusal),
    };
    match ctx.block_facts(ask).await {
        Ok(page) => Reply::Answered(page),
        Err(error) => failed(error),
    }
}

async fn txs<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<TxPage> {
    let range: TxRange = match abi::decode(&body) {
        Ok(range) => range,
        Err(refusal) => return Reply::Refused(refusal),
    };
    match ctx.txs(range).await {
        Ok(page) => Reply::Answered(page),
        Err(error) => failed(error),
    }
}

async fn tx<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<Option<Located>> {
    let ask: TxAsk = match abi::decode(&body) {
        Ok(ask) => ask,
        Err(refusal) => return Reply::Refused(refusal),
    };
    match ctx.tx(ask).await {
        Ok(tx) => Reply::Answered(tx),
        Err(error) => failed(error),
    }
}

async fn tx_find<E: Context>(
    ctx: Ctx<E>,
    Pass { reader, asker }: Pass,
    Capped(body): Capped,
) -> Result<Reply<TxFound>, Response> {
    let ctx = ctx.asked_by(asker);
    let ask: TxFind = match abi::decode(&body) {
        Ok(ask) => ask,
        Err(refusal) => return Ok(Reply::Refused(refusal)),
    };
    let ask = admitted(&ctx, reader, ask, |_| Reading::Frame).await?;
    Ok(match ctx.tx_find(ask).await {
        Ok(found) => Reply::Answered(found),
        Err(error) => failed(error),
    })
}

async fn tx_end<E: Context>(
    ctx: Ctx<E>,
    Pass { reader, asker }: Pass,
    Capped(body): Capped,
) -> Result<Reply<Option<abi::open::Open<TxEnd>>>, Response> {
    let ctx = ctx.asked_by(asker);
    let ask: TxEndAsk = match abi::decode(&body) {
        Ok(ask) => ask,
        Err(refusal) => return Ok(Reply::Refused(refusal)),
    };
    let ask = admitted(&ctx, reader, ask, |_| Reading::Frame).await?;
    Ok(match ctx.tx_end(ask).await {
        Ok(end) => Reply::Answered(end.map(abi::open::Open::from)),
        Err(error) => failed(error),
    })
}

async fn activity<E: Context>(
    ctx: Ctx<E>,
    Capped(body): Capped,
) -> Reply<crate::wire::activity::Reply> {
    let query: crate::wire::activity::Query = match abi::decode(&body) {
        Ok(query) => query,
        Err(refusal) => return Reply::Refused(refusal),
    };
    match ctx.activity(query).await {
        Ok(Ok(reply)) => Reply::Answered(reply),
        Ok(Err(refusal)) => Reply::Refused(refusal),
        Err(error) => failed(error),
    }
}

async fn prove<E: Context>(
    ctx: Ctx<E>,
    Pass { reader, asker }: Pass,
    Capped(body): Capped,
) -> Result<Reply<light::Proved>, Response> {
    let ctx = ctx.asked_by(asker);
    let asked: light::Prove = match abi::decode(&body) {
        Ok(asked) => asked,
        Err(refusal) => return Ok(Reply::Refused(refusal)),
    };
    if let Some(refusal) = overlong(&asked) {
        return Ok(Reply::Refused(refusal));
    }
    let asked = admitted(&ctx, reader, asked, rows).await?;
    Ok(match ctx.prove(asked).await {
        Ok(proved) => proven(proved),
        Err(error) => failed(error),
    })
}

async fn prove_changes<E: Context>(
    ctx: Ctx<E>,
    Capped(body): Capped,
) -> Reply<abi::prove::Changes> {
    let asked: abi::prove::ProveChanges = match abi::decode(&body) {
        Ok(asked) => asked,
        Err(refusal) => return Reply::Refused(refusal),
    };
    if let Some(refusal) = pageless(asked.limit) {
        return Reply::Refused(refusal);
    }
    match ctx.prove_changes(asked).await {
        Ok(Ok(changes)) => Reply::Answered(changes),
        Ok(Err(unbuilt)) => Reply::Refused(Refusal::new(reason::NOT_FOUND, unbuilt.to_string())),
        Err(error) => failed(error),
    }
}

async fn kept_changes<E: Context>(
    ctx: Ctx<E>,
    Capped(body): Capped,
) -> Reply<crate::wire::KeptChanges> {
    let asked: crate::wire::KeptAfter = match abi::decode(&body) {
        Ok(asked) => asked,
        Err(refusal) => return Reply::Refused(refusal),
    };
    if let Some(refusal) = pageless(asked.limit) {
        return Reply::Refused(refusal);
    }
    match ctx.kept_changes(asked).await {
        Ok(kept) => Reply::Answered(kept),
        Err(error) => failed(error),
    }
}

fn pageless(limit: u32) -> Option<Refusal> {
    let sentence = "a page of changes holds at least one";
    (limit == 0).then(|| Refusal::new(reason::INVALID_INPUT, sentence.to_owned()))
}

async fn prove_pinned<E: Context>(
    ctx: Ctx<E>,
    Pass { reader, asker }: Pass,
    Capped(body): Capped,
) -> Result<Reply<light::Proved>, Response> {
    let ctx = ctx.asked_by(asker);
    let asked: crate::wire::PinnedProve = match abi::decode(&body) {
        Ok(asked) => asked,
        Err(refusal) => return Ok(Reply::Refused(refusal)),
    };
    if let Some(refusal) = overlong(&asked.prove) {
        return Ok(Reply::Refused(refusal));
    }
    let asked = admitted(&ctx, reader, asked, |asked| rows(&asked.prove)).await?;
    Ok(match ctx.prove_pinned(asked).await {
        Ok(Ok(proved)) => proven(proved),
        Ok(Err(refusal)) => Reply::Refused(refusal),
        Err(error) => failed(error),
    })
}

fn overlong(asked: &light::Prove) -> Option<Refusal> {
    let most = crate::wire::MOST_LISTED;
    let over = asked.rows.len() > most as usize;
    over.then(|| {
        Refusal::new(
            reason::CAPACITY,
            format!("a proof holds at most {most} rows"),
        )
    })
}

fn proven(
    proved: std::result::Result<light::Proved, crate::crosspond::Unbuilt>,
) -> Reply<light::Proved> {
    match proved {
        Ok(proved) => Reply::Answered(proved),
        Err(crate::crosspond::Unbuilt::State(error)) => Reply::Failed(error.to_string()),
        Err(unbuilt @ crate::crosspond::Unbuilt::Unopened) => {
            Reply::Refused(Refusal::new(reason::NOT_YET, unbuilt.to_string()))
        }
        Err(unbuilt) => Reply::Refused(Refusal::new(reason::NOT_FOUND, unbuilt.to_string())),
    }
}

async fn logs<E: Context>(ctx: Ctx<E>) -> Reply<Vec<String>> {
    Reply::Answered(ctx.logs())
}

async fn slow_blocks<E: Context>(
    ctx: Ctx<E>,
    Asked(ask): Asked<tells::SlowBlocks>,
) -> Told<tells::SlowBlocks> {
    match ctx.slow_blocks(ask).await {
        Ok(page) => Reply::Answered(page),
        Err(error) => failed(error),
    }
}

async fn traffic<E: Context>(
    ctx: Ctx<E>,
    Asked(ask): Asked<tells::Traffic>,
) -> Told<tells::Traffic> {
    match ctx.traffic(ask).await {
        Ok(Ok(page)) => Reply::Answered(page),
        Ok(Err(refusal)) => Reply::Refused(refusal),
        Err(error) => failed(error),
    }
}

async fn storage<E: Context>(
    ctx: Ctx<E>,
    Asked(ask): Asked<tells::Storage>,
) -> Told<tells::Storage> {
    match ctx.storage(ask).await {
        Ok(page) => Reply::Answered(page),
        Err(error) => failed(error),
    }
}

async fn health<E: Context>(
    ctx: Ctx<E>,
    axum::extract::Query(query): axum::extract::Query<Vec<(String, String)>>,
) -> Response {
    let asked = match crate::health::Asked::read(query) {
        Ok(asked) => asked,
        Err(error) => return crate::health::refused(StatusCode::BAD_REQUEST, error),
    };
    match ctx.health(asked).await {
        Ok(Ok(health)) => crate::health::answered(&health),
        Ok(Err(error)) => crate::health::refused(StatusCode::BAD_REQUEST, error),
        Err(error) => crate::health::unread(&error),
    }
}

async fn admin<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<()> {
    let not_ours = || {
        Reply::Refused(Refusal::new(
            reason::INVALID_INPUT,
            "an admin verb is signed by the node's own key",
        ))
    };
    match Frame::signer(&body) {
        Ok((_, signer)) if signer == ctx.identity() => {}
        Ok(_) => return not_ours(),
        Err(refusal) => return Reply::Refused(refusal),
    }
    let submission = match node::verify(&body, &ctx.network_id()) {
        Ok(submission) => submission,
        Err(refusal) => return Reply::Refused(refusal),
    };
    let addressed_to_admin = submission.target == crate::wire::ADMIN;
    if !addressed_to_admin {
        return not_ours();
    }
    let fresh = match ctx.fresh(&submission) {
        Ok(fresh) => fresh,
        Err(error) => return failed(error),
    };
    if let Err(refusal) = fresh {
        return Reply::Refused(refusal);
    }
    let verb: Admin = match abi::decode(&submission.payload) {
        Ok(verb) => verb,
        Err(refusal) => return Reply::Refused(refusal),
    };
    match verb {
        Admin::Shutdown => {
            ctx.shut_down();
            Reply::Answered(())
        }
        Admin::LogFilter(directives) => match ctx.retune(&directives) {
            Ok(()) => Reply::Answered(()),
            Err(error) => Reply::Refused(Refusal::new(reason::INVALID_INPUT, error)),
        },
    }
}

async fn consent<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Reply<Consented> {
    let signed = node_signed(&ctx, &body, crate::wire::CONSENT, "a consent ask");
    let payload = match signed {
        Ok(payload) => payload,
        Err(reply) => return reply,
    };
    match abi::decode::<ConsentAsk>(&payload) {
        Ok(asked) => ctx
            .consent(&asked)
            .map_or_else(Reply::Refused, Reply::Answered),
        Err(refusal) => Reply::Refused(refusal),
    }
}

pub(crate) fn consented(
    key: &commonware_cryptography::ed25519::PrivateKey,
    network: &str,
    asked: &ConsentAsk,
) -> Consented {
    use commonware_cryptography::Signer as _;
    let public = key.public_key().as_ref().to_vec();
    let admission = abi::kernel::identity::Admission {
        network: network.as_bytes().to_vec(),
        scheme: abi::Scheme::Ed25519,
        key: public.clone(),
        generation: asked.generation,
        account: asked.account,
        expires_at: asked.expires_at,
    };
    let proof = key.sign(
        abi::kernel::identity::CONSENT_NAMESPACE,
        &admission.preimage(),
    );
    Consented {
        key: public,
        proof: proof.as_ref().to_vec(),
    }
}

fn node_signed<E: Context, T>(
    ctx: &Ctx<E>,
    body: &[u8],
    target: &str,
    what: &str,
) -> Result<Vec<u8>, Reply<T>> {
    let own = match Frame::signer(body) {
        Ok((_, signer)) => ctx.signs_as_node(&signer),
        Err(refusal) => return Err(Reply::Refused(refusal)),
    };
    if !own {
        return Err(Reply::Refused(Refusal::new(
            reason::UNAUTHORIZED,
            format!("{what} is signed by the node's own key"),
        )));
    }
    let submission = match node::verify(body, &ctx.network_id()) {
        Ok(submission) => submission,
        Err(refusal) => return Err(Reply::Refused(refusal)),
    };
    let addressed = submission.target == target;
    if !addressed {
        return Err(Reply::Refused(Refusal::new(
            reason::INVALID_INPUT,
            format!("{what} is addressed to {target}"),
        )));
    }
    let fresh = match ctx.fresh(&submission) {
        Ok(fresh) => fresh,
        Err(error) => return Err(failed(error)),
    };
    if let Err(refusal) = fresh {
        return Err(Reply::Refused(refusal));
    }
    Ok(submission.payload)
}

fn sync_form_asked(query: Option<&str>) -> statesync::Form {
    match asked(query, "zstd") {
        true => statesync::Form::Zstd,
        false => statesync::Form::Plain,
    }
}

async fn sync<E: Context>(
    ctx: Ctx<E>,
    RawQuery(query): RawQuery,
    Capped(body): Capped,
) -> Response {
    let request: SyncRequest = match abi::decode(&body) {
        Ok(request) => request,
        Err(refusal) => return Reply::<()>::Refused(refusal).into_response(),
    };
    match ctx.sync(request, sync_form_asked(query.as_deref())).await {
        Ok(response) => coding::as_it_is(Reply::Answered(response)),
        Err(error) => failed::<()>(error).into_response(),
    }
}

struct Open {
    tips: tokio::sync::watch::Receiver<u64>,
    held: Held,
}

struct Held {
    _hold: statesync::Holding,
    height: u64,
    opened: Instant,
    ended: &'static str,
    tally: Arc<AtomicU64>,
}

impl Held {
    fn new(held: crate::HeldHead, opened: Instant, tally: Arc<AtomicU64>) -> Held {
        Held {
            _hold: held.hold,
            height: held.height,
            opened,
            ended: "connection_ended",
            tally,
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        tracing::debug!(
            target: "ducktape::sync",
            event = "sync_hold_ended",
            height = self.height,
            open_ms = self.opened.elapsed().as_millis() as u64,
            reason = self.ended,
            "a join's hold on this node's state ended"
        );
        self.tally.fetch_add(1, Ordering::Relaxed);
    }
}

async fn sync_hold<E: Context>(ctx: Ctx<E>) -> Response {
    let opened = Instant::now();
    let tips = ctx.tips();
    let (head, held) = match ctx.held_head().await {
        Ok(held) => held,
        Err(error) => return failed::<()>(error).into_response(),
    };
    let head = Bytes::from(length_framed(&abi::encode(&head)));
    let number = held.number.to_string();
    let open = Open {
        tips,
        held: Held::new(held, opened, ctx.holds_ended()),
    };
    let heights = futures::stream::unfold(open, applied);
    let answer = futures::stream::once(async move { Ok::<_, std::io::Error>(head) }).chain(heights);
    let named = [(crate::wire::HOLD_HEADER, number)];
    coding::as_it_is((StatusCode::OK, named, Body::from_stream(answer)))
}

async fn blobs_hold<E: Context>(ctx: Ctx<E>, Capped(body): Capped) -> Response {
    let admitted = match ctx.admit_hold(body).await {
        Ok(Ok(admitted)) => admitted,
        Ok(Err(refusal)) => return Reply::<()>::Refused(refusal).into_response(),
        Err(error) => return failed::<()>(error).into_response(),
    };
    let retention = ctx.blobs().store().retention();
    let reaches = match retention.hold_until(admitted.from, admitted.lapses_past) {
        Ok(reaches) => reaches,
        Err(error) => return failed::<()>(error).into_response(),
    };
    let tips = ctx.tips();
    let now = Bytes::from(length_framed(&tips.borrow().to_le_bytes()));
    let whole = reaches == admitted.from;
    let open = Retained {
        tips,
        lapses_past: admitted.lapses_past,
        whole: whole.then(|| (admitted.from, retention.let_go())),
    };
    let first = futures::stream::once(async move { Ok::<_, std::io::Error>(now) });
    let heights = first.chain(futures::stream::unfold(open, retained_heights));
    let told = [(crate::wire::HOLD_REACHES_HEADER, reaches.to_string())];
    coding::as_it_is((StatusCode::OK, told, Body::from_stream(heights)))
}

struct Retained {
    tips: tokio::sync::watch::Receiver<u64>,
    lapses_past: u64,
    /// The height a hold keeps every blob from, and how far the store has let blobs go since.
    whole: Option<(u64, tokio::sync::watch::Receiver<u64>)>,
}

/// Each height until the hold lapses, or ends because it does not reach its own height any more: its
/// holder asks again and is told how far it does.
async fn retained_heights(mut open: Retained) -> Option<(std::io::Result<Bytes>, Retained)> {
    let Retained {
        tips,
        lapses_past,
        whole,
    } = &mut open;
    let cut_short = async move {
        match whole {
            Some((from, let_go)) => drop(let_go.wait_for(|past| *past > *from).await),
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        () = cut_short => return None,
        changed = tips.changed() => changed.ok()?,
    }
    let height = *tips.borrow_and_update();
    let lapsed = height > *lapses_past;
    if lapsed {
        return None;
    }
    let line = Bytes::from(length_framed(&height.to_le_bytes()));
    Some((Ok(line), open))
}

async fn applied(mut open: Open) -> Option<(std::io::Result<Bytes>, Open)> {
    if open.tips.changed().await.is_err() {
        open.held.ended = "node_stopped";
        return None;
    }
    let height = *open.tips.borrow_and_update();
    let line = Bytes::from(length_framed(&height.to_le_bytes()));
    Some((Ok(line), open))
}

fn length_framed(bytes: &[u8]) -> Vec<u8> {
    let mut framed = (bytes.len() as u32).to_le_bytes().to_vec();
    framed.extend_from_slice(bytes);
    framed
}

async fn snapshot<E: Context>(
    ctx: Ctx<E>,
    RawQuery(query): RawQuery,
    Capped(body): Capped,
) -> Response {
    let ask: crate::wire::snapshot::Ask = match abi::decode(&body) {
        Ok(ask) => ask,
        Err(refusal) => return Reply::<()>::Refused(refusal).into_response(),
    };
    let Some(held) = ctx.snapshot().await else {
        let none = Refusal::new(reason::NOT_FOUND, "this node keeps no snapshot");
        return Reply::<()>::Refused(none).into_response();
    };
    let parts = Parts::asked(query.as_deref());
    match crate::snapshot::served(held, ask, parts, ctx.asker().clone()).await {
        Ok(Some(answer)) => coding::as_it_is((StatusCode::OK, Body::from_stream(answer))),
        Ok(None) => {
            let unread = "this node's snapshot holds packs, and the ask names none";
            Reply::<()>::Refused(Refusal::new(reason::NOT_FOUND, unread)).into_response()
        }
        Err(error) => failed::<()>(error).into_response(),
    }
}

async fn metrics<E: Context>(ctx: Ctx<E>) -> Response {
    match ctx.metrics().await {
        Ok(text) => text.into_response(),
        Err(error) => failed::<()>(error).into_response(),
    }
}

async fn p2p<E: Context>(ctx: Ctx<E>, upgrade: Upgrade) -> Response {
    let mesh = ctx.mesh();
    upgrade.on_upgrade(move |socket| crate::transport::inbound_websocket(socket, mesh))
}

/// The UDP port a client dials for live tracks, `None` when the node runs no QUIC door.
async fn live_port<E: Context>(ctx: Ctx<E>) -> Reply<Option<u16>> {
    Reply::Answered(ctx.live_port())
}

async fn halo_self<E: Context>(ctx: Ctx<E>) -> Reply<crate::wire::HaloSelf> {
    Reply::Answered(ctx.halo_self())
}

async fn halo_door<E: Context>(
    ctx: Ctx<E>,
    RawQuery(query): RawQuery,
) -> Reply<Option<abi::open::Open<crate::wire::HaloDoor>>> {
    let Some(told) = ctx.halo_door() else {
        return Reply::Answered(None);
    };
    let settled = query.as_deref() == Some("settled");
    let door = match settled {
        true => told.settled().await,
        false => told.now(),
    };
    Reply::Answered(Some(door.into()))
}

async fn listed<E: Context>(ctx: Ctx<E>) -> crate::node_halo::Answer {
    crate::node_halo::answered(ctx.node_halo()).await
}

async fn lane_call<E: Context>(
    ctx: Ctx<E>,
    Pass { reader, asker }: Pass,
    Capped(body): Capped,
) -> Result<Reply<Vec<u8>>, Response> {
    let ctx = ctx.asked_by(asker);
    let call: crate::wire::LaneCall = match abi::decode(&body) {
        Ok(call) => call,
        Err(refusal) => return Ok(Reply::Refused(refusal)),
    };
    let call = admitted(&ctx, reader, call, |_| Reading::Lane).await?;
    Ok(match crate::lane_call::called(&ctx.halo(), call).await {
        Ok(answer) => Reply::Answered(answer),
        Err(refusal) => Reply::Refused(refusal),
    })
}

async fn live_socket<E: Context>(ctx: Ctx<E>, upgrade: Upgrade) -> Response {
    let live = ctx.live();
    crate::live::ws_upgrade(upgrade).on_upgrade(move |socket| live.serve_ws(socket))
}

async fn halo_relay<E: Context>(ctx: Ctx<E>, upgrade: Upgrade) -> Response {
    ctx.halo().relaying().upgraded(upgrade)
}

const CLIENT_IP: &str = "cf-connecting-ip";

async fn seen(caller: Caller, headers: HeaderMap) -> Response {
    let Some(peer) = caller.peer() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    seen_from(&headers, peer.ip()).to_string().into_response()
}

fn seen_from(headers: &HeaderMap, peer: IpAddr) -> IpAddr {
    headers
        .get(CLIENT_IP)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(peer.to_canonical())
}

#[cfg(test)]
mod tests {
    mod as_kept;
    mod half_sent;
    mod sections;
    mod zstd_batches;

    use std::collections::BTreeMap;

    use axum::body::Body;

    use super::*;

    const CAP: usize = 16;

    #[test]
    fn a_sync_is_answered_packed_only_to_an_ask_whose_route_says_so() {
        let (older, word) = route::SYNC_ZSTD.split_once('?').unwrap();
        assert_eq!(older, route::SYNC);
        assert_eq!(sync_form_asked(None), statesync::Form::Plain);
        assert_eq!(sync_form_asked(Some("later")), statesync::Form::Plain);
        for asked in [word, &format!("{word}&later")] {
            assert_eq!(sync_form_asked(Some(asked)), statesync::Form::Zstd);
        }
    }

    #[test]
    fn a_put_from_the_catalog_names_each_blob_once() {
        let kept = |bytes: &[u8]| {
            let framed = blob::frame(CORE_KIND, bytes).unwrap();
            blob::contract::Entry::of(&framed).unwrap()
        };
        let (node, halo) = (kept(b"a node"), kept(b"a halo"));
        assert!(names_each_once(&[node.clone(), halo.clone()]).is_ok());
        let twice = names_each_once(&[node.clone(), halo, node]).unwrap_err();
        assert_eq!(twice.reason, reason::INVALID_INPUT);
    }

    async fn read(bytes: usize) -> Result<Capped<CAP>, Reply<()>> {
        let request = Request::new(Body::from(vec![0; bytes]));
        Capped::<CAP>::from_request(request, &()).await
    }

    type E = node::Steady<commonware_runtime::tokio::Context>;

    struct Stalled(Option<tokio::sync::oneshot::Sender<()>>);

    impl futures::Sink<Message> for Stalled {
        type Error = std::convert::Infallible;

        fn poll_ready(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            if let Some(began) = self.0.take() {
                let _ = began.send(());
            }
            std::task::Poll::Pending
        }

        fn start_send(self: std::pin::Pin<&mut Self>, _: Message) -> Result<(), Self::Error> {
            Ok(())
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Pending
        }

        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Pending
        }
    }

    fn wrote(height: u64) -> changes::Wrote<E> {
        changes::Wrote {
            head: crate::wire::Head {
                height,
                id: [0; 32],
                time: height,
            },
            root: abi::Root([0; 32]),
            writes: Default::default(),
            changed: Default::default(),
            places: Default::default(),
            view: None,
        }
    }

    #[tokio::test]
    async fn a_changes_socket_whose_client_stops_reading_ends_at_the_epoch_close_past_its_stall() {
        let network = consensus::Network { epoch_length: 4 };
        let (feed, fanout) = changes::Changes::<E>::new(network);
        let subscription = feed.subscribe(changes::Follows::Heads);
        let (began, stalled) = tokio::sync::oneshot::channel();
        let unread = futures::stream::pending::<Result<Message, std::convert::Infallible>>();
        let socket = async {
            let follower = None::<Follower<E>>;
            streamed(Stalled(Some(began)), unread, subscription, follower).await;
            feed.hang_up().await;
        };
        let blocks = async {
            feed.wrote(wrote(1));
            stalled.await.unwrap();
            for height in 2..=7 {
                feed.wrote(wrote(height));
            }
        };
        tokio::join!(changes::fan(fanout), socket, blocks);
    }

    #[tokio::test]
    async fn a_failed_reply_says_its_sentence_as_plain_text() {
        let response = Reply::<()>::Failed("the pool stopped".to_owned()).into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let kind = &response.headers()[axum::http::header::CONTENT_TYPE];
        assert!(kind.to_str().unwrap().starts_with("text/plain"), "{kind:?}");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"the pool stopped");
    }

    #[tokio::test]
    async fn an_upload_read_to_its_end_keeps_its_http1_connection_and_any_other_ends_it() {
        use tokio::io::AsyncReadExt as _;
        let upload = |version: Version| {
            let request = Request::builder()
                .version(version)
                .body(Body::from(vec![1u8; 4]))
                .unwrap();
            Upload::of(request)
        };
        let closes = |response: Response| {
            let connection = response.headers().get(axum::http::header::CONNECTION);
            connection.map(|value| value.to_str().unwrap().to_owned())
        };
        let refusal = || Refusal::new(reason::ANCHOR, "the put can no longer land");

        let mut whole = upload(Version::HTTP_11);
        let mut read = Vec::new();
        whole.body.read_to_end(&mut read).await.unwrap();
        let refused = whole.answer(Reply::<()>::Refused(refusal()));
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        assert_eq!(closes(refused), None, "nothing is left on the connection");

        let mut part = upload(Version::HTTP_11);
        let mut opening = [0u8; 2];
        part.body.read_exact(&mut opening).await.unwrap();
        let held = part.answer(Reply::Answered(Submitted::Pooled));
        assert_eq!(held.status(), StatusCode::OK);
        assert_eq!(closes(held).as_deref(), Some("close"));

        let mut unended = upload(Version::HTTP_11);
        let mut every_byte = [0u8; 4];
        unended.body.read_exact(&mut every_byte).await.unwrap();
        let answered = unended.answer(Reply::Answered(Submitted::Pooled));
        assert_eq!(
            closes(answered).as_deref(),
            Some("close"),
            "the node never saw the body end"
        );

        let old = upload(Version::HTTP_10).answer(Reply::<()>::Refused(refusal()));
        assert_eq!(closes(old).as_deref(), Some("close"));
        let streamed = upload(Version::HTTP_2).answer(Reply::<()>::Refused(refusal()));
        assert_eq!(
            closes(streamed),
            None,
            "HTTP/2 resets the stream, not the connection"
        );
    }

    #[tokio::test]
    async fn a_hold_ends_once_the_tip_passes_where_its_anchor_lapses() {
        let (tips, watching) = tokio::sync::watch::channel(4);
        let open = Retained {
            tips: watching,
            lapses_past: 5,
            whole: None,
        };
        let mut heights = std::pin::pin!(futures::stream::unfold(open, retained_heights));
        tips.send_replace(5);
        assert!(
            heights.next().await.is_some(),
            "the hold goes on at the height its anchor lapses after"
        );
        tips.send_replace(6);
        assert!(heights.next().await.is_none(), "past it the hold ends");
    }

    #[tokio::test]
    async fn a_hold_ends_once_blobs_released_past_its_height_may_have_left() {
        let (tips, watching) = tokio::sync::watch::channel(4);
        let (let_go, past) = tokio::sync::watch::channel(0);
        let open = Retained {
            tips: watching,
            lapses_past: 100,
            whole: Some((3, past)),
        };
        let mut heights = std::pin::pin!(futures::stream::unfold(open, retained_heights));
        let_go.send_replace(3);
        tips.send_replace(5);
        assert!(
            heights.next().await.is_some(),
            "the hold keeps what was released past 3"
        );
        let_go.send_replace(4);
        tips.send_replace(6);
        assert!(heights.next().await.is_none(), "it keeps that no more");
    }

    #[test]
    fn a_consent_is_the_node_keys_signature_over_the_admission_it_names() {
        use commonware_codec::{Copying, DecodeExt as _};
        use commonware_cryptography::{Signer as _, Verifier as _};
        let key = commonware_cryptography::ed25519::PrivateKey::from_seed(7);
        let asked = crate::wire::ConsentAsk {
            account: 21,
            generation: 3,
            expires_at: u64::MAX,
        };
        let consented = super::consented(&key, "net", &asked);
        assert_eq!(consented.key, key.public_key().as_ref());
        let admission = abi::kernel::identity::Admission {
            network: b"net".to_vec(),
            scheme: abi::Scheme::Ed25519,
            key: consented.key.clone(),
            generation: 3,
            account: 21,
            expires_at: u64::MAX,
        };
        let proof =
            commonware_cryptography::ed25519::Signature::decode(Copying(&consented.proof[..]))
                .unwrap();
        assert!(key.public_key().verify(
            abi::kernel::identity::CONSENT_NAMESPACE,
            &admission.preimage(),
            &proof
        ));
    }

    #[tokio::test]
    async fn capabilities_answers_every_name_the_node_serves() {
        let response = capabilities().await.into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body = http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes();
        let names: Vec<String> = abi::decode(&body).unwrap();
        let served = [
            crate::wire::capabilities::FLUSHED,
            crate::wire::capabilities::READS,
            crate::wire::capabilities::LANE_CALL,
            crate::wire::capabilities::FOLLOW,
            crate::wire::capabilities::SESSION,
            crate::wire::capabilities::SESSION_FOLLOWS,
            crate::wire::capabilities::SESSION_LANES,
            crate::wire::capabilities::READ_PROTOCOL,
            crate::wire::capabilities::TX_FIND,
            crate::wire::capabilities::BLOBS_RANGES_ZSTD,
            crate::wire::capabilities::BLOBS_SIZES,
            crate::wire::capabilities::TELLS,
        ];
        assert_eq!(names, served.map(str::to_owned));
    }

    #[tokio::test]
    async fn a_body_within_its_cap_is_read_whole() {
        let Ok(Capped(body)) = read(CAP).await else {
            panic!("a body at the cap is read");
        };
        assert_eq!(body.len(), CAP);
    }

    #[tokio::test]
    async fn a_body_over_its_cap_is_refused_for_capacity() {
        let Err(Reply::Refused(refusal)) = read(CAP + 1).await else {
            panic!("a body over the cap is refused");
        };
        assert_eq!(refusal.reason, reason::CAPACITY);
    }

    #[tokio::test]
    async fn seen_answers_the_cloudflare_client_ip_when_it_reads_and_else_the_peer() {
        let router = Router::new().route(halo::SEEN_ROUTE, get(seen));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let port = Port {
            listener,
            connections: Arc::default(),
        };
        let router = router.into_make_service_with_connect_info::<Caller>();
        tokio::spawn(async move { axum::serve(Listening(port), router).await });
        let url = format!("http://{address}{}", halo::SEEN_ROUTE);
        let client = reqwest::Client::new();
        let mut answers = Vec::new();
        for header in [
            None,
            Some("203.0.113.9"),
            Some(" 2001:db8::7 "),
            Some("not an ip"),
        ] {
            let mut asked = client.get(&url);
            if let Some(value) = header {
                asked = asked.header(CLIENT_IP, value);
            }
            answers.push(asked.send().await.unwrap().text().await.unwrap());
        }
        assert_eq!(
            answers,
            ["127.0.0.1", "203.0.113.9", "2001:db8::7", "127.0.0.1"]
        );
    }

    #[test]
    fn a_streamed_blob_answer_is_the_bytes_of_the_whole_one() {
        let page = vec![
            node_client::wire::Served::Held(b"page 1\x00a".to_vec()),
            node_client::wire::Served::Absent,
            node_client::wire::Served::Held(Vec::new()),
        ];
        let mut streamed = (page.len() as u32).to_le_bytes().to_vec();
        for read in &page {
            for part in encoded(read.clone()) {
                streamed.extend_from_slice(&part);
            }
        }
        assert_eq!(streamed, abi::encode(&page));
    }

    #[tokio::test]
    async fn over_an_introduced_link_a_route_for_whoever_is_linked_with_directly_is_refused() {
        use tower::ServiceExt as _;

        let direct = Router::new().route("/where", get(async || "here"));
        let routes = Router::new()
            .route("/card", get(async || "pond"))
            .merge(but_over_an_introduced_link(direct));
        let connections = Arc::new(connections::Connections::default());
        let asked = async |route: &str, held: connections::Held| {
            let mut request = Request::new(Body::empty());
            *request.uri_mut() = route.parse().unwrap();
            Caller::of(held, None).asks(request.extensions_mut());
            routes.clone().oneshot(request).await.unwrap().status()
        };
        let introduced = || connections.open_introduced();
        assert_eq!(asked("/card", introduced()).await, StatusCode::OK);
        assert_eq!(asked("/where", introduced()).await, StatusCode::BAD_REQUEST);
        assert_eq!(asked("/where", connections.open(0)).await, StatusCode::OK);
    }

    const PAST_AXUM_DEFAULT_LIMIT: usize = (2 << 20) + 1;

    #[tokio::test]
    async fn a_route_reads_what_a_submission_may_carry_and_refuses_a_byte_more() {
        let body = |bytes: usize| Request::new(Body::from(vec![0; bytes]));
        let read: Result<Capped, Reply<()>> =
            Capped::from_request(body(SUBMIT_BODY_BYTES), &()).await;
        assert!(read.is_ok_and(|Capped(read)| read.len() == SUBMIT_BODY_BYTES));
        let read: Result<Capped, Reply<()>> =
            Capped::from_request(body(SUBMIT_BODY_BYTES + 1), &()).await;
        let Err(Reply::Refused(refusal)) = read else {
            panic!("a body longer than any submission is refused");
        };
        assert_eq!(refusal.reason, reason::CAPACITY);
    }

    #[tokio::test]
    async fn a_body_past_the_frameworks_default_limit_is_read_whole() {
        use tower::ServiceExt as _;

        let router = Router::new().route(
            "/whole",
            post(|Capped(body): Capped| async move { body.len().to_string() }),
        );
        let asked = Request::post("/whole").body(Body::from(vec![0u8; PAST_AXUM_DEFAULT_LIMIT]));
        let response = router.oneshot(asked.unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let read = http_body_util::BodyExt::collect(response.into_body());
        let read = read.await.unwrap().to_bytes();
        assert_eq!(read, PAST_AXUM_DEFAULT_LIMIT.to_string());
    }

    struct Caught(
        &'static str,
        tokio::sync::mpsc::UnboundedSender<BTreeMap<String, String>>,
    );

    struct Fields(BTreeMap<String, String>);

    impl tracing::field::Visit for Fields {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.insert(field.name().to_owned(), value.to_owned());
        }

        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            self.0.insert(field.name().to_owned(), value.to_string());
        }

        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().to_owned(), format!("{value:?}"));
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Caught {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fields = Fields(BTreeMap::new());
            event.record(&mut fields);
            fields
                .0
                .insert("level".to_owned(), event.metadata().level().to_string());
            let named = fields.0.get("event").is_some_and(|event| event == self.0);
            if named {
                let _ = self.1.send(fields.0);
            }
        }
    }

    const BLOCK: Duration = Duration::from_millis(250);

    #[test]
    fn slow_requests_in_one_block_make_one_line_with_their_count_and_a_quiet_block_none() {
        use tracing_subscriber::layer::SubscriberExt as _;
        let (caught, mut lines) = tokio::sync::mpsc::unbounded_channel();
        let subscriber = tracing_subscriber::registry().with(Caught("request_slow", caught));
        tracing::subscriber::with_default(subscriber, || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            runtime.block_on(async {
                let (answered, answers) = tokio::sync::mpsc::unbounded_channel();
                let (tips, tipped) = tokio::sync::watch::channel(0);
                let lining = tokio::spawn(slow_lines(|| BLOCK, answers, tipped, Arc::default()));
                let requests = [
                    (BLOCK * 2, "/v1/query"),
                    (BLOCK * 5, "/v1/tx"),
                    (BLOCK * 3, "/v1/query"),
                    (BLOCK, "/v1/status"),
                ];
                for (spent, route) in requests {
                    let route = route.to_owned();
                    answered.send(Answered { route, spent }).unwrap();
                }
                tips.send_replace(1);
                let line = lines.recv().await.unwrap();
                assert_eq!(line["height"], "1");
                assert_eq!(line["count"], "3");
                assert_eq!(line["max_ms"], (BLOCK * 5).as_millis().to_string());
                assert_eq!(line["slowest"], "/v1/tx");
                tips.send_replace(2);
                drop(tips);
                lining.await.unwrap();
                assert!(
                    lines.try_recv().is_err(),
                    "a block with no slow request writes nothing"
                );
            });
        });
    }

    fn open(tips: tokio::sync::watch::Receiver<u64>, height: u64, tally: &Arc<AtomicU64>) -> Open {
        let held = crate::HeldHead {
            height,
            number: 0,
            hold: Box::new(()),
        };
        Open {
            tips,
            held: Held::new(held, Instant::now(), tally.clone()),
        }
    }

    #[test]
    fn a_hold_says_once_when_it_ends_at_which_height_and_why() {
        use futures::StreamExt as _;
        use tracing_subscriber::layer::SubscriberExt as _;
        let (caught, mut lines) = tokio::sync::mpsc::unbounded_channel();
        let subscriber = tracing_subscriber::registry().with(Caught("sync_hold_ended", caught));
        tracing::subscriber::with_default(subscriber, || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            runtime.block_on(async {
                let tally: Arc<AtomicU64> = Arc::default();
                let (tips, _) = tokio::sync::watch::channel(7);
                let mut heights = Box::pin(futures::stream::unfold(
                    open(tips.subscribe(), 7, &tally),
                    applied,
                ));
                tips.send_replace(8);
                assert!(heights.next().await.is_some());
                assert!(lines.try_recv().is_err(), "an open hold says nothing");
                drop(heights);
                let line = lines.recv().await.unwrap();
                assert_eq!(line["level"], "DEBUG");
                assert_eq!(line["height"], "7");
                assert_eq!(line["reason"], "connection_ended");
                assert!(line.contains_key("open_ms"));
                let heights = futures::stream::unfold(open(tips.subscribe(), 8, &tally), applied);
                drop(tips);
                assert_eq!(heights.count().await, 0);
                let line = lines.recv().await.unwrap();
                assert_eq!(line["height"], "8");
                assert_eq!(line["reason"], "node_stopped");
                assert!(lines.try_recv().is_err(), "each hold says it once");
                assert_eq!(tally.load(Ordering::Relaxed), 2);
            });
        });
    }

    #[test]
    fn holds_ended_in_one_block_make_one_info_line_with_their_count_and_a_quiet_block_none() {
        use tracing_subscriber::layer::SubscriberExt as _;
        let (caught, mut lines) = tokio::sync::mpsc::unbounded_channel();
        let subscriber = tracing_subscriber::registry().with(Caught("sync_holds_ended", caught));
        tracing::subscriber::with_default(subscriber, || {
            let (tips, _) = tokio::sync::watch::channel(0);
            let tally: Arc<AtomicU64> = Arc::default();
            for height in 0..3 {
                drop(open(tips.subscribe(), height, &tally));
            }
            holds_closed(&tally, 5);
            let line = lines.try_recv().unwrap();
            assert_eq!(line["level"], "INFO");
            assert_eq!(line["height"], "5");
            assert_eq!(line["count"], "3");
            holds_closed(&tally, 6);
            assert!(
                lines.try_recv().is_err(),
                "a block with no ended hold writes nothing"
            );
        });
    }
}
