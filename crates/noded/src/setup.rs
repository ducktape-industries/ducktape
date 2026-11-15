//! A workspace that has neither founded nor joined a network: the node prints a setup code and
//! answers only setup asks, each sealed under that code, until an app founds a network with its
//! key as the founder, or joins one with this node as a halo node and its key as the operator.
use std::net::{Ipv4Addr, SocketAddr, TcpListener as Bound, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use node_seal::SetupCode;
use tokio::sync::{mpsc, oneshot};

use crate::founding::{Founding, Validator};
use crate::wire::{Found, Join, SetupAnswer, SetupAsk, route};
use crate::{Client, Context, Error, Result};
use crate::{HaloNode, Workspace};

const UNROUTED: &str = "192.0.2.1:9";
const UNPACKED: &str = "programs";
const HOST_FOLDERS: [&str; 9] = [
    "/usr", "/bin", "/sbin", "/etc", "/lib", "/lib64", "/opt", "/System", "/Library",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Programs {
    Folder(PathBuf),
    Archive { url: String, sha256: [u8; 32] },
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
    let online = Arc::new(crate::catalog::online::Online::new(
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
                match founded(&context, workspace, programs, &node, asked).await {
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
            SetupAsk::Catalog => match fetched(workspace, programs).await {
                Ok(folder) => match crate::catalog::offered_in(&folder) {
                    Ok(offered) => SetupAnswer::Catalog(offered),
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
    node: &[u8],
    asked: Found,
) -> Result<SetupAnswer> {
    let founder_key = asked.founder.len() == 32;
    if !founder_key {
        return Err(Error::Setup(
            "the founder is an ed25519 public key, 32 bytes".to_owned(),
        ));
    }
    let folder = std::fs::canonicalize(fetched(workspace, programs).await?)?;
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

pub(crate) async fn joined(
    workspace: &Workspace,
    key: &PrivateKey,
    asked: Join,
) -> Result<HaloNode> {
    let client = Client::new(asked.node.clone());
    let status = client.status().await?;
    let seating = node_client::seating(&client, key, &status).await?;
    let peers: Vec<String> = seating
        .seats
        .iter()
        .filter(|seat| seat.validator)
        .flat_map(|seat| seat.halo.iter().chain(seat.https.iter()).cloned())
        .collect();
    if peers.is_empty() {
        return Err(Error::Setup(format!(
            "no validator of {} names a halo or wss address to reach it through",
            status.network
        )));
    }
    let validators: Vec<String> = seating
        .seats
        .iter()
        .filter(|seat| seat.validator)
        .map(|seat| hex::encode(seat.key.as_ref()))
        .collect();
    let light = light_settings(
        &status.network,
        status.epoch_length,
        status.epoch,
        &validators,
    );
    let halo_node = HaloNode {
        chain_id: status.network,
        peers,
        owner: asked.owner,
        evict: true,
    };
    workspace.set_up_light(&light)?;
    workspace.join_as_halo_node(&halo_node)?;
    Ok(halo_node)
}

async fn fetched(workspace: &Workspace, programs: &Programs) -> Result<PathBuf> {
    let (url, sha256) = match programs {
        Programs::Folder(folder) => return Ok(folder.clone()),
        Programs::Archive { url, sha256 } => (url, sha256),
    };
    Ok(crate::archive::placed(workspace.dir(), UNPACKED, url, sha256).await?)
}

fn light_settings(network: &str, epoch_length: u64, epoch: u64, validators: &[String]) -> String {
    let quoted = |text: &str| toml::Value::String(text.to_owned()).to_string();
    let listed: Vec<String> = validators.iter().map(|key| quoted(key)).collect();
    format!(
        "\n[light]\nnetwork = {}\nepoch_length = {epoch_length}\nepoch = {epoch}\nvalidators = [{}]\n",
        quoted(network),
        listed.join(", "),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_joined_halo_node_trusts_the_validators_its_source_named_at_join() {
        let keys = ["aa".repeat(32), "bb".repeat(32)];
        let text = super::light_settings("duckpond-1", 600, 7, &keys);
        let light = crate::config::Settings::parse(&text)
            .unwrap()
            .light
            .unwrap();
        let trust = (light.network.as_str(), light.epoch_length, light.epoch);
        assert_eq!(trust, ("duckpond-1", 600, 7));
        assert_eq!(light.validators, keys);
        assert!(light.sources.is_empty());
    }

    #[test]
    fn a_founders_host_read_holds_no_folder_its_workspace_lies_in() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = crate::Workspace::at(dir.path());
        let read = super::host_read(&workspace).unwrap();
        let held = std::fs::canonicalize(dir.path()).unwrap();
        for folder in &read {
            let folder = std::fs::canonicalize(folder).unwrap();
            assert!(!held.starts_with(&folder), "{} holds the workspace", folder.display());
        }
    }
}
