//! A workspace that has neither founded nor joined a network: the node prints a setup code and
//! answers only setup asks, each sealed under that code, until an app founds a network with its
//! key as the founder, or joins one with this node as a halo node and its key as the operator.
use std::net::{Ipv4Addr, SocketAddr, TcpListener as Bound, UdpSocket};
use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use node_seal::SetupCode;
use tokio::sync::{mpsc, oneshot};

use crate::config::Settings;
use crate::egress::accounts::{Accounts, Reach, answer_with};
use crate::wire::{Found, Join, SetupAnswer, SetupAsk, route};
use crate::workspace::{Founding, HaloNode, Validator, Workspace};
use crate::{Client, Context, Error, Result};

const MANIFESTS: [&str; 2] = ["agent-ready.toml", "founding.toml"];
const UNROUTED: &str = "192.0.2.1:9";
const UNPACKED: &str = "programs";
const SYSTEM: [&str; 10] = [
    "programs",
    "validators",
    "identity",
    "blobs",
    "awaits",
    "halo",
    "scheduler",
    "access",
    "ownership",
    "egress",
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

pub fn settle_sockets(workspace: &Workspace, flags: &Settings) -> Result<(SocketAddr, SocketAddr)> {
    let kept = workspace.settings()?;
    let mut unset = String::new();
    let listen = flags.listen.or(kept.listen);
    if listen.is_none() {
        let port = Bound::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
        unset.push_str(&format!("listen = \"127.0.0.1:{port}\"\n"));
    }
    let http = match flags.http.or(kept.http) {
        Some(http) => http,
        None => {
            let http = Bound::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?;
            unset.push_str(&format!("http = \"{http}\"\n"));
            http
        }
    };
    let halo = match flags.halo.or(kept.halo) {
        Some(halo) => halo,
        None => {
            let halo = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?.local_addr()?;
            unset.push_str(&format!("halo = \"{halo}\"\n"));
            halo
        }
    };
    workspace.prepend_settings(&unset)?;
    Ok((http, halo))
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
    let seal = workspace.seal_key()?.public();
    let node = identity.public_key().as_ref().to_vec();
    http.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(http)?;
    let (asks, mut asked) = mpsc::channel::<Asked>(1);
    let channel = Channel { code, asks };
    let app = Router::new()
        .route(route::SETUP, post(answer))
        .fallback_service(crate::page::service(workspace.dir()))
        .with_state(channel)
        .layer(crate::server::cors());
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
        seal,
        halo: candidates(halo),
    };
    let accounts = Accounts::of(workspace).map_err(Error::Setup)?;
    let client = reqwest::Client::new();
    let mut set_up = None;
    while let Some((ask, reply)) = asked.recv().await {
        let answer = match ask {
            SetupAsk::Facts => facts.clone(),
            SetupAsk::Accounts(asked) => {
                let accounts = accounts.clone();
                let client = client.clone();
                tokio::spawn(async move {
                    let reach = Reach { client: &client };
                    let answer = match answer_with(&accounts, reach, asked).await {
                        Ok(answered) => SetupAnswer::Accounts(answered),
                        Err(refusal) => SetupAnswer::Refused(refusal.sentence),
                    };
                    reply.send(answer).ok();
                });
                continue;
            }
            SetupAsk::Found(asked) => {
                let named = SetUp::Founded {
                    network: asked.network.clone(),
                    halo: asked.halo.clone(),
                };
                match founded(&context, workspace, programs, &node, asked).await {
                    Ok(()) => {
                        set_up = Some(named);
                        SetupAnswer::Founded {
                            node: node.clone(),
                            seal,
                        }
                    }
                    Err(error) => SetupAnswer::Refused(error.to_string()),
                }
            }
            SetupAsk::Join(asked) => match joined(workspace, &identity, asked).await {
                Ok(halo_node) => {
                    set_up = Some(SetUp::Joined(halo_node));
                    SetupAnswer::Joined {
                        node: node.clone(),
                        seal,
                    }
                }
                Err(error) => SetupAnswer::Refused(error.to_string()),
            },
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
    accounts.stop().await;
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
) -> Result<()> {
    let named = !asked.network.trim().is_empty();
    if !named {
        return Err(Error::Setup("a network is founded under a name".to_owned()));
    }
    let founder_key = asked.founder.len() == 32;
    if !founder_key {
        return Err(Error::Setup(
            "the founder is an ed25519 public key, 32 bytes".to_owned(),
        ));
    }
    let egress = egress_text(&asked.services);
    let unread = |path: &Path| {
        let missing = path.display().to_string();
        Err(std::io::Error::new(std::io::ErrorKind::NotFound, missing))
    };
    crate::egress::Config::parse(&egress, |_| None, unread)?;
    let folder = fetched(workspace, programs).await?;
    let manifest = MANIFESTS
        .iter()
        .map(|name| folder.join(name))
        .find(|path| path.exists());
    let Some(manifest) = manifest else {
        return Err(Error::Setup(format!(
            "{} holds no agent-ready.toml or founding.toml to found from",
            folder.display()
        )));
    };
    let (mut founding, base) = Founding::read(&manifest)?;
    for left in &asked.left_out {
        let program = founding.programs.iter().find(|program| program.id == *left);
        let Some(program) = program else {
            return Err(Error::Setup(format!(
                "the founding holds no program {left} to leave out"
            )));
        };
        let system = program
            .roles
            .iter()
            .find(|role| SYSTEM.contains(&role.as_str()));
        if let Some(role) = system {
            return Err(Error::Setup(format!(
                "{left} fills the {role} role, which a network does not run without"
            )));
        }
    }
    let kept = |id: &String| !asked.left_out.contains(id);
    founding.programs.retain(|program| kept(&program.id));
    founding.hooks.retain(kept);
    founding.network = asked.network;
    founding.time = asked.time;
    founding.validators = vec![Validator {
        key: hex::encode(node),
        address: None,
        halo: None,
    }];
    let founding_context = context.child("found");
    crate::run::founded(founding_context, workspace, founding, &base, &asked.halo).await?;
    workspace.set_up_egress(&egress, &asked.founder)
}

async fn joined(workspace: &Workspace, key: &PrivateKey, asked: Join) -> Result<HaloNode> {
    let operator_key = asked.operator.len() == 32;
    if !operator_key {
        return Err(Error::Setup(
            "the operator is an ed25519 public key, 32 bytes".to_owned(),
        ));
    }
    let client = Client::new(asked.node.clone());
    let status = client.status().await?;
    let seating = crate::egress::lane::seating(&client, key, &status).await?;
    let relay = seating.seats.iter().find_map(|seat| {
        let halo = seat.halo.clone().filter(|_| seat.validator)?;
        Some((hex::encode(seat.key.as_ref()), halo))
    });
    let Some((relay_key, relay_halo)) = relay else {
        return Err(Error::Setup(format!(
            "no validator of {} names a halo address to relay through",
            status.network
        )));
    };
    let halo_node = HaloNode {
        source: asked.node,
        network: status.network,
        relay_key,
        relay_halo,
    };
    workspace.join_as_halo_node(&halo_node, &asked.operator)?;
    Ok(halo_node)
}

async fn fetched(workspace: &Workspace, programs: &Programs) -> Result<PathBuf> {
    let (url, sha256) = match programs {
        Programs::Folder(folder) => return Ok(folder.clone()),
        Programs::Archive { url, sha256 } => (url, sha256),
    };
    crate::archive::placed(workspace.dir(), UNPACKED, url, sha256).await
}

fn egress_text(services: &[String]) -> String {
    let tables = services.iter().map(|service| {
        let named = toml::Value::String(service.clone());
        format!("\n[services.{named}]\ngateway = true\n")
    });
    std::iter::once("relay = true\n".to_owned())
        .chain(tables)
        .collect()
}
