// A running node as this tool talks to it over its /v1 HTTP surface: reads signed by a key, and
// ops signed at the node's tip and waited for until a block carries them.

use std::io::Write as _;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use crate::Failure;
use abi::chain::{Layer, Tip};
use abi::{BlobId, Outcome, Refusal, reason};
use chain_frame::frame::{Frame, Signing as _};
use commonware_cryptography::{Signer as _, ed25519};
use node_client::{Client, Keepalive, Upload};

const CLIENT: &str = concat!("git-remote-duck/", env!("CARGO_PKG_VERSION"));

const KEEPALIVE: Keepalive = Keepalive {
    idle: Duration::from_secs(45),
    interval: Duration::from_secs(45),
};

#[derive(Clone)]
pub struct Node {
    client: Client,
    key: ed25519::PrivateKey,
    network: String,

    identity: String,
    blobs: String,
    packs: Arc<OnceLock<bool>>,
    anchor: Arc<Mutex<Tip>>,
}

impl Node {
    pub async fn connect(url: &str, key: ed25519::PrivateKey) -> Result<Node, String> {
        let client = client(url.trim_end_matches('/'))?;
        let status = client
            .status()
            .await
            .map_err(|error| format!("{url}: {}", crate::with_causes(&error)))?;
        Node::at(client, status, key)
    }

    pub async fn of(chain: &ducklink::ChainId, key: ed25519::PrivateKey) -> Result<Node, String> {
        let (client, status) = crate::chain::node_of(chain).await?;
        Node::at(client, status, key)
    }

    fn at(
        client: Client,
        status: node_client::wire::Status,
        key: ed25519::PrivateKey,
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
            client,
            key,
            anchor: Arc::new(Mutex::new(status.anchor())),
            network: status.network,
            packs: Arc::default(),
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

    pub fn http(&self) -> &reqwest::Client {
        self.client.http()
    }

    pub fn key(&self) -> Vec<u8> {
        self.key.public_key().as_ref().to_vec()
    }

    pub async fn ask(&self, program: &str, request: Vec<u8>) -> Result<Vec<u8>, Failure> {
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
        let body = abi::encode(&ids);
        let (response, decoder) = match self.packs().await? {
            true => (
                self.post(BLOBS_ZSTD, &body).await?,
                Some(Decoder::new().map_err(host_failure)?),
            ),
            false => (
                self.post(node_client::wire::route::BLOBS, &body).await?,
                None,
            ),
        };
        let status = response.status();
        if status != reqwest::StatusCode::OK {
            let body = response.bytes().await.map_err(http_failure)?;
            let refused = (status == reqwest::StatusCode::BAD_REQUEST)
                .then(|| abi::decode::<Refusal>(&body).ok())
                .flatten();
            return Err(match refused {
                Some(refusal) => Failure::Refused(refusal),
                None => Failure::Host(format!(
                    "the node answered {status}: {}",
                    String::from_utf8_lossy(&body)
                )),
            });
        }
        let mut streamed = Streamed {
            response,
            decoder,
            unframed: Unframed::default(),
            left: 0,
            asked: ids.len(),
            read: 0,
        };
        let count = loop {
            if let Some(count) = streamed.unframed.word() {
                break count;
            }
            streamed.more().await?;
        };
        if count as usize != ids.len() {
            return Err(Failure::Host(format!(
                "the node answers {count} blobs of the {} asked",
                ids.len()
            )));
        }
        streamed.left = count;
        Ok(streamed)
    }

    async fn packs(&self) -> Result<bool, Failure> {
        if let Some(&packs) = self.packs.get() {
            return Ok(packs);
        }
        let none: Vec<BlobId> = Vec::new();
        let asked = self.post(BLOBS_ZSTD, &abi::encode(&none)).await?;
        let packs = match asked.status() {
            reqwest::StatusCode::OK => true,
            reqwest::StatusCode::NOT_FOUND => false,
            status => {
                return Err(Failure::Host(format!(
                    "the node answered {status} to an empty {BLOBS_ZSTD}"
                )));
            }
        };
        Ok(*self.packs.get_or_init(|| packs))
    }

    async fn post(&self, route: &str, body: &[u8]) -> Result<reqwest::Response, Failure> {
        let url = format!("{}{route}", self.client.base());
        self.client
            .http()
            .post(&url)
            .header(node_client::wire::OUTCOMES_HEADER, "1")
            .body(body.to_vec())
            .send()
            .await
            .map_err(|error| failure(node_client::Error::from(error)))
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

    pub async fn put(&self, kind: &str, body: &[u8]) -> Result<BlobId, Failure> {
        let (entry, _) = crate::framed(kind, body)?;
        let id = entry.id;
        let mut file = tempfile::NamedTempFile::new().map_err(host_failure)?;
        file.write_all(body).map_err(host_failure)?;
        let put = blob::contract::Op::Put { blobs: vec![entry] };
        let frame = self.frame(&self.blobs, abi::encode(&put)).await?;
        let upload = Upload {
            kind: kind.to_owned(),
            path: file.path().to_path_buf(),
        };
        let (_, receipt) = self
            .client
            .land_blobs(&frame, vec![upload])
            .await
            .map_err(failure)?;
        let bundle: u64 = abi::decode(&applied(receipt.outcome)?).map_err(Failure::Refused)?;
        self.client
            .held(&self.blobs, bundle, &self.key)
            .await
            .map_err(failure)?;
        Ok(id)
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

    pub async fn land(&self, program: &str, payload: Vec<u8>) -> Result<(u64, Vec<u8>), Failure> {
        let frame = self.frame(program, payload).await?;
        let (height, receipt) = self.client.land(&frame).await.map_err(failure)?;
        Ok((height, applied(receipt.outcome)?))
    }
}

const BLOBS_ZSTD: &str = "/v1/blobs/zstd";

type Decoder = zstd::stream::raw::Decoder<'static>;

pub struct Streamed {
    response: reqwest::Response,
    decoder: Option<Decoder>,
    unframed: Unframed,
    left: u32,
    asked: usize,
    read: usize,
}

impl Streamed {
    pub async fn next(&mut self) -> Option<Result<Option<Vec<u8>>, Failure>> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        let blob = self.blob().await;
        self.read += 1;
        Some(blob)
    }

    async fn blob(&mut self) -> Result<Option<Vec<u8>>, Failure> {
        loop {
            if let Some(served) = self.unframed.blob()? {
                return served.held().map_err(Failure::Refused);
            }
            self.more().await?;
        }
    }

    async fn more(&mut self) -> Result<(), Failure> {
        let chunk = match self.response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => return Err(self.cut("ended".into())),
            Err(error) => return Err(self.cut(format!("broke ({})", crate::with_causes(&error)))),
        };
        match &mut self.decoder {
            Some(decoder) => self.unframed.feed(&inflated(decoder, &chunk)?),
            None => self.unframed.feed(&chunk),
        }
        Ok(())
    }

    fn cut(&mut self, how: String) -> Failure {
        self.left = 0;
        Failure::Host(format!(
            "the node's blob answer {how} after {} of the {} blobs asked",
            self.read, self.asked
        ))
    }
}

fn inflated(decoder: &mut Decoder, packed: &[u8]) -> Result<Vec<u8>, Failure> {
    use zstd::stream::raw::{InBuffer, Operation, OutBuffer};
    let mut out = Vec::new();
    let mut input = InBuffer::around(packed);
    loop {
        let mut room = vec![0; zstd::zstd_safe::DCtx::out_size()];
        let mut output = OutBuffer::around(&mut room[..]);
        decoder
            .run(&mut input, &mut output)
            .map_err(|error| Failure::Host(format!("the node's zstd blob answer: {error}")))?;
        let wrote = output.pos();
        out.extend_from_slice(&room[..wrote]);
        let drained = input.pos() == packed.len() && wrote < room.len();
        if drained {
            return Ok(out);
        }
    }
}

#[derive(Default)]
struct Unframed {
    held: Vec<u8>,
    at: usize,
}

impl Unframed {
    fn feed(&mut self, chunk: &[u8]) {
        self.held.drain(..self.at);
        self.at = 0;
        self.held.extend_from_slice(chunk);
    }

    fn word_at(&self, at: usize) -> Option<u32> {
        let bytes = self.held.get(at..at + 4)?;
        let mut word = [0; 4];
        word.copy_from_slice(bytes);
        Some(u32::from_le_bytes(word))
    }

    fn word(&mut self) -> Option<u32> {
        let word = self.word_at(self.at)?;
        self.at += 4;
        Some(word)
    }

    fn blob(&mut self) -> Result<Option<node_client::wire::Served>, Failure> {
        let framed = node_client::wire::Served::framed(&self.held[self.at..])
            .map_err(|refusal| Failure::Host(format!("the node's blob answer: {refusal}")))?;
        let Some((served, used)) = framed else {
            return Ok(None);
        };
        self.at += used;
        Ok(Some(served))
    }
}

pub fn client(base: impl Into<String>) -> Result<Client, String> {
    let http = reqwest::Client::builder().user_agent(CLIENT);
    Client::using(http, base, KEEPALIVE).map_err(|error| format!("an HTTP client: {error}"))
}

fn http_failure(error: reqwest::Error) -> Failure {
    Failure::Host(crate::with_causes(&error))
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

pub fn git_key(chain: &ducklink::ChainId) -> Result<ed25519::PrivateKey, String> {
    crate::keys::open(chain)?.ok_or_else(|| {
        format!(
            "this machine has no git key for {chain}: `git duck login <node-url>` makes one and puts it on your account"
        )
    })
}

pub fn reader_key() -> ed25519::PrivateKey {
    use commonware_codec::{Copying, DecodeExt as _};
    let seed: [u8; 32] = rand::random();
    ed25519::PrivateKey::decode(Copying(seed.as_slice())).expect("any 32 bytes are an ed25519 seed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use node_client::wire::Served;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    #[test]
    fn a_streamed_answer_reads_as_the_whole_one_however_it_is_cut() {
        let blobs = vec![
            Served::Held(b"blob 2\0ab".to_vec()),
            Served::Absent,
            Served::Failed(Refusal::new(reason::NOT_FOUND, "not held here")),
            Served::Held(Vec::new()),
        ];
        let whole = abi::encode(&blobs);
        for cut in [1, 2, 3, 7, whole.len()] {
            let mut unframed = Unframed::default();
            let mut chunks = whole.chunks(cut);
            let mut next = |unframed: &mut Unframed| unframed.feed(chunks.next().unwrap());
            let count = loop {
                if let Some(count) = unframed.word() {
                    break count;
                }
                next(&mut unframed);
            };
            assert_eq!(count as usize, blobs.len());
            let mut read = Vec::new();
            while read.len() < blobs.len() {
                match unframed.blob().unwrap() {
                    Some(blob) => read.push(blob),
                    None => next(&mut unframed),
                }
            }
            assert_eq!(read, blobs, "cut every {cut} bytes");
        }
        let mut unframed = Unframed::default();
        unframed.feed(&[7]);
        assert!(unframed.blob().is_err());
    }

    #[test]
    fn a_zstd_answer_reads_as_the_plain_one_however_it_is_cut() {
        let blobs: Vec<Option<Vec<u8>>> = vec![
            Some(b"blob 2\0ab".to_vec()),
            None,
            Some(vec![7; 3 << 20]),
            Some((0..1 << 16).map(|n: u32| n.to_le_bytes()[0]).collect()),
        ];
        let plain = abi::encode(&blobs);
        let packed = zstd::stream::encode_all(plain.as_slice(), 3).unwrap();
        for cut in [1, 7, 4096, packed.len()] {
            let mut decoder = Decoder::new().unwrap();
            let mut read = Vec::new();
            for chunk in packed.chunks(cut) {
                read.extend(inflated(&mut decoder, chunk).unwrap());
            }
            assert_eq!(read, plain, "cut every {cut} bytes");
        }
        let mut decoder = Decoder::new().unwrap();
        assert!(inflated(&mut decoder, b"not zstd").is_err());
    }

    type Asked = Arc<Mutex<Vec<(&'static str, usize)>>>;

    fn served(with_zstd: bool, answer: Vec<u8>) -> (String, Asked) {
        let asked = Asked::default();
        let packed = zstd::stream::encode_all(answer.as_slice(), 3).unwrap();
        let heard = asked.clone();
        let router = axum::Router::new().route(
            node_client::wire::route::BLOBS,
            axum::routing::post(move |body: axum::body::Bytes| async move {
                heard
                    .lock()
                    .unwrap()
                    .push((node_client::wire::route::BLOBS, body.len()));
                answer
            }),
        );
        let heard = asked.clone();
        let router = router.route(
            BLOBS_ZSTD,
            axum::routing::post(move |body: axum::body::Bytes| async move {
                heard.lock().unwrap().push((BLOBS_ZSTD, body.len()));
                match with_zstd {
                    true => (axum::http::StatusCode::OK, packed),
                    false => (axum::http::StatusCode::NOT_FOUND, Vec::new()),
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
        (base, asked)
    }

    #[test]
    fn the_zstd_route_is_asked_once_with_no_ids_and_reads_go_where_it_answered() {
        let blobs: Vec<Option<Vec<u8>>> =
            vec![Some(b"blob 2\0ab".to_vec()), None, Some(vec![7; 1 << 20])];
        let ids: Vec<BlobId> = (0..blobs.len() as u8)
            .map(|n| blob::id_of(abi::HashKind::Sha256, &[n]).unwrap())
            .collect();
        let none: Vec<BlobId> = Vec::new();
        let probe = (BLOBS_ZSTD, abi::encode(&none).len());
        let asking = abi::encode(&ids).len();
        for (with_zstd, routes) in [
            (
                true,
                vec![probe, (BLOBS_ZSTD, asking), (BLOBS_ZSTD, asking)],
            ),
            (
                false,
                vec![
                    probe,
                    (node_client::wire::route::BLOBS, asking),
                    (node_client::wire::route::BLOBS, asking),
                ],
            ),
        ] {
            let runtime = runtime();
            let (read, asked) = runtime.block_on(async {
                let (base, asked) = served(with_zstd, abi::encode(&blobs));
                let node = node_at(base);
                let first = node.read_all(&ids).await.unwrap();
                assert_eq!(first, node.read_all(&ids).await.unwrap());
                (first, asked)
            });
            assert_eq!(read, blobs, "zstd route served: {with_zstd}");
            assert_eq!(
                *asked.lock().unwrap(),
                routes,
                "zstd route served: {with_zstd}"
            );
        }
    }

    #[test]
    fn a_failed_blob_is_its_own_refusal_and_a_cut_answer_says_how_far_it_got() {
        let failed = Refusal::new(reason::NOT_FOUND, "this node does not hold it yet");
        let mut head = abi::encode(&3u32);
        head.extend(abi::encode(&Served::Held(b"blob 2\0ab".to_vec())));
        head.extend(abi::encode(&Served::Failed(failed.clone())));
        let ids: Vec<BlobId> = (0..3u8)
            .map(|n| blob::id_of(abi::HashKind::Sha256, &[n]).unwrap())
            .collect();
        runtime().block_on(async {
            let node = node_at(cut_after(head).await);
            let mut answer = node.read(&ids).await.unwrap();
            let first = answer.next().await.unwrap().unwrap();
            assert_eq!(first, Some(b"blob 2\0ab".to_vec()));
            let Some(Err(Failure::Refused(refusal))) = answer.next().await else {
                panic!("a blob the node could not serve answers its refusal");
            };
            assert_eq!(refusal, failed);
            let Some(Err(Failure::Host(said))) = answer.next().await else {
                panic!("an answer cut mid-body fails");
            };
            assert!(said.contains("after 2 of the 3 blobs asked"), "{said}");
            assert!(answer.next().await.is_none());
        });
    }

    async fn cut_after(head: Vec<u8>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (path, outcomes) = asked_path(&mut stream).await;
                let answer = match path.as_str() {
                    _ if !outcomes => {
                        b"HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_vec()
                    }
                    BLOBS_ZSTD => {
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_vec()
                    }
                    _ => {
                        let mut answer =
                            b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n".to_vec();
                        answer.extend(format!("{:x}\r\n", head.len()).into_bytes());
                        answer.extend(&head);
                        answer.extend(b"\r\n");
                        answer
                    }
                };
                stream.write_all(&answer).await.unwrap();
            }
        });
        base
    }

    async fn asked_path(stream: &mut tokio::net::TcpStream) -> (String, bool) {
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
        let length: usize = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .map_or(0, |length| length.trim().parse().unwrap());
        while read.len() < end + length {
            let n = stream.read(&mut chunk).await.unwrap();
            read.extend_from_slice(&chunk[..n]);
        }
        let outcomes = head.contains(node_client::wire::OUTCOMES_HEADER);
        (head.split(' ').nth(1).unwrap().to_owned(), outcomes)
    }

    fn node_at(base: String) -> Node {
        Node {
            client: Client::new(base),
            key: reader_key(),
            network: "network".into(),
            identity: "identity".into(),
            blobs: "blobs".into(),
            packs: Arc::default(),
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
