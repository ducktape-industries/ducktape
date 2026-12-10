//! A workspace that has neither founded nor joined a network: the node prints a setup code and
//! answers only setup asks, each sealed under that code, until a founding makes the genesis with an
//! app's key as the founder, or an app joins this node to a network as a halo node.
use std::convert::Infallible;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr, TcpListener as Bound, UdpSocket};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use abi::Refusal;
use abi::founding::{Founded, Start};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use node_seal::SetupCode;
use tokio::sync::{mpsc, oneshot, watch};

use crate::catalog::Shelf;
use crate::catalog::online::{Fetch, Online};
use crate::founder::{Ended, Founder, Node};
use crate::founding::{Founding, Validator};
use crate::wire::{Found, Join, SetupAnswer, SetupAsk, route};
use crate::{Context, Error, Result};
use crate::{HaloNode, Workspace};

const UNROUTED: &str = "192.0.2.1:9";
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
    Founded { network: String, halo: String },
    Joined(HaloNode),
}

type Asked = (SetupAsk, oneshot::Sender<SetupAnswer>);

type Running<'a> = Pin<Box<dyn Future<Output = Founded> + 'a>>;

#[derive(Clone)]
struct Channel {
    code: SetupCode,
    asks: mpsc::Sender<Asked>,
}

/// What the setup loop heard next.
enum Heard {
    /// An ask an app sent.
    Asked(Asked),
    /// The founding made its genesis.
    Founded(Founded),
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
    let channel = Channel { code, asks };
    let routes = Router::new()
        .route(route::SETUP, post(answer))
        .with_state(channel);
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
    let facts = SetupAnswer::Facts {
        node: node.clone(),
        halo: candidates(halo),
    };
    let online = Arc::new(Online::new(
        crate::catalog::online::published(),
        workspace.dir(),
    ));
    workspace.forget_founding()?;
    let founder = Arc::new(Founder::new(context.next_u64(), PROGRAMS_STEP));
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
            Heard::Founded(founded) => {
                set_up = Some(SetUp::Founded {
                    network: founded.found.network,
                    halo: founded.found.halo,
                });
                break;
            }
        };
        let answer = match ask {
            SetupAsk::Facts => facts.clone(),
            SetupAsk::Found(asked) => {
                let named = SetUp::Founded {
                    network: asked.network.clone(),
                    halo: asked.halo.clone(),
                };
                match founded_as_asked(&context, workspace, programs, &online, &node, asked).await {
                    Ok(answer) => {
                        set_up = Some(named);
                        answer
                    }
                    Err(error) => SetupAnswer::Refused(error.to_string()),
                }
            }
            SetupAsk::Join(asked) => match joined(workspace, &identity, asked, hold).await {
                Ok(halo_node) => {
                    set_up = Some(SetUp::Joined(halo_node));
                    SetupAnswer::Joined { node: node.clone() }
                }
                Err(error) => SetupAnswer::Refused(error.to_string()),
            },
            SetupAsk::Catalog => match fetched(programs, online.newest()).await {
                Ok(folder) => match crate::catalog::offered_in(&folder) {
                    Ok(offered) => SetupAnswer::Catalog(offered),
                    Err(error) => SetupAnswer::Refused(error.to_string()),
                },
                Err(error) => SetupAnswer::Refused(error.to_string()),
            },
            SetupAsk::Shapes(asked) => match fetched(programs, online.newest()).await {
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
            | SetupAsk::Answer(_)
            | SetupAsk::Keyed(_)
            | SetupAsk::Signed(_)
            | SetupAsk::Restart => {
                if founding.is_none() {
                    let started = run_founding(
                        &founder,
                        &context,
                        workspace,
                        programs,
                        &online,
                        identity.clone(),
                        candidates(halo),
                    );
                    founding = Some(Box::pin(started));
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
        let done = matches!(
            answer,
            SetupAnswer::Founded { .. } | SetupAnswer::Joined { .. }
        );
        reply.send(answer).ok();
        if done {
            break;
        }
    }
    founder.close();
    drop(founding);
    stop.send(()).ok();
    let served = serving
        .await
        .map_err(|error| Error::Setup(error.to_string()))?;
    served?;
    set_up.ok_or_else(|| {
        Error::Setup("setup ended before a network was founded or joined".to_owned())
    })
}

async fn founded(founding: &mut Option<Running<'_>>) -> Founded {
    match founding.as_mut() {
        Some(founding) => founding.await,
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

async fn run_founding<E: Context>(
    founder: &Founder,
    context: &E,
    workspace: &Workspace,
    programs: &Programs,
    online: &Online,
    key: PrivateKey,
    halo: Vec<String>,
) -> Founded {
    let start = Start {
        halo,
        founded: None,
    };
    loop {
        let fetching = async {
            fetched(programs, online.listed())
                .await
                .map_err(|error| error.to_string())
        };
        let telling = telling(founder, online.fetch());
        let fetching = async {
            tokio::select! {
                fetched = fetching => fetched,
                never = telling => match never {},
            }
        };
        let ran = match founder.first_step(fetching).await {
            Ok(folder) => {
                let node = Node::before(
                    context.child("founding"),
                    workspace.clone(),
                    &folder,
                    key.clone(),
                );
                match node {
                    Ok(node) => crate::founder::run(founder, &node, start.clone()).await,
                    Err(why) => Err(why),
                }
            }
            Err(why) => Err(why),
        };
        match ran {
            Ok(Ended::Found(founded)) => return founded,
            Ok(Ended::Done) => std::future::pending::<()>().await,
            Err(why) => founder.restarted(why).await,
        }
    }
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

fn candidates(halo: SocketAddr) -> Vec<String> {
    let seated = !halo.ip().is_unspecified();
    if seated {
        return vec![halo.to_string()];
    }
    let outbound = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|socket| {
        socket.connect(UNROUTED)?;
        socket.local_addr()
    });
    let seen = outbound.map(|address| SocketAddr::new(address.ip(), halo.port()));
    seen.iter().map(SocketAddr::to_string).collect()
}

async fn founded_as_asked<E: Context>(
    context: &E,
    workspace: &Workspace,
    programs: &Programs,
    online: &Online,
    node: &[u8],
    asked: Found,
) -> Result<SetupAnswer> {
    let folder = std::fs::canonicalize(fetched(programs, online.listed()).await?)?;
    let (founding, base) = founding_of(
        &folder,
        asked.network,
        asked.time,
        &asked.founder,
        &asked.picked,
        node,
    )?;
    let founding_context = context.child("found");
    crate::run::founded(founding_context, workspace, founding, &base, &asked.halo).await?;
    let (halo, read) = seated(context, workspace, &asked.founder)?;
    Ok(SetupAnswer::Founded {
        node: node.to_vec(),
        halo,
        read,
    })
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

pub(crate) fn seated<E: Context>(
    context: &E,
    workspace: &Workspace,
    founder: &[u8],
) -> Result<(Vec<u8>, Vec<String>)> {
    workspace.set_operator(founder)?;
    let halo = workspace
        .founder_halo()
        .identity_or_create(context.child("halo"))?;
    Ok((halo.public_key().as_ref().to_vec(), host_read(workspace)?))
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
