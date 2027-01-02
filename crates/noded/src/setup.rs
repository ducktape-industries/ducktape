//! A workspace that has neither founded nor joined a network: the node prints a setup code and
//! answers only setup asks, each taken once under that code, until a founding makes the genesis with
//! an app's key as the founder. They come at its address or over halo, where it links by the key the
//! code is met by (`SetupCode::met_by`): an app that was given the code alone has a coordinator
//! introduce them, and reads the node's own key over that link (`/v1/access`).
use std::convert::Infallible;
use std::future::Future;
use std::net::{SocketAddr, TcpListener as Bound};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ::halo::{Class, Door as HaloDoor, Halo, Lane, Udp};
use abi::Refusal;
use abi::founding::Opened;
use abi::role::halo::Coordinators;

use axum::Router;
use axum::extract::{RawQuery, State};
use axum::http::HeaderValue;
use axum::http::header::CONNECTION;
use axum::middleware::map_response;
use axum::response::Response;
use axum::routing::get;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use connections::http::{Caller, Door, Listening, Port};
use inbox::Inbox;
use node_seal::SetupCode;
use router_port::RouterPort;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::Workspace;
use crate::catalog::Shelf;
use crate::catalog::online::{Fetch, Online};
use crate::founder::words::{Both, Phrase, fault, phrase, unread};
use crate::founder::{Ended, Founder, Host, NO_NETWORK, Naming, Node, Opening, Procedure as _};
use crate::founding::{Founding, Validator};
use crate::server::called;
use crate::wire::{SetupAnswer, SetupAsk, route};
use crate::{Context, Error, Result};

const HOST_FOLDERS: [&str; 9] = [
    "/usr", "/bin", "/sbin", "/etc", "/lib", "/lib64", "/opt", "/System", "/Library",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Programs {
    Folder(PathBuf),
    Released,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetUp {
    Founded {
        network: String,
        halo: Option<String>,
    },
}

type Asked = (SetupAsk, oneshot::Sender<SetupAnswer>);

type Soon<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

type Running<'a> = Soon<'a, std::result::Result<SetUp, Phrase>>;

const TARGET: &str = "ducktape::setup";
/// How long after the release channel named nobody it is asked again who introduces this computer.
const ASKED_AGAIN: Duration = Duration::from_secs(5);
/// How long the router has to take its port back as setup ends: the network's node, which starts next, asks for one of
/// its own.
const GIVEN_BACK: Duration = Duration::from_secs(1);
const CHAIN: &str = "setup";
const JOIN_REFUSED: &str = "a node runs its own halo; a computer that runs only a halo joins with `halo --join <member> --owner <account>`";

#[derive(Clone)]
struct Reached {
    node: PrivateKey,
    coordinators: watch::Receiver<Coordinators>,
}

/// How the setup loop ended.
enum End {
    Founded(SetUp),
    /// Nobody is left who could ask.
    Unasked,
    Signalled,
}

/// What the setup loop heard next.
enum Heard {
    /// An ask an app sent.
    Asked(Asked),
    /// The founding made its genesis.
    Founded(std::result::Result<SetUp, Phrase>),
    /// The release said who introduces this computer.
    Introduced(Coordinators),
}

/// Waits to be set up, and answers the network founded here; none where `signalled` ended the wait. Either way the app's
/// link is closed and the router asked to take its port back before this returns.
#[allow(clippy::too_many_arguments)]
pub async fn set_up<E: Context>(
    mut context: E,
    workspace: &Workspace,
    http: Bound,
    halo: SocketAddr,
    programs: &Programs,
    code: SetupCode,
    web: node_home::Web,
    asks_router: bool,
    signalled: impl Future<Output = ()>,
) -> Result<Option<SetUp>> {
    let mut signalled = std::pin::pin!(signalled);
    let identity = workspace.identity_or_create(&mut context)?;
    http.set_nonblocking(true)?;
    let listener = TcpListener::from_std(http)?;
    let (asks, mut asked) = inbox::open::<Asked>();
    let listed = introducers(workspace, programs)?;
    let known = listed.clone().unwrap_or_default();
    let (reach, router_port) = reaching(&context, &code, &known, asks_router)?;
    let (held, coordinators) = watch::channel(known);
    let reached = Reached {
        node: identity.clone(),
        coordinators,
    };
    let answer = move |ask| {
        let asks = asks.clone();
        async move { asks.ask(|reply| (ask, reply)).await }
    };
    let routes = Router::new()
        .route(route::ACCESS, get(access))
        .with_state(reached)
        .merge(crate::founder::channel::routes(code, answer));
    let lane = crate::halo::bind(reach.plane())?;
    let lane = tokio::spawn(crate::halo::served(lane, called(routes.clone())));
    let routes = routes.layer(map_response(last_on_its_connection));
    let app = called(web.served(routes).layer(node_home::cors()));
    let online = Arc::new(Online::new(
        node_home::release::Channel::of_this_build(),
        workspace.dir(),
    ));
    let page = page_in(programs, &online);
    let takes_page = web.takes_archives();
    if takes_page {
        web.awaits(&page);
    }
    let port = Port {
        listener,
        connections: reach.connections().clone(),
    };
    let server = Server::start(port, app);
    let published = crate::founding::published(halo);
    workspace.forget_founding()?;
    let mut placing = JoinSet::new();
    if takes_page {
        placing.spawn(page_of(web.clone(), page, programs.clone(), online.clone()));
    }
    let mut ids = context.child("foundings");
    let mut founder = Arc::new(Founder::new(ids.next_u64(), PROGRAMS_STEP));
    let waiting = async {
        let mut founding: Option<Running<'_>> = None;
        let mut introduced: Option<Soon<'_, Coordinators>> = match listed {
            Some(_) => None,
            None => Some(Box::pin(named_by_the_release(&context, &online))),
        };
        loop {
            let heard = tokio::select! {
                asked = asked.recv() => match asked {
                    Some(asked) => Heard::Asked(asked),
                    None => return End::Unasked,
                },
                founded = soon(&mut founding) => Heard::Founded(founded),
                named = soon(&mut introduced) => Heard::Introduced(named),
            };
            let (ask, reply) = match heard {
                Heard::Asked(asked) => asked,
                Heard::Founded(Ok(done)) => return End::Founded(done),
                Heard::Founded(Err(why)) => {
                    founding = None;
                    founder.rejected(why);
                    continue;
                }
                Heard::Introduced(named) => {
                    introduced = None;
                    reach.coordinate(seating::coordinator_seats(&named));
                    held.send_replace(named);
                    continue;
                }
            };
            if let Some(refusal) = crate::founder::watch_refusal(&ask) {
                reply.send(refusal).ok();
                continue;
            }
            let catalog = || async {
                match &founding {
                    Some(_) => online.listed().await,
                    None => online.newest().await,
                }
            };
            let answer = match ask {
                SetupAsk::Join(_) => SetupAnswer::Refused(JOIN_REFUSED.to_owned()),
                SetupAsk::Catalog => match fetched(programs, catalog()).await {
                    Ok(folder) => match crate::catalog::offered_in(&folder) {
                        Ok(offered) => SetupAnswer::Catalog(offered),
                        Err(error) => SetupAnswer::Refused(error.to_string()),
                    },
                    Err(error) => SetupAnswer::Refused(error.to_string()),
                },
                SetupAsk::Shapes(asked) => match fetched(programs, catalog()).await {
                    Ok(folder) => match crate::catalog::shapes_in(&folder, &asked) {
                        Ok(shapes) => SetupAnswer::Shapes(shapes),
                        Err(error) => SetupAnswer::Refused(error.to_string()),
                    },
                    Err(error) => SetupAnswer::Refused(error.to_string()),
                },
                SetupAsk::Onboarding(asked) => {
                    let online = online.clone();
                    tokio::spawn(async move {
                        let answer = match online.listed().await {
                            Ok(shelf) => SetupAnswer::Onboarding(shelf.onboarding(&asked)),
                            Err(refusal) => SetupAnswer::Refused(refusal.sentence),
                        };
                        reply.send(answer).ok();
                    });
                    continue;
                }
                SetupAsk::Watch { .. }
                | SetupAsk::Say { .. }
                | SetupAsk::WatchFor { .. }
                | SetupAsk::SayFor { .. } => {
                    let watches = matches!(ask, SetupAsk::Watch { .. } | SetupAsk::WatchFor { .. });
                    let starts = watches && founding.is_none() && !founder.follows(&ask);
                    if starts {
                        founder = Arc::new(Founder::new(ids.next_u64(), PROGRAMS_STEP));
                        founding = Some(Box::pin(run_founding(
                            founder.clone(),
                            &context,
                            workspace,
                            programs,
                            &online,
                            identity.clone(),
                            published.clone(),
                        )));
                    }
                    let founder = founder.clone();
                    tokio::spawn(async move {
                        let answer = founder.answer(ask).await;
                        let refused =
                            || SetupAnswer::Refused("this request is not part of setup".to_owned());
                        reply.send(answer.unwrap_or_else(refused)).ok();
                    });
                    continue;
                }
            };
            reply.send(answer).ok();
        }
    };
    let end = tokio::select! {
        end = waiting => end,
        () = &mut signalled => End::Signalled,
    };
    let giving_back = router_port.map(|port| tokio::spawn(port.given_back()));
    let serving = server.shut().await;
    founder.close();
    page_given_up(&web, placing);
    drop(held);
    lane.abort();
    reach.hang_up().await;
    let set_up = match end {
        End::Founded(set_up) => tokio::select! {
            drained = drained(&founder, asked, serving) => drained.map(|()| Some(set_up)),
            () = &mut signalled => Ok(None),
        },
        End::Unasked => Err(Error::Setup(
            "setup ended before you created or joined a workspace".to_owned(),
        )),
        End::Signalled => Ok(None),
    };
    if let Some(giving_back) = giving_back {
        tokio::time::timeout(GIVEN_BACK, giving_back).await.ok();
    }
    set_up
}

fn page_in(programs: &Programs, online: &Online) -> String {
    match programs {
        Programs::Folder(folder) => {
            format!("the one in the programs folder {}", folder.display())
        }
        Programs::Released => crate::page::released(online),
    }
}

async fn page_of(web: node_home::Web, page: String, programs: Programs, online: Arc<Online>) {
    let pack = fetched(&programs, online.newest());
    crate::page::from_pack(web, page, pack).await;
}

/// Setup is over, and with it the page's way here. The server ends once it has answered every request it took, so one
/// that waits for the page is answered now: the network's node starts after it.
fn page_given_up(web: &node_home::Web, placing: JoinSet<()>) {
    drop(placing);
    web.gives_up("the workspace was created before the web app was ready");
}

/// The setup server on the port the network's node serves next.
struct Server {
    stop: oneshot::Sender<()>,
    shut: oneshot::Receiver<()>,
    serving: JoinHandle<std::io::Result<()>>,
}

impl Server {
    fn start(port: Port<TcpListener>, app: Router) -> Server {
        let (stop, stopping) = oneshot::channel::<()>();
        let (open, shut) = oneshot::channel::<()>();
        let door = SetupDoor { port, _open: open };
        let app = app.into_make_service_with_connect_info::<Caller>();
        let serving = tokio::spawn(async move {
            let stopped = async {
                stopping.await.ok();
            };
            axum::serve(Listening(door), app)
                .with_graceful_shutdown(stopped)
                .await
        });
        Server {
            stop,
            shut,
            serving,
        }
    }

    /// Returns once the server takes no more connections: one made from then on waits at the port
    /// for the network's node. The requests it already took are still served.
    async fn shut(self) -> JoinHandle<std::io::Result<()>> {
        self.stop.send(()).ok();
        self.shut.await.ok();
        self.serving
    }
}

/// The server's listener, whose drop is what `Server::shut` waits for.
struct SetupDoor {
    port: Port<TcpListener>,
    _open: oneshot::Sender<()>,
}

impl Door for SetupDoor {
    type Io = TcpStream;

    async fn accept(&mut self) -> (TcpStream, Caller) {
        self.port.accept().await
    }
}

/// An answer ends its connection: one kept open would close with this server, under the next ask.
async fn last_on_its_connection(mut answer: Response) -> Response {
    let headers = answer.headers_mut();
    headers.insert(CONNECTION, HeaderValue::from_static("close"));
    answer
}

/// Answers the asks still in the closing server from the founding that ended, until its last
/// request is served: the server waits for each one, and each waits for its answer.
async fn drained(
    founder: &Founder,
    mut asked: Inbox<Asked>,
    mut serving: JoinHandle<std::io::Result<()>>,
) -> Result<()> {
    loop {
        let (ask, reply) = tokio::select! {
            served = &mut serving => {
                served.map_err(|error| Error::Setup(error.to_string()))??;
                return Ok(());
            }
            Some(asked) = asked.recv() => asked,
        };
        let answer = match crate::founder::watch_refusal(&ask) {
            Some(refusal) => Some(refusal),
            None => founder.answer(ask).await,
        };
        let refused = || SetupAnswer::Refused(crate::founder::ALREADY_CREATED.to_owned());
        reply.send(answer.unwrap_or_else(refused)).ok();
    }
}

async fn soon<T>(awaited: &mut Option<Soon<'_, T>>) -> T {
    match awaited.as_mut() {
        Some(awaited) => awaited.as_mut().await,
        None => std::future::pending().await,
    }
}

const PROGRAMS_STEP: Naming = (
    Both::new("Workspace apps", "워크스페이스 앱"),
    Both::new("Checking which apps to install", "설치할 앱을 확인하는 중"),
);

const UNPACKING: Both<&str> = Both::new(
    "Download verified. Unpacking the apps",
    "내려받은 파일을 확인하고 압축을 푸는 중",
);

fn told(fetch: Fetch) -> Phrase {
    match fetch {
        Fetch::Reading => PROGRAMS_STEP.1.into(),
        Fetch::Downloading { got, of: Some(of) } => phrase(
            format!("Downloading apps: {got} of {of} MB"),
            format!("내려받는 중: {of}MB 중 {got}MB"),
        ),
        Fetch::Downloading { got, of: None } => phrase(
            format!("Downloading apps: {got} MB"),
            format!("내려받는 중: {got}MB"),
        ),
        Fetch::Unpacking => UNPACKING.into(),
    }
}

async fn telling(founder: &Founder, mut fetch: watch::Receiver<Fetch>) -> Infallible {
    while fetch.changed().await.is_ok() {
        let now = *fetch.borrow_and_update();
        founder.told(told(now));
    }
    std::future::pending().await
}

#[allow(clippy::too_many_arguments)]
async fn run_founding<E: Context>(
    founder: Arc<Founder>,
    context: &E,
    workspace: &Workspace,
    programs: &Programs,
    online: &Online,
    key: PrivateKey,
    halo: Option<String>,
) -> std::result::Result<SetUp, Phrase> {
    loop {
        let fetching = async {
            fetched(programs, online.newest())
                .await
                .map_err(|error| fault("워크스페이스 앱을 내려받지 못했습니다", error))
        };
        let telling = telling(&founder, online.fetch());
        let fetching = async {
            tokio::select! {
                fetched = fetching => fetched,
                never = telling => match never {},
            }
        };
        let loading = async {
            let folder = fetching.await?;
            let node = Node::before(
                context.child("founding"),
                workspace.clone(),
                &folder,
                key.clone(),
                halo.clone(),
            )
            .map_err(unread)?;
            let procedure = node.procedure()?;
            Ok::<_, Phrase>((node, procedure))
        };
        let (node, procedure) = match founder.first_step(loading).await {
            Ok(loaded) => loaded,
            Err(why) => {
                founder.restarted(why).await;
                continue;
            }
        };
        crate::founder::starts(procedure.level())?;
        let recipient = model_node(context, workspace)
            .map_err(|error| fault("이 컴퓨터의 키를 만들지 못했습니다", error))?;
        let (named, languages) = founder
            .named(recipient)
            .await
            .map_err(|why| fault("이름을 받지 못했습니다", why))?;
        let created = None;
        let opening = Opening::Opened {
            opened: Opened { named, created },
            languages,
        };
        let why = match crate::founder::run_with(&founder, &node, opening, procedure).await {
            Ok(Ended::Found { network, halo }) => return Ok(SetUp::Founded { network, halo }),
            Ok(Ended::Done | Ended::Recover(_)) => NO_NETWORK.into(),
            Err(why) => why,
        };
        founder.restarted(why).await;
    }
}

/// Who introduces a computer waiting here, and with it whom the network it founds starts with, as far as this computer
/// knows; none where its release says.
fn introducers(workspace: &Workspace, programs: &Programs) -> Result<Option<Coordinators>> {
    match programs {
        Programs::Folder(pack) => meeting(workspace, pack).map(Some),
        Programs::Released => Ok(workspace.coordinators()?),
    }
}

/// Whether an app that holds only the code of a computer waiting here finds it. The app asks those its release names, so
/// not where this workspace lists its own, and not where nobody is named.
pub fn is_met_by_its_code(workspace: &Workspace, programs: &Programs) -> Result<bool> {
    let lists_its_own = workspace.coordinators()?.is_some();
    let named = introducers(workspace, programs)?;
    Ok(!lists_its_own && named.is_none_or(|named| !named.list.is_empty()))
}

/// Asked until the release channel names somebody: a computer may start before it is on its network, and nothing tells
/// it when the channel answers again or when a release that names somebody is out.
async fn named_by_the_release<E: Context>(context: &E, online: &Online) -> Coordinators {
    let mut told = false;
    loop {
        let unread = match online.coordinators().await {
            Ok(named) if !named.list.is_empty() => return named,
            Ok(_) => "the newest release names nobody".to_owned(),
            Err(unread) => unread.sentence,
        };
        if !std::mem::replace(&mut told, true) {
            tracing::warn!(target: TARGET, event = "setup_introduced_by_nobody", why = unread, "no app finds this computer by its setup code alone until its release says who introduces them; it is asked again every few seconds");
        }
        context.sleep(ASKED_AGAIN).await;
    }
}

fn reaching<E: Context>(
    context: &E,
    code: &SetupCode,
    listed: &Coordinators,
    asks_router: bool,
) -> Result<(Arc<Halo>, Option<RouterPort>)> {
    let udp = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))?;
    let (door, beside) = crate::door::opened(udp.local_addr()?, asks_router)?.unzip();
    let halo = waiting(context, code, udp.into(), door)?;
    halo.coordinate(seating::coordinator_seats(listed));
    let asked = beside.and_then(|beside| beside.asked(&code.met_by(), halo.outside()).1);
    Ok((Arc::new(halo), asked))
}

/// The halo a node waits on at `udp`, by the key its code is met by, which lets in whoever proves the code.
fn waiting<E: commonware_runtime::Metrics>(
    context: &E,
    code: &SetupCode,
    udp: Udp,
    door: Option<HaloDoor>,
) -> Result<Halo> {
    let met_by = code.met_by();
    let admission = crate::admission::Unfounded {
        code: code.clone(),
        node: met_by.public_key().as_ref().to_vec(),
    };
    let config = ::halo::Config {
        egress_bytes_per_sec: None,
        udp,
        door,
        reach: ::halo::Https::shared(),
        queues: ::halo::Queues::default(),
        admission: Some(Arc::new(admission)),
        connections: halo_node::connections(),
        lanes: Some(vec![Lane {
            name: halo_lane::LANE.to_owned(),
            id: 0,
            cap: Class::Client,
            enabled: true,
            pinned: false,
            since: 0,
        }]),
    };
    Halo::start(&context.child("setup_halo"), met_by, config)
        .map_err(|error| Error::Address(format!("the setup halo: {error}")))
}

async fn access(State(reached): State<Reached>, RawQuery(query): RawQuery) -> String {
    let after = crate::access::after(query.as_deref());
    crate::access::answered(&reached.node, CHAIN, reached.coordinators, after).await
}

pub(crate) fn founding_of(
    folder: &Path,
    network: String,
    founder: &abi::founding::Key,
    picked: &[String],
    node: &[u8],
) -> Result<(Founding, PathBuf)> {
    let (mut founding, base) = Founding::read(&crate::catalog::manifest(folder)?)?;
    crate::catalog::Catalog::read(folder)?.pick(&mut founding, picked)?;
    founding.founder = Some(abi::kernel::identity::Founder {
        scheme: founder.scheme,
        key: founder.founder.clone(),
    });
    founding.network = network;
    founding.time = founder.founded;
    founding.validators = vec![Validator {
        key: hex::encode(node),
        address: None,
        halo: None,
    }];
    Ok((founding, base))
}

/// Where a founded network's nodes meet: what the founder's workspace lists, none included, else
/// what the pack names.
pub(crate) fn meeting(workspace: &Workspace, pack: &Path) -> Result<Coordinators> {
    match workspace.coordinators()? {
        Some(listed) => Ok(listed),
        None => Ok(node_home::coordinators_in(pack)?.unwrap_or_default()),
    }
}

pub(crate) fn seated(workspace: &Workspace) -> Result<(Vec<u8>, Vec<String>)> {
    let halo = workspace.halo().identity()?;
    Ok((halo.public_key().as_ref().to_vec(), host_read(workspace)?))
}

pub(crate) fn model_node<E: Context>(context: &E, workspace: &Workspace) -> Result<Vec<u8>> {
    let halo = workspace.halo().identity_or_create(context.child("halo"))?;
    Ok(halo.public_key().as_ref().to_vec())
}

fn host_read(workspace: &Workspace) -> Result<Vec<String>> {
    let held = std::fs::canonicalize(workspace.dir())?;
    let read = HOST_FOLDERS
        .into_iter()
        .filter(|folder| {
            std::fs::canonicalize(folder).is_ok_and(|folder| !held.starts_with(folder))
        })
        .map(str::to_owned)
        .collect();
    Ok(read)
}

async fn fetched(
    programs: &Programs,
    released: impl Future<Output = std::result::Result<Arc<Shelf>, Refusal>>,
) -> Result<PathBuf> {
    match programs {
        Programs::Folder(folder) => Ok(folder.clone()),
        Programs::Released => {
            let shelf = released
                .await
                .map_err(|refusal| Error::Setup(refusal.sentence))?;
            Ok(shelf.folder().to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use ::halo::nat::{Internet, Kind, Router as HomeRouter};
    use ::halo::{Carries, Coordinator, Halo, Introducer, Seat, Udp};
    use axum::Router;
    use axum::middleware::map_response;
    use axum::routing::post;
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;
    use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
    use node_seal::SetupCode;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::{Notify, mpsc, oneshot};

    use crate::catalog::online::Fetch;
    use crate::founder::Founder;
    use crate::founder::words::{Phrase, phrase};
    use crate::wire::{SetupAnswer, SetupAsk, Watching};

    #[tokio::test]
    async fn a_page_still_on_its_way_keeps_no_founded_network_from_starting() {
        let home = tempfile::tempdir().unwrap();
        let web = node_home::Web::start(&crate::Workspace::at(home.path()), None, None);
        web.awaits("the one under test");
        let port = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = port.local_addr().unwrap();
        let (asked, mut taken) = mpsc::unbounded_channel();
        let heard = move |request: axum::extract::Request| {
            asked.send(()).ok();
            async move { request }
        };
        let routes = web
            .served(Router::new())
            .layer(axum::middleware::map_request(heard))
            .layer(map_response(super::last_on_its_connection));
        let setup = super::Server::start(unbounded(port), routes);
        let mut placing = super::JoinSet::new();
        placing.spawn(std::future::pending());
        let mut waiting = TcpStream::connect(address).await.unwrap();
        let ask = b"GET /app/ HTTP/1.1\r\nhost: node\r\n\r\n";
        waiting.write_all(ask).await.unwrap();
        taken.recv().await.unwrap();

        let serving = setup.shut().await;
        super::page_given_up(&web, placing);
        serving.await.unwrap().unwrap();
        let mut answered = String::new();
        waiting.read_to_string(&mut answered).await.unwrap();
        assert!(answered.starts_with("HTTP/1.1 503"), "{answered}");
        assert!(answered.contains("was created before"), "{answered}");
    }

    fn unbounded(listener: TcpListener) -> super::Port<TcpListener> {
        super::Port {
            listener,
            connections: Default::default(),
        }
    }

    const ASK: &[u8] = b"POST /ask HTTP/1.1\r\nhost: node\r\ncontent-length: 0\r\n\r\n";

    #[tokio::test]
    async fn an_ask_made_once_a_founding_answers_its_end_waits_for_the_networks_node() {
        let port = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        port.set_nonblocking(true).unwrap();
        let node = TcpListener::from_std(port.try_clone().unwrap()).unwrap();
        let address = node.local_addr().unwrap();
        let (asked, mut taken) = mpsc::unbounded_channel();
        let ended = std::sync::Arc::new(Notify::new());
        let end = ended.clone();
        let ask = move || async move {
            asked.send(()).ok();
            end.notified().await;
        };
        let routes = Router::new()
            .route("/ask", post(ask))
            .layer(map_response(super::last_on_its_connection));
        let setup = super::Server::start(unbounded(TcpListener::from_std(port).unwrap()), routes);
        let mut watching = TcpStream::connect(address).await.unwrap();
        watching.write_all(ASK).await.unwrap();
        taken.recv().await.unwrap();

        let serving = setup.shut().await;
        let mut next = TcpStream::connect(address).await.unwrap();
        next.write_all(ASK).await.unwrap();
        ended.notify_one();
        let mut answered = String::new();
        watching.read_to_string(&mut answered).await.unwrap();
        assert!(answered.starts_with("HTTP/1.1 200"), "{answered}");
        assert!(answered.contains("connection: close"), "{answered}");
        serving.await.unwrap().unwrap();

        let (mut taken, _) = node.accept().await.unwrap();
        let mut heard = vec![0; ASK.len()];
        taken.read_exact(&mut heard).await.unwrap();
        assert_eq!(heard, ASK);
    }

    #[tokio::test]
    async fn an_answer_of_the_setup_server_leaves_no_connection_to_ask_on_again() {
        let port = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = port.local_addr().unwrap();
        let routes = Router::new()
            .route("/ask", post(|| async {}))
            .layer(map_response(super::last_on_its_connection));
        let _setup = super::Server::start(unbounded(port), routes);
        let mut asking = TcpStream::connect(address).await.unwrap();
        asking.write_all(ASK).await.unwrap();
        let mut answered = Vec::new();
        while !answered.ends_with(b"\r\n\r\n") {
            assert_ne!(asking.read_buf(&mut answered).await.unwrap(), 0);
        }
        let answered = String::from_utf8(answered).unwrap();
        assert!(answered.contains("connection: close"), "{answered}");
    }

    #[tokio::test]
    async fn an_ask_left_as_the_founding_ends_hears_its_state_before_the_server_closes() {
        const FOUNDING: u64 = 7;
        let founder = Founder::new(FOUNDING, super::PROGRAMS_STEP);
        let (asks, asked) = inbox::open();
        let watching = Watching {
            founding: FOUNDING,
            seen: 0,
        };
        let ask = SetupAsk::Watch {
            level: crate::wire::setup::LEVEL,
            watching,
        };
        let replied = asks.asking(|reply| (ask, reply));
        founder.close();
        let (heard, hearing) = oneshot::channel();
        let serving = tokio::spawn(async move {
            heard.send(replied.await).ok();
            Ok(())
        });
        super::drained(&founder, asked, serving).await.unwrap();
        let answered = hearing.await.unwrap();
        assert!(matches!(answered, Ok(SetupAnswer::Shown(setup)) if setup.founding == FOUNDING));
    }

    #[test]
    fn the_programs_step_says_what_its_fetch_does() {
        let says = |fetch, english: &str, korean: &str| {
            assert_eq!(super::told(fetch), phrase(english, korean));
        };
        assert_eq!(
            super::told(Fetch::Reading),
            Phrase::from(super::PROGRAMS_STEP.1)
        );
        let downloading = Fetch::Downloading {
            got: 3,
            of: Some(9),
        };
        says(
            downloading,
            "Downloading apps: 3 of 9 MB",
            "내려받는 중: 9MB 중 3MB",
        );
        let unsized_download = Fetch::Downloading { got: 3, of: None };
        says(
            unsized_download,
            "Downloading apps: 3 MB",
            "내려받는 중: 3MB",
        );
    }

    #[test]
    fn a_network_meets_where_its_pack_names_unless_its_founder_lists_another_or_none() {
        let listing = |at: &str| {
            let key = "07".repeat(32);
            format!("sequence = 1\n\n[[list]]\nkey = \"{key}\"\nat = \"{at}\"\n")
        };
        let [dir, pack, bare] = [(); 3].map(|()| tempfile::tempdir().unwrap());
        let workspace = crate::Workspace::at(dir.path());
        let met_at = |pack: &std::path::Path| {
            let named = super::meeting(&workspace, pack).unwrap();
            let at = named.list.into_iter().map(|listed| listed.at);
            at.collect::<Vec<_>>()
        };
        let named = pack.path().join("coordinators.toml");
        std::fs::write(named, listing("pack.example:9100")).unwrap();
        assert_eq!(met_at(pack.path()), ["pack.example:9100"]);
        assert!(met_at(bare.path()).is_empty());
        let own = dir.path().join("coordinators.toml");
        std::fs::write(&own, listing("own.example:9100")).unwrap();
        assert_eq!(met_at(pack.path()), ["own.example:9100"]);
        std::fs::write(&own, "").unwrap();
        assert!(met_at(pack.path()).is_empty());
    }

    #[test]
    fn a_code_alone_meets_a_computer_unless_it_lists_its_own_introducers_or_none() {
        let listing = "[[list]]\nkey = \"07\"\nat = \"meets.example:9100\"\n";
        let [dir, pack, bare] = [(); 3].map(|()| tempfile::tempdir().unwrap());
        let workspace = crate::Workspace::at(dir.path());
        let named = |folder: &std::path::Path| super::Programs::Folder(folder.to_owned());
        let met = |programs| super::is_met_by_its_code(&workspace, &programs).unwrap();
        std::fs::write(pack.path().join("coordinators.toml"), listing).unwrap();
        assert!(met(super::Programs::Released));
        assert!(met(named(pack.path())));
        assert!(!met(named(bare.path())));
        for own in [listing, ""] {
            std::fs::write(dir.path().join("coordinators.toml"), own).unwrap();
            assert!(!met(super::Programs::Released));
            assert!(!met(named(pack.path())));
        }
    }

    #[test]
    fn a_computer_stopped_while_it_waits_to_be_set_up_gives_up_its_port_whatever_is_asked_there() {
        let [home, pack] = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let workspace = crate::Workspace::at(home.path());
        let programs = super::Programs::Folder(pack.path().to_owned());
        runtime::Runner::default().start(|context| async move {
            let port = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let address = port.local_addr().unwrap();
            let (stop, stopped) = oneshot::channel::<()>();
            let waiting = super::set_up(
                node::Steady::new(context),
                &workspace,
                port,
                address,
                &programs,
                SetupCode::mint(),
                node_home::Web::start(&workspace, None, None),
                false,
                async {
                    stopped.await.ok();
                },
            );
            let stops = async {
                let mut asking = TcpStream::connect(address).await.unwrap();
                let ask = b"GET /v1/access?after=99 HTTP/1.1\r\nhost: node\r\n\r\n";
                asking.write_all(ask).await.unwrap();
                let another = TcpStream::connect(address).await.unwrap();
                stop.send(()).unwrap();
                (asking, another)
            };
            let (founded, _open) = futures::join!(waiting, stops);
            assert!(founded.unwrap().is_none());
            std::net::TcpListener::bind(address).unwrap();
        });
    }

    /// The two are behind routers of their own, and each knows the introducer alone.
    #[test]
    fn a_device_given_only_the_code_links_with_the_computer_that_waits_under_it() {
        runtime::Runner::default().start(|context| async move {
            let internet = Internet::default();
            let socket = |kind, last| {
                let router = HomeRouter::new(kind, Ipv4Addr::new(203, 0, 113, last), &internet);
                Udp::from(router.behind(9100).unwrap())
            };
            let introducer = PrivateKey::from_seed(99);
            let seat = |key, halo| Seat {
                key,
                halo,
                https: None,
                validator: false,
            };
            let introduces = || {
                let at = "203.0.113.99:9100".to_owned();
                [seat(introducer.public_key(), Some(at))]
            };
            let carries = Carries {
                at_once: 0,
                bytes_each: 0,
                bytes_a_day: 0,
            };
            let _introducer = Coordinator::start(
                &context.child("introducer"),
                introducer.clone(),
                socket(Kind::Open, 99),
                Introducer::unkept(carries),
            )
            .unwrap();
            let code = SetupCode::mint();
            let waits = super::waiting(&context, &code, socket(Kind::Cone, 1), None).unwrap();
            waits.coordinate(introduces());

            let typed = SetupCode::parse(&code.to_string().to_lowercase()).unwrap();
            let met = typed.met_by().public_key();
            let device = PrivateKey::from_seed(21);
            let config = ::halo::Config {
                egress_bytes_per_sec: None,
                udp: socket(Kind::Cone, 21),
                door: None,
                reach: ::halo::Https::shared(),
                queues: ::halo::Queues::default(),
                admission: None,
                connections: Default::default(),
                lanes: None,
            };
            let proof = typed.prove(met.as_ref(), device.public_key().as_ref());
            let halo = Halo::start(&context.child("device"), device.clone(), config).unwrap();
            halo.peer([seat(met.clone(), None)]);
            halo.prove(&met, Some(proof.write()));
            halo.coordinate(introduces());
            let linking = device.public_key();
            tokio::join!(halo.linked(&met), waits.linked(&linking));
        });
    }

    #[test]
    fn a_founders_host_read_holds_no_folder_its_workspace_lies_in() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = crate::Workspace::at(dir.path());
        let read = super::host_read(&workspace).unwrap();
        let held = std::fs::canonicalize(dir.path()).unwrap();
        for folder in &read {
            let folder = std::fs::canonicalize(folder).unwrap();
            assert!(
                !held.starts_with(&folder),
                "{} holds the workspace",
                folder.display()
            );
        }
    }
}
