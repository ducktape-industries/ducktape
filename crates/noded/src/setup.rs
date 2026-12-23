//! A workspace that has neither founded nor joined a network: the node prints a setup code and
//! answers only setup asks, each sealed under that code, until a founding makes the genesis with an
//! app's key as the founder.
use std::convert::Infallible;
use std::future::Future;
use std::net::{SocketAddr, TcpListener as Bound};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use ::halo::{Class, Halo, Lane};
use abi::Refusal;
use abi::founding::{Opened, Start};
use abi::role::halo::Coordinators;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::header::CONNECTION;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::map_response;
use axum::response::Response;
use axum::routing::{get, post};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use node_seal::SetupCode;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::Workspace;
use crate::catalog::Shelf;
use crate::catalog::online::{Fetch, Online};
use crate::founder::{Ended, EntryMode, Founder, Host, Node, Opening, Procedure as _};
use crate::founding::{Founding, Validator};
use crate::wire::{SetupAnswer, SetupAsk, route};
use crate::{Context, Error, LoadConfig, Result};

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

struct Running<'a> {
    mode: EntryMode,
    drive: Pin<Box<dyn Future<Output = std::result::Result<SetUp, String>> + 'a>>,
}

const CHAIN: &str = "setup";
const JOIN_REFUSED: &str = "a node runs its own halo; a computer that runs only a halo joins with `halo --join <member> --owner <account>`";

#[derive(Clone)]
struct Channel {
    code: SetupCode,
    asks: mpsc::Sender<Asked>,
    node: PrivateKey,
    coordinators: watch::Receiver<Coordinators>,
}

/// What the setup loop heard next.
enum Heard {
    /// An ask an app sent.
    Asked(Asked),
    /// The founding made its genesis.
    Founded(std::result::Result<SetUp, String>),
}

#[allow(clippy::too_many_arguments)]
pub async fn set_up<E: Context>(
    mut context: E,
    workspace: &Workspace,
    http: Bound,
    halo: SocketAddr,
    programs: &Programs,
    code: SetupCode,
    web: node_home::Web,
) -> Result<SetUp> {
    let identity = workspace.identity_or_create(&mut context)?;
    http.set_nonblocking(true)?;
    let listener = TcpListener::from_std(http)?;
    let (asks, mut asked) = mpsc::channel::<Asked>(1);
    let listed = workspace.coordinators()?.unwrap_or_default();
    let reach = reaching(&context, &identity, &code, &listed)?;
    let (held, coordinators) = watch::channel(listed);
    let channel = Channel {
        code,
        asks,
        node: identity.clone(),
        coordinators,
    };
    let routes = Router::new()
        .route(route::SETUP, post(answer))
        .route(route::ACCESS, get(access))
        .with_state(channel);
    let lane = crate::halo::bind(&reach, LoadConfig::default().halo_lane_backlog)?;
    let lane = tokio::spawn(crate::halo::served(lane, routes.clone()));
    let routes = routes.layer(map_response(last_on_its_connection));
    let server = Server::start(listener, web.served(routes).layer(node_home::cors()));
    let published = crate::founding::published(halo);
    let online = Arc::new(Online::new(
        crate::catalog::online::published(),
        workspace.dir(),
    ));
    workspace.forget_founding()?;
    let mut ids = context.child("foundings");
    let mut founder = Arc::new(Founder::new(ids.next_u64(), PROGRAMS_STEP));
    let mut founding: Option<Running<'_>> = None;
    let mut set_up = None;
    loop {
        let heard = tokio::select! {
            asked = asked.recv() => match asked {
                Some(asked) => Heard::Asked(asked),
                None => break,
            },
            founded = founded(&mut founding) => Heard::Founded(founded),
        };
        let (ask, reply) = match heard {
            Heard::Asked(asked) => asked,
            Heard::Founded(Ok(done)) => {
                set_up = Some(done);
                break;
            }
            Heard::Founded(Err(why)) => {
                founding = None;
                founder.rejected(why);
                continue;
            }
        };
        let interview = founding
            .as_ref()
            .is_none_or(|run| run.mode == EntryMode::Interview);
        if let Some(refusal) = crate::founder::watch_refusal(&ask, interview) {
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
            SetupAsk::Watch(_)
            | SetupAsk::WatchAt { .. }
            | SetupAsk::Begin(_)
            | SetupAsk::AddModel(_)
            | SetupAsk::Name(_)
            | SetupAsk::OpenDesk
            | SetupAsk::Answer(_)
            | SetupAsk::Keyed(_)
            | SetupAsk::Signed(_)
            | SetupAsk::Restart => {
                if let Some(mode) = EntryMode::requested(&ask) {
                    match &founding {
                        Some(active) if active.mode != mode => {
                            reply.send(SetupAnswer::Refused("An interview is already in progress. Finish it in the app that started it.".into())).ok();
                            continue;
                        }
                        None if !founder.follows(&ask) => {
                            founder = Arc::new(Founder::new(ids.next_u64(), PROGRAMS_STEP));
                            let drive = run_founding(
                                founder.clone(),
                                &context,
                                workspace,
                                programs,
                                &online,
                                identity.clone(),
                                published.clone(),
                                mode,
                            );
                            founding = Some(Running {
                                mode,
                                drive: Box::pin(drive),
                            });
                        }
                        _ => {}
                    }
                }
                let founder = founder.clone();
                tokio::spawn(async move {
                    let answer = founder.answer(ask).await;
                    let refused = || SetupAnswer::Refused("this ask is not a founder's".to_owned());
                    reply.send(answer.unwrap_or_else(refused)).ok();
                });
                continue;
            }
        };
        reply.send(answer).ok();
    }
    let interview = founding
        .as_ref()
        .is_none_or(|run| run.mode == EntryMode::Interview);
    let serving = server.shut().await;
    founder.close();
    drop(founding);
    drop(held);
    lane.abort();
    drop(reach);
    drained(&founder, interview, asked, serving).await?;
    set_up.ok_or_else(|| {
        Error::Setup("setup ended before a network was founded or joined".to_owned())
    })
}

/// The setup server on the port the network's node serves next.
struct Server {
    stop: oneshot::Sender<()>,
    shut: oneshot::Receiver<()>,
    serving: JoinHandle<std::io::Result<()>>,
}

impl Server {
    fn start(listener: TcpListener, app: Router) -> Server {
        let (stop, stopping) = oneshot::channel::<()>();
        let (open, shut) = oneshot::channel::<()>();
        let door = Door {
            listener,
            _open: open,
        };
        let serving = tokio::spawn(async move {
            let stopped = async {
                stopping.await.ok();
            };
            axum::serve(door, app).with_graceful_shutdown(stopped).await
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
struct Door {
    listener: TcpListener,
    _open: oneshot::Sender<()>,
}

impl axum::serve::Listener for Door {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (TcpStream, SocketAddr) {
        axum::serve::Listener::accept(&mut self.listener).await
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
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
    interview: bool,
    mut asked: mpsc::Receiver<Asked>,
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
        let answer = match crate::founder::watch_refusal(&ask, interview) {
            Some(refusal) => Some(refusal),
            None => founder.answer(ask).await,
        };
        let refused = || SetupAnswer::Refused("this node is founded".to_owned());
        reply.send(answer.unwrap_or_else(refused)).ok();
    }
}

async fn founded(founding: &mut Option<Running<'_>>) -> std::result::Result<SetUp, String> {
    match founding.as_mut() {
        Some(founding) => founding.drive.as_mut().await,
        None => std::future::pending().await,
    }
}

const PROGRAMS_STEP: (&str, &str) = (
    "This release's programs",
    "Asking the release channel which pack this release runs",
);

fn told(fetch: Fetch) -> String {
    match fetch {
        Fetch::Reading => PROGRAMS_STEP.1.to_owned(),
        Fetch::Downloading { got, of: Some(of) } => {
            format!("Downloading the pack: {got} of {of} MB")
        }
        Fetch::Downloading { got, of: None } => format!("Downloading the pack: {got} MB"),
        Fetch::Unpacking => "Checked against its published sha256, unpacking it".to_owned(),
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
    mode: EntryMode,
) -> std::result::Result<SetUp, String> {
    let mut named = None;
    loop {
        let fetching = async {
            fetched(programs, online.newest())
                .await
                .map_err(|error| error.to_string())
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
            )?;
            let procedure = node.procedure()?;
            Ok((node, procedure))
        };
        let (node, procedure) = match founder.first_step(loading).await {
            Ok(loaded) => loaded,
            Err(why) => {
                founder.restarted(why).await;
                continue;
            }
        };
        mode.check(procedure.level())?;
        let opening = match mode {
            EntryMode::Interview => Opening::Interview(Start {
                halo: halo.iter().cloned().collect(),
                founded: None,
            }),
            EntryMode::Bundle => {
                if named.is_none() {
                    let recipient =
                        model_node(context, workspace).map_err(|error| error.to_string())?;
                    named = Some(founder.named(recipient).await?);
                }
                Opening::Opened(Opened {
                    named: named.clone().ok_or("the founding has no names")?,
                    created: None,
                })
            }
        };
        match crate::founder::run_with(&founder, &node, opening, procedure).await {
            Ok(Ended::Found { network, halo }) => return Ok(SetUp::Founded { network, halo }),
            Ok(Ended::Done | Ended::Recover(_)) => {
                founder
                    .restarted("The procedure finished without creating a network.".into())
                    .await
            }
            Err(why) => founder.restarted(why).await,
        }
    }
}

fn reaching<E: Context>(
    context: &E,
    identity: &PrivateKey,
    code: &SetupCode,
    listed: &Coordinators,
) -> Result<Arc<Halo>> {
    let udp = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))?;
    let admission = crate::admission::Unfounded {
        code: code.clone(),
        node: identity.public_key().as_ref().to_vec(),
    };
    let config = ::halo::Config {
        chain: CHAIN.to_owned(),
        egress_bytes_per_sec: None,
        udp: udp.into(),
        reach: ::halo::Https::shared(),
        queues: ::halo::Queues::default(),
        admission: Some(Arc::new(admission)),
    };
    let halo = Halo::start(&context.child("setup_halo"), identity.clone(), config)
        .map_err(|error| Error::Address(format!("the setup halo: {error}")))?;
    halo.plane().lanes(vec![Lane {
        name: halo_lane::LANE.to_owned(),
        id: 0,
        cap: Class::Client,
        enabled: true,
        pinned: false,
        since: 0,
    }]);
    halo.coordinate(node_client::coordinator_seats(listed));
    Ok(Arc::new(halo))
}

async fn access(State(channel): State<Channel>, RawQuery(query): RawQuery) -> String {
    let after = crate::access::after(query.as_deref());
    crate::access::answered(&channel.node, CHAIN, channel.coordinators, after).await
}

async fn answer(State(channel): State<Channel>, body: Bytes) -> (StatusCode, Vec<u8>) {
    let said = |status, sentence: &str| (status, sentence.as_bytes().to_vec());
    let Ok(opened) = channel.code.open(&body) else {
        return said(
            StatusCode::FORBIDDEN,
            "the setup code does not open this ask",
        );
    };
    let Ok(ask) = abi::decode::<SetupAsk>(&opened) else {
        return said(StatusCode::BAD_REQUEST, "the ask is not a setup ask");
    };
    let (reply, replied) = oneshot::channel();
    let founded_already = channel.asks.send((ask, reply)).await.is_err();
    if founded_already {
        return said(StatusCode::GONE, "this node is founded");
    }
    let Ok(answered) = replied.await else {
        return said(StatusCode::GONE, "this node is founded");
    };
    match channel.code.close(&abi::encode(&answered)) {
        Ok(closed) => (StatusCode::OK, closed),
        Err(unsealed) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            unsealed.to_string().into_bytes(),
        ),
    }
}

pub(crate) fn founding_of(
    folder: &Path,
    network: String,
    time: u64,
    founder: &[u8],
    picked: &[String],
    node: &[u8],
) -> Result<(Founding, PathBuf)> {
    let founder_key = founder.len() == 32;
    if !founder_key {
        return Err(Error::Setup(
            "the founder is an ed25519 public key, 32 bytes".to_owned(),
        ));
    }
    let (mut founding, base) = Founding::read(&crate::catalog::manifest(folder)?)?;
    crate::catalog::Catalog::read(folder)?.pick(&mut founding, picked)?;
    founding.founder = Some(hex::encode(founder));
    founding.network = network;
    founding.time = time;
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
    use axum::Router;
    use axum::middleware::map_response;
    use axum::routing::post;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::{Notify, mpsc, oneshot};

    use crate::catalog::online::Fetch;
    use crate::founder::Founder;
    use crate::wire::{SetupAnswer, SetupAsk, Watching};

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
        let setup = super::Server::start(TcpListener::from_std(port).unwrap(), routes);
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
        let _setup = super::Server::start(port, routes);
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
        let (asks, asked) = mpsc::channel(1);
        let (reply, replied) = oneshot::channel();
        let watching = Watching {
            founding: FOUNDING,
            seen: 0,
        };
        let ask = SetupAsk::WatchAt {
            level: abi::founding::LEVEL,
            watching,
        };
        asks.send((ask, reply)).await.unwrap();
        founder.close();
        let (heard, hearing) = oneshot::channel();
        let serving = tokio::spawn(async move {
            heard.send(replied.await).ok();
            Ok(())
        });
        super::drained(&founder, true, asked, serving)
            .await
            .unwrap();
        let answered = hearing.await.unwrap();
        assert!(matches!(answered, Ok(SetupAnswer::State(setup)) if setup.founding == FOUNDING));
    }

    #[test]
    fn the_programs_step_says_what_its_fetch_does() {
        assert_eq!(super::told(Fetch::Reading), super::PROGRAMS_STEP.1);
        let downloading = Fetch::Downloading {
            got: 3,
            of: Some(9),
        };
        assert_eq!(super::told(downloading), "Downloading the pack: 3 of 9 MB");
        let unsized_download = Fetch::Downloading { got: 3, of: None };
        assert_eq!(super::told(unsized_download), "Downloading the pack: 3 MB");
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
