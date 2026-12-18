//! A workspace that has neither founded nor joined a network: the node prints a setup code and
//! answers only setup asks, each sealed under that code, until a founding makes the genesis with an
//! app's key as the founder, or an app joins this node to a network as a halo node.
use std::convert::Infallible;
use std::future::Future;
use std::net::{SocketAddr, TcpListener as Bound};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use ::halo::{Class, Halo, Lane};
use abi::Refusal;
use abi::founding::{Build, Start};
use abi::role::halo::Coordinators;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use node_seal::SetupCode;
use tokio::sync::{mpsc, oneshot, watch};

use crate::catalog::Shelf;
use crate::catalog::online::{Fetch, Online};
use crate::founder::{Ended, EntryMode, Founder, Host, Node, Opening};
use crate::founding::{Founding, Validator};
use crate::wire::{Join, SetupAnswer, SetupAsk, route};
use crate::{Context, Error, LoadConfig, Result};
use crate::{HaloNode, Workspace};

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
    Joined(HaloNode),
}

type Asked = (SetupAsk, oneshot::Sender<SetupAnswer>);

struct Running<'a> {
    mode: EntryMode,
    drive: Pin<Box<dyn Future<Output = std::result::Result<SetUp, String>> + 'a>>,
}

const CHAIN: &str = "setup";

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
    hold: &node_home::Hold,
) -> Result<SetUp> {
    let identity = workspace.identity_or_create(&mut context)?;
    let node = identity.public_key().as_ref().to_vec();
    http.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(http)?;
    let (asks, mut asked) = mpsc::channel::<Asked>(1);
    let listed = workspace.coordinators()?;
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
    let app = web.served(routes).layer(node_home::cors());
    let (stop, stopping) = oneshot::channel::<()>();
    let serving = tokio::spawn(async move {
        let stopped = async {
            stopping.await.ok();
        };
        axum::serve(listener, app)
            .with_graceful_shutdown(stopped)
            .await
    });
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
            SetupAsk::Join(asked) => match joined(workspace, &identity, asked, hold).await {
                Ok(halo_node) => {
                    set_up = Some(SetUp::Joined(halo_node));
                    SetupAnswer::Joined { node: node.clone() }
                }
                Err(error) => SetupAnswer::Refused(error.to_string()),
            },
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
        let done = matches!(answer, SetupAnswer::Joined { .. });
        reply.send(answer).ok();
        if done {
            break;
        }
    }
    founder.close();
    drop(founding);
    drop(held);
    lane.abort();
    drop(reach);
    stop.send(()).ok();
    let served = serving
        .await
        .map_err(|error| Error::Setup(error.to_string()))?;
    served?;
    set_up.ok_or_else(|| {
        Error::Setup("setup ended before a network was founded or joined".to_owned())
    })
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
    let mut details = None;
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
                if details.is_none() {
                    let recipient =
                        model_node(context, workspace).map_err(|error| error.to_string())?;
                    details = Some(founder.details(recipient).await?);
                }
                Opening::Build(Build {
                    details: details.clone().ok_or("the founding has no details")?,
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

pub(crate) fn seated(workspace: &Workspace) -> Result<(Vec<u8>, Vec<String>)> {
    let halo = workspace.founder_halo().identity()?;
    Ok((halo.public_key().as_ref().to_vec(), host_read(workspace)?))
}

pub(crate) fn model_node<E: Context>(context: &E, workspace: &Workspace) -> Result<Vec<u8>> {
    let halo = workspace
        .founder_halo()
        .identity_or_create(context.child("halo"))?;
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

async fn joined(
    workspace: &Workspace,
    key: &PrivateKey,
    asked: Join,
    hold: &node_home::Hold,
) -> Result<HaloNode> {
    halo_node::joined(workspace, key, asked.node, asked.owner, hold)
        .await
        .map_err(|error| Error::Setup(error.to_string()))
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
    use crate::catalog::online::Fetch;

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
