//! A workspace that has neither founded nor joined a network: the node prints a setup code and
//! answers only setup asks, each sealed under that code, until an app founds a network with its
//! key as the founder, or joins one with this node as a halo node and its key as the operator.
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr, TcpListener as Bound, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;

use abi::Refusal;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use node_seal::SetupCode;
use tokio::sync::{mpsc, oneshot};

use crate::catalog::Shelf;
use crate::catalog::online::Online;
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

#[derive(Clone)]
struct Channel {
    code: SetupCode,
    asks: mpsc::Sender<Asked>,
}

pub async fn set_up<E: Context>(
    mut context: E,
    workspace: &Workspace,
    http: Bound,
    halo: SocketAddr,
    programs: &Programs,
    code: SetupCode,
) -> Result<SetUp> {
    let identity = workspace.identity_or_create(&mut context)?;
    let node = identity.public_key().as_ref().to_vec();
    http.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(http)?;
    let (asks, mut asked) = mpsc::channel::<Asked>(1);
    let channel = Channel { code, asks };
    let app = Router::new()
        .route(route::SETUP, post(answer))
        .fallback_service(node_home::page_service(workspace.dir()))
        .with_state(channel)
        .layer(node_home::cors());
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
    let mut set_up = None;
    while let Some((ask, reply)) = asked.recv().await {
        let answer = match ask {
            SetupAsk::Facts => facts.clone(),
            SetupAsk::Found(asked) => {
                let named = SetUp::Founded {
                    network: asked.network.clone(),
                    halo: asked.halo.clone(),
                };
                match founded(&context, workspace, programs, &online, &node, asked).await {
                    Ok(answer) => {
                        set_up = Some(named);
                        answer
                    }
                    Err(error) => SetupAnswer::Refused(error.to_string()),
                }
            }
            SetupAsk::Join(asked) => match joined(workspace, &identity, asked).await {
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
    stop.send(()).ok();
    let served = serving
        .await
        .map_err(|error| Error::Setup(error.to_string()))?;
    served?;
    set_up.ok_or_else(|| {
        Error::Setup("setup ended before a network was founded or joined".to_owned())
    })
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

async fn founded<E: Context>(
    context: &E,
    workspace: &Workspace,
    programs: &Programs,
    online: &Online,
    node: &[u8],
    asked: Found,
) -> Result<SetupAnswer> {
    let founder_key = asked.founder.len() == 32;
    if !founder_key {
        return Err(Error::Setup(
            "the founder is an ed25519 public key, 32 bytes".to_owned(),
        ));
    }
    let folder = std::fs::canonicalize(fetched(programs, online.listed()).await?)?;
    let (mut founding, base) = Founding::read(&crate::catalog::manifest(&folder)?)?;
    crate::catalog::Catalog::read(&folder)?.pick(&mut founding, &asked.picked)?;
    founding.founder = Some(hex::encode(&asked.founder));
    founding.network = asked.network;
    founding.time = asked.time;
    founding.validators = vec![Validator {
        key: hex::encode(node),
        address: None,
        halo: None,
    }];
    let founding_context = context.child("found");
    crate::run::founded(founding_context, workspace, founding, &base, &asked.halo).await?;
    workspace.set_operator(&asked.founder)?;
    let halo = workspace
        .founder_halo()
        .identity_or_create(context.child("halo"))?;
    Ok(SetupAnswer::Founded {
        node: node.to_vec(),
        halo: halo.public_key().as_ref().to_vec(),
        read: host_read(workspace)?,
    })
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

async fn joined(workspace: &Workspace, key: &PrivateKey, asked: Join) -> Result<HaloNode> {
    let hold = workspace.hold()?;
    halo_node::joined(workspace, key, asked.node, asked.owner, &hold)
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
