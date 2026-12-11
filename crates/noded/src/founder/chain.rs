//! What a founding runs on: this node's founding folder and key, and once the network runs, the
//! node itself, reached over its own HTTP as any client reaches it.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use abi::chain::Layer;
use abi::founding::{Consent, Found, Founded, Genesis, Start};
use abi::{Outcome, Refusal, reason};
use axum::Router;
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::routing::post;
use blob::contract::Entry;
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::{Stream, StreamExt as _};
use keyscheme::KeyScheme;
use node::{Body, Frame};
use node_client::Client;
use node_seal::SetupCode;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::{Founder, Host, Landed, Wasm};
use crate::catalog::Shelf;
use crate::founding::Founding;
use crate::wire::{Change, ConsentAsk, SetupAnswer, SetupAsk, route};
use crate::{Context, Workspace};

/// A founding this node makes or made the genesis of and whose procedure has not said Done.
#[derive(Clone, Debug, BorshSerialize, BorshDeserialize)]
pub(crate) struct Record {
    pub(crate) found: Found,
    pub(crate) folder: String,
}

pub(crate) struct Node<E> {
    context: E,
    workspace: Workspace,
    folder: PathBuf,
    blobs: String,
    key: PrivateKey,
    chain: Option<Chain>,
}

struct Chain {
    client: Client,
    network: String,
    written: Arc<Written>,
    heard: Vec<JoinHandle<()>>,
}

impl Drop for Chain {
    fn drop(&mut self) {
        for heard in &self.heard {
            heard.abort();
        }
    }
}

impl<E: Context> Node<E> {
    pub(crate) fn before(
        context: E,
        workspace: Workspace,
        folder: &Path,
        key: PrivateKey,
    ) -> Result<Node<E>, String> {
        let folder = std::fs::canonicalize(folder).map_err(|error| {
            format!(
                "the pack's founding folder {} does not open: {error}",
                folder.display()
            )
        })?;
        let blobs = blobs_of(&folder)?;
        Ok(Node {
            context,
            workspace,
            folder,
            blobs,
            key,
            chain: None,
        })
    }

    async fn running(
        context: E,
        workspace: Workspace,
        folder: &Path,
        key: PrivateKey,
        base: String,
        network: String,
    ) -> Result<Node<E>, String> {
        let mut node = Node::before(context, workspace, folder, key.clone())?;
        node.chain = Some(Chain::open(base, key, network).await?);
        Ok(node)
    }

    fn chain(&self) -> Result<&Chain, String> {
        self.chain
            .as_ref()
            .ok_or_else(|| "this node has founded no network yet".to_owned())
    }

    fn inside(&self, path: &str) -> Result<Option<PathBuf>, String> {
        let file = match std::fs::canonicalize(self.folder.join(path)) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{path}: {error}")),
        };
        let in_the_folder = file.starts_with(&self.folder);
        if !in_the_folder {
            return Err(format!("{path} lies outside the pack's founding folder"));
        }
        Ok(Some(file))
    }
}

fn blobs_of(folder: &Path) -> Result<String, String> {
    let manifest = crate::catalog::manifest(folder).map_err(|error| error.to_string())?;
    let (founding, _) = Founding::read(&manifest).map_err(|error| error.to_string())?;
    let bound = founding
        .programs
        .into_iter()
        .find(|program| program.roles.iter().any(|role| role == abi::role::BLOBS));
    bound
        .map(|program| program.id)
        .ok_or_else(|| "the pack's founding names no program for the blobs role".to_owned())
}

impl<E: Context> Host for Node<E> {
    type Procedure = Wasm;

    fn procedure(&self) -> Result<Wasm, String> {
        let path = self.folder.join(abi::founding::FILE);
        let code = match std::fs::read(&path) {
            Ok(code) => code,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!(
                    "this node's pack is too old to found a network: it holds no {}",
                    abi::founding::FILE
                ));
            }
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        Wasm::load(&code)
    }

    fn now(&self) -> u64 {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        since
            .map(|since| since.as_millis() as u64)
            .unwrap_or_default()
    }

    fn blobs(&self) -> &str {
        &self.blobs
    }

    fn pack(&self, path: &str) -> Result<Vec<u8>, String> {
        let file = self
            .inside(path)?
            .ok_or_else(|| format!("the pack holds no {path}"))?;
        std::fs::read(&file).map_err(|error| format!("{path}: {error}"))
    }

    fn read(&self, path: &str, offset: u64, len: u64) -> Result<Option<Vec<u8>>, String> {
        let Some(file) = self.inside(path)? else {
            return Ok(None);
        };
        let said = |error: std::io::Error| format!("{path}: {error}");
        let mut opened = std::fs::File::open(&file).map_err(said)?;
        let size = opened.metadata().map_err(said)?.len();
        let from = offset.min(size);
        let mut bytes = vec![0u8; len.min(size - from) as usize];
        opened.seek(SeekFrom::Start(from)).map_err(said)?;
        opened.read_exact(&mut bytes).map_err(said)?;
        Ok(Some(bytes))
    }

    fn codes(&self, entries: &[Entry]) -> Result<Vec<Vec<u8>>, String> {
        let shelf = Shelf::read(&self.folder).map_err(|error| error.to_string())?;
        shelf
            .framed_each(entries)
            .map_err(|refusal| refusal.sentence)
    }

    fn consent(&self, account: u64, generation: u64, expires_at: u64) -> Result<Consent, String> {
        let chain = self.chain()?;
        let asked = ConsentAsk {
            account,
            generation,
            expires_at,
        };
        let consented = crate::server::consented(&self.key, &chain.network, &asked);
        Ok(Consent {
            key: consented.key,
            proof: consented.proof,
        })
    }

    async fn found(&self, found: &Found) -> Result<Genesis, String> {
        let founded_already = self.chain.is_some();
        if founded_already {
            return Err("this node founded its network already".to_owned());
        }
        let said = |error: crate::Error| error.to_string();
        let node = self.key.public_key().as_ref().to_vec();
        let (mut founding, base) = crate::setup::founding_of(
            &self.folder,
            found.network.clone(),
            found.founded,
            &found.founder,
            &found.picked,
            &node,
        )
        .map_err(said)?;
        founding.params = found.params.clone();
        let record = Record {
            found: found.clone(),
            folder: self.folder.display().to_string(),
        };
        self.workspace
            .write_founding(&abi::encode(&record))
            .map_err(|error| error.to_string())?;
        let context = self.context.child("found");
        let made =
            crate::run::founded(context, &self.workspace, founding, &base, &found.halo).await;
        if let Err(error) = made {
            let _unrecorded = self.workspace.forget_founding();
            return Err(said(error));
        }
        genesis_of(&self.context, &self.workspace, &self.key, &found.founder).map_err(said)
    }

    async fn query(
        &self,
        program: &str,
        query: Vec<u8>,
    ) -> Result<Result<Vec<u8>, Refusal>, String> {
        let Some(chain) = &self.chain else {
            let unfounded =
                Refusal::new(reason::WRONG_STATE, "this node has founded no network yet");
            return Ok(Err(unfounded));
        };
        match chain.client.ask(Layer::Confirmed, program, query).await {
            Ok(reply) => Ok(Ok(reply)),
            Err(node_client::Error::Refused(refusal)) => Ok(Err(refusal)),
            Err(error) => Err(format!(
                "this node did not answer a query of {program}: {error}"
            )),
        }
    }

    async fn written(&self, program: &str, after: u64) -> Result<u64, String> {
        self.chain()?.written.first(program, after).await
    }

    async fn held(&self, bundle: u64) -> Result<(), String> {
        let client = &self.chain()?.client;
        match client.held(&self.blobs, bundle, &self.key).await {
            Ok(_) => Ok(()),
            Err(error) => Err(format!(
                "this node stopped hearing whether the network holds the founding's blobs: {error}"
            )),
        }
    }

    async fn body(&self, program: &str, op: Vec<u8>, founder: &[u8]) -> Result<Body, String> {
        let chain = self.chain()?;
        let status = chain
            .client
            .status()
            .await
            .map_err(|error| format!("this node did not say its tip: {error}"))?;
        Ok(Body {
            scheme: KeyScheme::Ed25519,
            signer: founder.to_vec(),
            network: status.network.as_bytes().to_vec(),
            anchor: status.anchor(),
            salt: Some(salt()),
            target: program.to_owned(),
            payload: op,
            client: None,
        })
    }

    async fn land(&self, frame: Frame, framed: Vec<Vec<u8>>) -> Result<Landed, String> {
        let client = &self.chain()?.client;
        let carries_blobs = !framed.is_empty();
        let landed = match carries_blobs {
            true => client.land_framed(&frame, framed).await,
            false => client.land(&frame).await,
        };
        match landed {
            Ok((_, receipt)) => Ok(Landed::Outcome(receipt.outcome)),
            Err(node_client::Error::Unlanded) => Ok(Landed::Stale),
            Err(node_client::Error::Refused(refusal)) => Ok(refused(refusal)),
            Err(error) => Err(format!(
                "this node did not land the founder's frame: {error}"
            )),
        }
    }
}

fn genesis_of<E: Context>(
    context: &E,
    workspace: &Workspace,
    key: &PrivateKey,
    founder: &[u8],
) -> crate::Result<Genesis> {
    let (halo, read) = crate::setup::seated(context, workspace, founder)?;
    let node = key.public_key().as_ref().to_vec();
    Ok(Genesis { node, halo, read })
}

fn refused(refusal: Refusal) -> Landed {
    let anchor_aged_out = refusal.reason == reason::ANCHOR;
    match anchor_aged_out {
        true => Landed::Stale,
        false => Landed::Outcome(Outcome::Rejected(refusal)),
    }
}

fn salt() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since
        .map(|since| since.as_nanos() as u64)
        .unwrap_or_default()
}

impl Chain {
    async fn open(base: String, key: PrivateKey, network: String) -> Result<Chain, String> {
        let client = Client::new(base).asking_as(key);
        let said = |error: node_client::Error| format!("this node did not answer: {error}");
        let programs: Vec<String> = client.programs().await.map_err(said)?.into_keys().collect();
        let written = Arc::new(Written::new(&programs));
        let mut heard = Vec::new();
        for program in programs {
            let changes = client.changes(&program).await.map_err(said)?;
            heard.push(tokio::spawn(hear(written.clone(), program, changes)));
        }
        Ok(Chain {
            client,
            network,
            written,
            heard,
        })
    }
}

async fn hear(
    written: Arc<Written>,
    program: String,
    mut changes: impl Stream<Item = Result<Change, node_client::Error>> + Unpin,
) {
    let lost = loop {
        match changes.next().await {
            Some(Ok(change)) => heard(&written, &program, &change),
            Some(Err(error)) => break format!("this node's changes of {program} stopped: {error}"),
            None => break format!("this node's changes of {program} ended"),
        }
    };
    written.lose(lost);
}

fn heard(written: &Written, program: &str, change: &Change) {
    let wrote = !change.writes.is_empty();
    if wrote {
        written.heard(program, change.height);
    }
}

/// The heights at which each program running here was written since the founding watched it.
pub(super) struct Written {
    heard: Mutex<Heard>,
    moved: watch::Sender<u64>,
}

struct Heard {
    heights: BTreeMap<String, BTreeSet<u64>>,
    lost: Option<String>,
}

impl Written {
    pub(super) fn new(programs: &[String]) -> Written {
        let heights = programs
            .iter()
            .map(|program| (program.clone(), BTreeSet::new()))
            .collect();
        Written {
            heard: Mutex::new(Heard {
                heights,
                lost: None,
            }),
            moved: watch::channel(0).0,
        }
    }

    pub(super) fn heard(&self, program: &str, height: u64) {
        let mut heard = self.locked();
        if let Some(heights) = heard.heights.get_mut(program) {
            heights.insert(height);
        }
        drop(heard);
        self.moved.send_modify(|moved| *moved += 1);
    }

    pub(super) fn lose(&self, lost: String) {
        self.locked().lost.get_or_insert(lost);
        self.moved.send_modify(|moved| *moved += 1);
    }

    pub(super) async fn first(&self, program: &str, after: u64) -> Result<u64, String> {
        let mut moved = self.moved.subscribe();
        loop {
            if let Some(height) = self.above(program, after)? {
                return Ok(height);
            }
            moved
                .changed()
                .await
                .map_err(|_| "this node stopped watching its programs' writes".to_owned())?;
        }
    }

    fn above(&self, program: &str, after: u64) -> Result<Option<u64>, String> {
        let heard = self.locked();
        if let Some(lost) = &heard.lost {
            return Err(lost.clone());
        }
        let heights = heard
            .heights
            .get(program)
            .ok_or_else(|| format!("this node runs no program {program}"))?;
        let mut above = heights.range((Bound::Excluded(after), Bound::Unbounded));
        Ok(above.next().copied())
    }

    fn locked(&self) -> MutexGuard<'_, Heard> {
        self.heard.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

const NETWORK_STEP: (&str, &str) = (
    "Your network",
    "Starting it again on this node to go on with the founding",
);

/// A founding the running node goes on with: its founder's state and the setup code that seals
/// the founder's asks.
pub(crate) struct Open {
    founder: Founder,
    code: SetupCode,
}

impl Open {
    pub(crate) fn read(
        workspace: &Workspace,
        founding: u64,
    ) -> crate::Result<Option<(Arc<Open>, Record)>> {
        let Some(bytes) = workspace.founding()? else {
            return Ok(None);
        };
        let record: Record = abi::decode(&bytes).map_err(crate::Error::Refused)?;
        let open = Open {
            founder: Founder::new(founding, NETWORK_STEP),
            code: workspace.setup_code()?,
        };
        Ok(Some((Arc::new(open), record)))
    }

    pub(crate) fn route<S: Clone + Send + Sync + 'static>(self: &Arc<Open>) -> Router<S> {
        let open = self.clone();
        Router::new().route(
            route::SETUP,
            post(move |body: Bytes| async move { open.answered(&body).await }),
        )
    }

    async fn answered(&self, body: &[u8]) -> (StatusCode, Vec<u8>) {
        let said = |status, sentence: &str| (status, sentence.as_bytes().to_vec());
        let Ok(opened) = self.code.open(body) else {
            return said(
                StatusCode::FORBIDDEN,
                "the setup code does not open this ask",
            );
        };
        let Ok(ask) = abi::decode::<SetupAsk>(&opened) else {
            return said(StatusCode::BAD_REQUEST, "the ask is not a setup ask");
        };
        let answer = match self.founder.answer(ask).await {
            Some(answer) => answer,
            None => SetupAnswer::Refused("this node is founded".to_owned()),
        };
        match self.code.close(&abi::encode(&answer)) {
            Ok(closed) => (StatusCode::OK, closed),
            Err(unsealed) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                unsealed.to_string().into_bytes(),
            ),
        }
    }

    pub(crate) async fn run<E: Context>(
        self: Arc<Open>,
        context: E,
        workspace: Workspace,
        record: Record,
        base: String,
        network: String,
    ) {
        let folder = PathBuf::from(&record.folder);
        loop {
            let opening = async {
                let key = workspace.identity().map_err(|error| error.to_string())?;
                let genesis = genesis_of(&context, &workspace, &key, &record.found.founder)
                    .map_err(|error| error.to_string())?;
                let start = Start {
                    halo: vec![record.found.halo.clone()],
                    founded: Some(Founded {
                        found: record.found.clone(),
                        genesis,
                    }),
                };
                let node = Node::running(
                    context.child("founding"),
                    workspace.clone(),
                    &folder,
                    key,
                    base.clone(),
                    network.clone(),
                )
                .await?;
                Ok::<_, String>((node, start))
            };
            let ran = match self.founder.first_step(opening).await {
                Ok((node, start)) => super::run(&self.founder, &node, start).await,
                Err(why) => Err(why),
            };
            match ran {
                Ok(_) => break,
                Err(why) => self.founder.restarted(why).await,
            }
        }
        let forgotten = workspace
            .forget_founding()
            .and_then(|()| workspace.forget_setup_code());
        if let Err(error) = forgotten {
            tracing::warn!(%error, "the finished founding's record or setup code stays");
        }
    }
}
