//! A workspace that has neither founded nor joined a network: the node prints a setup code and
//! answers only setup asks, each sealed under that code, until an app founds a network with its
//! key as the founder, or joins one with this node as a halo node and its key as the operator.
use std::net::{Ipv4Addr, SocketAddr, TcpListener as Bound, UdpSocket};
use std::path::{Path, PathBuf};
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

use crate::config::Settings;
use futures::future::BoxFuture;

use crate::wire::{
    AccountsAnswer, AccountsAsk, Found, Join, SetupAnswer, SetupAsk, compute_service, route,
};
use crate::workspace::{Founding, HaloNode, Validator, Workspace};
use crate::{Client, Context, Error, Result};

const UNROUTED: &str = "192.0.2.1:9";
const UNPACKED: &str = "programs";
const COMPUTE: &str = "ducktape-industries/resources";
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

pub type Accounts<'a> = &'a (
        dyn Fn(AccountsAsk) -> BoxFuture<'static, std::result::Result<AccountsAnswer, abi::Refusal>>
            + Send
            + Sync
    );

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
    accounts: Accounts<'_>,
) -> Result<SetUp> {
    let identity = workspace.identity_or_create(&mut context)?;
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
            SetupAsk::Accounts(asked) => {
                let answering = accounts(asked);
                tokio::spawn(async move {
                    let answer = match answering.await {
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
                    Ok(machine) => {
                        set_up = Some(named);
                        SetupAnswer::Founded {
                            node: node.clone(),
                            machine,
                        }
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
) -> Result<Option<Vec<u8>>> {
    let founder_key = asked.founder.len() == 32;
    if !founder_key {
        return Err(Error::Setup(
            "the founder is an ed25519 public key, 32 bytes".to_owned(),
        ));
    }
    let mut egress = egress_text(&asked.services);
    let unread = |path: &Path| {
        let missing = path.display().to_string();
        Err(std::io::Error::new(std::io::ErrorKind::NotFound, missing))
    };
    crate::egress::config::Config::parse(&egress, |_| None, unread)?;
    let folder = std::fs::canonicalize(fetched(workspace, programs).await?)?;
    let (mut founding, base) = Founding::read(&crate::catalog::manifest(&folder)?)?;
    crate::catalog::Catalog::read(&folder)?.pick(&mut founding, &asked.picked)?;
    let computes = founding
        .programs
        .iter()
        .any(|program| program.id == COMPUTE);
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
    let mut machine = None;
    if computes && let Some(served) = founder_machine(context, workspace, node)? {
        egress.push_str(&served);
        machine = Some(workspace.machine_key()?.public_key().as_ref().to_vec());
    }
    workspace.set_up_egress(&egress, &asked.founder)?;
    workspace
        .founder_halo()
        .identity_or_create(context.child("halo"))?;
    Ok(machine)
}

fn founder_machine<E: Context>(
    context: &E,
    workspace: &Workspace,
    node: &[u8],
) -> Result<Option<String>> {
    let service = compute_service(node);
    let listen = Bound::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?;
    let held = std::fs::canonicalize(workspace.dir())?;
    let read: Vec<&str> = HOST_FOLDERS
        .into_iter()
        .filter(|folder| {
            std::fs::canonicalize(folder).is_ok_and(|folder| !held.starts_with(folder))
        })
        .collect();
    let secret = held.join(crate::workspace::MACHINE_SECRET);
    let settings = machine_settings(&secret, &service, listen, &read);
    let written = workspace.set_up_machine(context.child("machine"), &settings)?;
    Ok(written.then(|| machine_service(&service, listen)))
}

fn machine_settings(secret: &Path, service: &str, listen: SocketAddr, read: &[&str]) -> String {
    let quoted = |text: &str| toml::Value::String(text.to_owned()).to_string();
    let read: Vec<String> = read.iter().map(|folder| quoted(folder)).collect();
    format!(
        "\n[machine]\nsecret = {}\n\n[[machine.machines]]\nname = {name}\ncapacity = 1\n\
         service = {name}\nlisten = \"{listen}\"\nread = [{}]\nconnect = [443]\n",
        quoted(&secret.display().to_string()),
        read.join(", "),
        name = quoted(service),
    )
}

fn machine_service(service: &str, listen: SocketAddr) -> String {
    let named = toml::Value::String(service.to_owned());
    let secret = crate::workspace::MACHINE_SECRET;
    format!(
        "\n[services.{named}]\nbase = \"http://{listen}\"\n\
         secrets = {{ ducktape-machine = {{ file = \"{secret}\" }} }}\n"
    )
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
        source: asked.node,
        network: status.network,
        relay_key,
        relay_halo,
    };
    workspace.join_as_halo_node(&halo_node, &asked.operator)?;
    workspace.set_up_light(&light)?;
    Ok(halo_node)
}

async fn fetched(workspace: &Workspace, programs: &Programs) -> Result<PathBuf> {
    let (url, sha256) = match programs {
        Programs::Folder(folder) => return Ok(folder.clone()),
        Programs::Archive { url, sha256 } => (url, sha256),
    };
    crate::archive::placed(workspace.dir(), UNPACKED, url, sha256).await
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

fn egress_text(services: &[String]) -> String {
    let tables = services.iter().map(|service| {
        let named = toml::Value::String(service.clone());
        format!("\n[services.{named}]\ngateway = true\n")
    });
    std::iter::once("relay = true\n".to_owned())
        .chain(tables)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::path::Path;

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
    fn the_founders_machine_is_one_compute_offer_behind_an_egress_service_of_its_name() {
        let listen: SocketAddr = "127.0.0.1:8850".parse().unwrap();
        let secret = Path::new("/w/machine.secret");
        let service = crate::wire::compute_service(&[10, 11, 12, 13, 14]);
        assert_eq!(service, "compute-0a0b0c0d");
        let text = super::machine_settings(secret, &service, listen, &["/usr", "/etc"]);
        let machine = crate::config::Settings::parse(&text)
            .unwrap()
            .machine
            .unwrap();
        assert_eq!(machine.secret.as_deref(), Some(secret));
        let [entry] = machine.machines.as_slice() else {
            panic!("the founder's node offers one machine");
        };
        assert_eq!((entry.name.as_str(), entry.capacity), (service.as_str(), 1));
        assert_eq!(
            (entry.service.as_str(), entry.listen),
            (service.as_str(), listen)
        );
        assert_eq!(entry.read.len(), 2);
        assert_eq!(entry.connect.as_deref(), Some(&[443][..]));
        let egress = super::machine_service(&service, listen);
        assert!(egress.contains("[services.\"compute-0a0b0c0d\"]"));
        assert!(egress.contains("base = \"http://127.0.0.1:8850\""));
    }
}
