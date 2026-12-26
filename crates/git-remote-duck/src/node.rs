// A running node as this tool talks to it over its /v1 HTTP surface: reads signed by a key, and
// ops signed at the node's tip and waited for until a block carries them.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::Failure;
use abi::chain::{Layer, Preconfirm, Tip};
use abi::{BlobId, Outcome, Refusal, reason};
use borsh_json::Interface;
use chain_frame::frame::{Frame, Signing as _};
use futures::stream::BoxStream;
use futures::{Stream, StreamExt as _};
use keyscheme::Signer;
use node_client::wire::{Change, Served};
use node_client::{Client, Keepalive, Upload};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

const CLIENT: &str = concat!("git-remote-duck/", env!("CARGO_PKG_VERSION"));

/// Who a push acts as: the account of the node's key, or the one a workspace command works for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Acts {
    ByKey,
    ThroughWorkspace,
}

#[derive(Clone)]
pub struct Node {
    client: Client,
    key: Arc<dyn Signer>,
    acts: Acts,
    network: String,

    identity: String,
    blobs: String,
    forge: Option<String>,
    anchor: Arc<Mutex<Tip>>,
    schemas: PathBuf,
    interfaces: Arc<Mutex<BTreeMap<String, Arc<Interface>>>>,
}

impl Node {
    pub async fn of(chain: &ducklink::ChainId, key: Arc<dyn Signer>) -> Result<Node, String> {
        let (client, status) = crate::chain::node_of(chain).await?;
        Node::at(client, status, key)
    }

    pub async fn through_workspace(chain: &ducklink::ChainId) -> Result<Node, String> {
        let node = Node::of(chain, reader_key()).await?;
        Ok(Node {
            acts: Acts::ThroughWorkspace,
            ..node
        })
    }

    fn at(
        client: Client,
        status: node_client::wire::Status,
        key: Arc<dyn Signer>,
    ) -> Result<Node, String> {
        let role = |role| {
            status
                .roles
                .bound(role)
                .cloned()
                .map_err(|refusal| refusal.sentence)
        };
        Ok(Node {
            identity: role(abi::role::IDENTITY)?,
            blobs: role(abi::role::BLOBS)?,
            forge: status.roles.get(abi::role::FORGE).cloned(),
            client,
            key,
            acts: Acts::ByKey,
            anchor: Arc::new(Mutex::new(status.anchor())),
            network: status.network,
            schemas: ducktape_home::root().map_err(|error| error.to_string())?,
            interfaces: Arc::default(),
        })
    }

    pub fn base(&self) -> &str {
        self.client.base()
    }

    pub fn network(&self) -> &str {
        &self.network
    }

    pub fn identity(&self) -> &str {
        &self.identity
    }

    pub fn forge(&self) -> Option<&str> {
        self.forge.as_deref()
    }

    pub async fn changes(
        &self,
        program: &str,
    ) -> node_client::Result<impl Stream<Item = node_client::Result<Change>> + Unpin + use<>> {
        self.client.changes(program).await
    }

    pub fn key(&self) -> Vec<u8> {
        self.key.public_key()
    }

    pub fn signs(&self) -> bool {
        self.acts == Acts::ByKey
    }

    pub fn signer(&self) -> &dyn Signer {
        &*self.key
    }

    pub async fn interface(&self, program: &str) -> Result<Arc<Interface>, Failure> {
        let known = |interfaces: &Mutex<BTreeMap<String, Arc<Interface>>>| {
            let known = interfaces.lock().unwrap_or_else(PoisonError::into_inner);
            known.get(program).cloned()
        };
        if let Some(interface) = known(&self.interfaces) {
            return Ok(interface);
        }
        let signer = || Ok(self.key.clone());
        let read = program_client::followed(&self.schemas, &self.client, CLIENT, signer, program)
            .await
            .map_err(|error| match error {
                program_client::Error::Client(error) => failure(error),
                program_client::Error::Said(said) => Failure::Host(said),
            })?;
        let read = Arc::new(read);
        self.interfaces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(program.to_owned(), Arc::clone(&read));
        Ok(read)
    }

    pub async fn ask(&self, program: &str, query: &impl Serialize) -> Result<Vec<u8>, Failure> {
        let interface = self.interface(program).await?;
        let request = interface.encode_query(&spoken(query)?).map_err(unknown)?;
        self.send(program, request).await
    }

    pub async fn told<R>(&self, program: &str, query: &impl Serialize) -> Result<R, Failure>
    where
        R: DeserializeOwned,
    {
        let answer = self.ask(program, query).await?;
        let interface = self.interface(program).await?;
        let reply = program_client::reply(&interface, program, &answer).map_err(Failure::Host)?;
        serde_json::from_value(reply)
            .map_err(|error| Failure::Host(format!("program {program}'s reply: {error}")))
    }

    pub async fn encoded(&self, program: &str, op: &impl Serialize) -> Result<Vec<u8>, Failure> {
        let interface = self.interface(program).await?;
        interface.encode_op(&spoken(op)?).map_err(unknown)
    }

    async fn send(&self, program: &str, request: Vec<u8>) -> Result<Vec<u8>, Failure> {
        let anchor = *self.anchor.lock().unwrap_or_else(PoisonError::into_inner);
        match self.ask_at(anchor, program, request.clone()).await {
            Err(Failure::Refused(refusal)) if refusal.reason == reason::ANCHOR => {
                let status = self.client.status().await.map_err(failure)?;
                let anchor = status.anchor();
                *self.anchor.lock().unwrap_or_else(PoisonError::into_inner) = anchor;
                self.ask_at(anchor, program, request).await
            }
            asked => asked,
        }
    }

    async fn ask_at(
        &self,
        anchor: Tip,
        program: &str,
        request: Vec<u8>,
    ) -> Result<Vec<u8>, Failure> {
        let frame = Frame::sign_query_as(
            CLIENT,
            &self.key,
            self.network.as_bytes(),
            anchor,
            program,
            request,
        );
        self.client
            .query(Layer::Confirmed, frame.encode())
            .await
            .map_err(failure)
    }

    pub async fn read(&self, ids: &[BlobId]) -> Result<Streamed, Failure> {
        let answer = self.client.blob_stream_in_brotli(ids.to_vec()).await;
        Ok(Streamed {
            answer: answer.map_err(failure)?.boxed(),
            asked: ids.len(),
            read: 0,
        })
    }

    pub async fn read_all(&self, ids: &[BlobId]) -> Result<Vec<Option<Vec<u8>>>, Failure> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut answer = self.read(ids).await?;
        let mut read = Vec::with_capacity(ids.len());
        while let Some(blob) = answer.next().await {
            read.push(blob?);
        }
        Ok(read)
    }

    pub async fn put(&self, kind: &str, body: &[u8]) -> Result<Kept, Failure> {
        let (entry, _) = crate::framed(kind, body)?;
        let id = entry.id;
        let mut file = tempfile::NamedTempFile::new().map_err(host_failure)?;
        file.write_all(body).map_err(host_failure)?;
        let bundle = match self.acts {
            Acts::ByKey => self.put_by_key(kind, entry, file.path()).await?,
            Acts::ThroughWorkspace => crate::workspace::put(kind, file.path())?,
        };
        self.client
            .held(&self.blobs, bundle, &self.key)
            .await
            .map_err(failure)?;
        Ok(Kept { id, bundle })
    }

    async fn put_by_key(
        &self,
        kind: &str,
        entry: blob::contract::Entry,
        path: &Path,
    ) -> Result<u64, Failure> {
        let put = blob::contract::Op::Put { blobs: vec![entry] };
        let frame = self.frame(&self.blobs, abi::encode(&put)).await?;
        let upload = Upload {
            kind: kind.to_owned(),
            path: path.to_path_buf(),
        };
        let (_, receipt) = self
            .client
            .land_blobs(&frame, vec![upload])
            .await
            .map_err(failure)?;
        abi::decode(&applied(receipt.outcome)?).map_err(Failure::Refused)
    }

    pub async fn release(&self, kind: &str, bundle: u64) -> Result<(), Failure> {
        let release = blob::contract::Op::Release {
            from: bundle,
            to: bundle + 1,
            kind: kind.to_owned(),
        };
        if !self.signs() {
            let release = json!({ "release": { "from": bundle, "to": bundle + 1, "kind": kind } });
            return crate::workspace::called(&self.blobs, &release).map(|_| ());
        }
        let frame = self.frame(&self.blobs, abi::encode(&release)).await?;
        let sent = self.client.submit(frame.encode(), Preconfirm::Off).await;
        sent.map(|_| ()).map_err(failure)
    }

    async fn frame(&self, program: &str, payload: Vec<u8>) -> Result<Frame, Failure> {
        let status = self.client.status().await.map_err(failure)?;
        Ok(Frame::sign_as(
            CLIENT,
            &self.key,
            self.network.as_bytes(),
            status.anchor(),
            Some(rand::random()),
            program,
            payload,
        ))
    }

    pub async fn land(
        &self,
        program: &str,
        op: &impl Serialize,
    ) -> Result<(u64, Vec<u8>), Failure> {
        let payload = self.encoded(program, op).await?;
        self.landed(program, payload).await
    }

    async fn landed(&self, program: &str, payload: Vec<u8>) -> Result<(u64, Vec<u8>), Failure> {
        if !self.signs() {
            let why =
                "a workspace command pushes only where forge takes a push in runs (`Receive`)";
            return Err(Failure::Host(why.to_owned()));
        }
        let frame = self.frame(program, payload).await?;
        let (height, receipt) = self.client.land(&frame).await.map_err(failure)?;
        Ok((height, applied(receipt.outcome)?))
    }

    pub async fn returned<R>(&self, program: &str, op: &impl Serialize) -> Result<(u64, R), Failure>
    where
        R: DeserializeOwned,
    {
        let read = |returned| {
            serde_json::from_value(returned)
                .map_err(|error| Failure::Host(format!("what program {program} returned: {error}")))
        };
        if !self.signs() {
            let returned = read(crate::workspace::called(program, &spoken(op)?)?)?;
            let height = self.client.status().await.map_err(failure)?.height;
            return Ok((height, returned));
        }
        let payload = self.encoded(program, op).await?;
        let (height, output) = self.landed(program, payload.clone()).await?;
        let interface = self.interface(program).await?;
        let mut answer = interface.returned(program, &payload, &output);
        Ok((height, read(answer["returned"].take())?))
    }

    pub async fn takes(&self, program: &str, op: &impl Serialize) -> Result<bool, Failure> {
        let interface = self.interface(program).await?;
        Ok(interface.encode_op(&spoken(op)?).is_ok())
    }
}

pub struct Kept {
    pub id: BlobId,
    pub bundle: u64,
}

pub struct Streamed {
    answer: BoxStream<'static, node_client::Result<Served>>,
    asked: usize,
    read: usize,
}

impl Streamed {
    pub async fn next(&mut self) -> Option<Result<Option<Vec<u8>>, Failure>> {
        let blob = match self.answer.next().await? {
            Ok(served) => served.held().map_err(Failure::Refused),
            Err(error) => Err(Failure::Host(format!(
                "the node's blob answer broke ({}) after {} of the {} blobs asked",
                crate::with_causes(&error),
                self.read,
                self.asked
            ))),
        };
        self.read += 1;
        Some(blob)
    }
}

pub fn client(base: impl Into<String>) -> Result<Client, String> {
    let http = reqwest::Client::builder().user_agent(CLIENT);
    Client::using(http, base, Keepalive::CHROMIUM)
        .map_err(|error| format!("an HTTP client: {error}"))
}

fn spoken(value: &impl Serialize) -> Result<serde_json::Value, Failure> {
    serde_json::to_value(value).map_err(|error| Failure::Host(error.to_string()))
}

fn unknown(fault: borsh_json::Fault) -> Failure {
    Failure::Refused(Refusal::new(reason::INVALID_INPUT, fault.to_string()))
}

fn applied(outcome: Outcome) -> Result<Vec<u8>, Failure> {
    match outcome {
        Outcome::Applied { output } => Ok(output),
        Outcome::Rejected(refusal) => Err(Failure::Refused(refusal)),
    }
}

fn host_failure(error: std::io::Error) -> Failure {
    Failure::Host(error.to_string())
}

fn failure(error: node_client::Error) -> Failure {
    match error {
        node_client::Error::Refused(refusal) => Failure::Refused(refusal),
        other => Failure::Host(crate::with_causes(&other)),
    }
}

pub fn git_key(chain: &ducklink::ChainId) -> Result<Arc<dyn Signer>, String> {
    crate::keys::open(chain)?.ok_or_else(|| {
        format!(
            "this machine has no git key for {chain}: `git duck login <node-url>` makes one and puts it on your account"
        )
    })
}

pub fn reader_key() -> Arc<dyn Signer> {
    keystore::Kind::Ed25519.signer(&keystore::kind::new_seed())
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{ACCEPT_ENCODING, CONTENT_ENCODING};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    const BROTLI: &str = "br";

    async fn packed(plain: &[u8]) -> Vec<u8> {
        let mut packed = Vec::new();
        let mut encoder = async_compression::tokio::bufread::BrotliEncoder::new(plain);
        encoder.read_to_end(&mut packed).await.unwrap();
        packed
    }

    fn served(coding: Option<&'static str>, answer: Vec<u8>) -> String {
        use axum::response::IntoResponse as _;
        let router = axum::Router::new().route(
            node_client::wire::route::BLOBS,
            axum::routing::post(move |headers: axum::http::HeaderMap| async move {
                assert_eq!(headers[ACCEPT_ENCODING], BROTLI);
                match coding {
                    Some(coding) => ([(CONTENT_ENCODING, coding)], answer).into_response(),
                    None => answer.into_response(),
                }
            }),
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        tokio::spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, router).await.unwrap();
        });
        base
    }

    #[test]
    fn blobs_read_the_same_from_a_node_that_codes_its_answer_and_one_that_does_not() {
        let blobs: Vec<Option<Vec<u8>>> = vec![
            Some(b"blob 2\0ab".to_vec()),
            None,
            Some(vec![7; 3 << 20]),
            Some((0..1 << 16).map(|n: u32| n.to_le_bytes()[0]).collect()),
        ];
        let ids: Vec<BlobId> = (0..blobs.len() as u8)
            .map(|n| blob::id_of(abi::HashKind::Sha256, &[n]).unwrap())
            .collect();
        let plain = abi::encode(&blobs);
        runtime().block_on(async {
            let node = node_at(served(None, plain.clone()));
            assert_eq!(node.read_all(&ids).await.unwrap(), blobs);
            let node = node_at(served(Some(BROTLI), packed(&plain).await));
            assert_eq!(node.read_all(&ids).await.unwrap(), blobs);
            let node = node_at(served(Some("zstd"), plain));
            let Err(Failure::Host(said)) = node.read_all(&ids).await else {
                panic!("a coding nobody asked for is not read as blobs");
            };
            assert!(said.contains("zstd"), "{said}");
        });
    }

    #[test]
    fn a_failed_blob_is_its_own_refusal_and_a_cut_that_brings_nothing_says_how_far_it_got() {
        let failed = Refusal::new(reason::NOT_FOUND, "this node does not hold it yet");
        let mut head = abi::encode(&3u32);
        head.extend(abi::encode(&Served::Held(b"blob 2\0ab".to_vec())));
        head.extend(abi::encode(&Served::Failed(failed.clone())));
        let ids: Vec<BlobId> = (0..3u8)
            .map(|n| blob::id_of(abi::HashKind::Sha256, &[n]).unwrap())
            .collect();
        let asked_again = ids[2];
        runtime().block_on(async {
            let base = cut_after(move |nth, asked| match nth {
                0 => ("", head.clone()),
                _ => {
                    let left: Vec<BlobId> = abi::decode(asked).unwrap();
                    assert_eq!(left, vec![asked_again]);
                    ("", abi::encode(&1u32))
                }
            });
            let node = node_at(base.await);
            let mut answer = node.read(&ids).await.unwrap();
            let first = answer.next().await.unwrap().unwrap();
            assert_eq!(first, Some(b"blob 2\0ab".to_vec()));
            let Some(Err(Failure::Refused(refusal))) = answer.next().await else {
                panic!("a blob the node could not serve answers its refusal");
            };
            assert_eq!(refusal, failed);
            let Some(Err(Failure::Host(said))) = answer.next().await else {
                panic!("an answer that brings nothing more fails");
            };
            assert!(said.contains("after 2 of the 3 blobs asked"), "{said}");
            assert!(answer.next().await.is_none());
        });
    }

    #[test]
    fn a_coded_answer_cut_midway_is_gone_on_from_the_plain_bytes_it_gave() {
        let mut state = 1u32;
        let body: Vec<u8> = std::iter::repeat_with(|| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            state.to_be_bytes()[0]
        })
        .take(1 << 20)
        .collect();
        let framed = blob::frame("blob", &body).unwrap();
        let id = blob::id_of(abi::HashKind::Sha256, &framed).unwrap();
        runtime().block_on(async {
            let whole = abi::encode(&vec![Served::Held(framed.clone())]);
            let mut coded = packed(&whole).await;
            coded.truncate(coded.len() / 2);
            let base = cut_after(move |nth, asked| match nth {
                0 => ("content-encoding: br\r\n", coded.clone()),
                _ => {
                    let left: Vec<(BlobId, u64, u64)> = abi::decode(asked).unwrap();
                    let [(of, offset, len)] = left[..] else {
                        panic!("one blob is left: {left:?}");
                    };
                    let goes_on = offset > 0 && offset + len == body.len() as u64;
                    assert!(of == id && goes_on, "{left:?}");
                    let mut rest = abi::encode(&1u32);
                    rest.push(1);
                    rest.extend_from_slice(&body[offset as usize..]);
                    ("", rest)
                }
            });
            let read = node_at(base.await).read_all(&[id]).await.unwrap();
            assert!(read == vec![Some(framed)]);
        });
    }

    async fn cut_after(
        mut answer: impl FnMut(usize, &[u8]) -> (&'static str, Vec<u8>) + Send + 'static,
    ) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            for nth in 0.. {
                let (mut stream, _) = listener.accept().await.unwrap();
                let asked = asked_outcomes(&mut stream).await;
                let (header, bytes) = answer(nth, &asked);
                let size = bytes.len();
                let mut sent = format!(
                    "HTTP/1.1 200 OK\r\n{header}transfer-encoding: chunked\r\n\r\n{size:x}\r\n"
                )
                .into_bytes();
                sent.extend(bytes);
                sent.extend(b"\r\n");
                stream.write_all(&sent).await.unwrap();
            }
        });
        base
    }

    async fn asked_outcomes(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
        let mut read = Vec::new();
        let mut chunk = [0; 1024];
        let end = loop {
            if let Some(end) = read.windows(4).position(|end| end == b"\r\n\r\n") {
                break end + 4;
            }
            let n = stream.read(&mut chunk).await.unwrap();
            read.extend_from_slice(&chunk[..n]);
        };
        let head = String::from_utf8_lossy(&read[..end]).to_ascii_lowercase();
        assert!(
            head.contains(node_client::wire::OUTCOMES_HEADER),
            "a blob read asks for each blob's outcome: {head}"
        );
        let length: usize = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .map_or(0, |length| length.trim().parse().unwrap());
        while read.len() < end + length {
            let n = stream.read(&mut chunk).await.unwrap();
            read.extend_from_slice(&chunk[..n]);
        }
        read.split_off(end)
    }

    fn node_at(base: String) -> Node {
        Node {
            client: Client::new(base),
            key: reader_key(),
            acts: Acts::ByKey,
            network: "network".into(),
            identity: "identity".into(),
            blobs: "blobs".into(),
            forge: None,
            schemas: ducktape_home::root().unwrap(),
            interfaces: Arc::default(),
            anchor: Arc::new(Mutex::new(Tip {
                height: 0,
                id: [0; 32],
            })),
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }
}
