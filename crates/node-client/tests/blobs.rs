// A blob read against a node whose answers end part way: the read goes on from the byte it holds,
// and ends when the node refuses, no longer serves the blob or brings nothing more.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

use abi::{BlobId, HashKind, Refusal, reason};
use axum::body::{Body, Bytes};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse as _, Response};
use futures::{StreamExt as _, TryStreamExt as _};
use node_client::pieces::PIECE;
use node_client::wire::{Served, route};
use node_client::{Client, Error, Leaf, sim};

/// How the node treats one request; past the last turn it answers whole.
enum Turn {
    Cut(usize),
    Crawls(usize),
    Released,
    Refuses,
    OtherBytes,
    Whole,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    Whole(Vec<BlobId>),
    Ranges(Vec<(BlobId, u64, u64)>),
}

struct Node {
    client: Client,
    asked: Arc<Mutex<Vec<Asked>>>,
}

impl Node {
    fn holding(framed: &[Vec<u8>], turns: Vec<Turn>) -> Node {
        let held: HashMap<BlobId, Vec<u8>> = framed
            .iter()
            .map(|framed| (id_of(framed), framed.clone()))
            .collect();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let heard = asked.clone();
        let turns = Arc::new(Mutex::new(turns.into_iter()));
        let answering = move |uri: Uri, body: Bytes| async move {
            let ask = ask_at(uri.path(), &body);
            heard.lock().unwrap().push(ask.clone());
            let turn = turns.lock().unwrap().next();
            answer(&held, &ask, turn)
        };
        let client = sim::client(axum::Router::new().fallback(answering));
        Node { client, asked }
    }

    fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }

    async fn read(&self, ids: Vec<BlobId>) -> node_client::Result<Vec<Served>> {
        self.client.blob_stream(ids).await?.try_collect().await
    }
}

fn answer(held: &HashMap<BlobId, Vec<u8>>, ask: &Asked, turn: Option<Turn>) -> Response {
    let mut records = records_of(held, ask);
    match turn {
        None | Some(Turn::Whole) => records.into_response(),
        Some(Turn::Cut(sent)) => {
            records.truncate(sent);
            let gone = std::io::Error::from(std::io::ErrorKind::UnexpectedEof);
            let sent = futures::stream::iter([Ok(records), Err(gone)]);
            Body::from_stream(sent).into_response()
        }
        Some(Turn::Crawls(sent)) => {
            records.truncate(sent);
            let sent = futures::stream::iter([Ok::<_, std::io::Error>(records)]);
            Body::from_stream(sent.chain(futures::stream::pending())).into_response()
        }
        Some(Turn::Released) => records_of(&HashMap::new(), ask).into_response(),
        Some(Turn::Refuses) => {
            let refusal = abi::encode(&Refusal::new(reason::WRONG_STATE, "no more"));
            (StatusCode::BAD_REQUEST, refusal).into_response()
        }
        Some(Turn::OtherBytes) => {
            let last = records.len() - 1;
            records[last] ^= 1;
            records.into_response()
        }
    }
}

fn records_of(held: &HashMap<BlobId, Vec<u8>>, ask: &Asked) -> Vec<u8> {
    match ask {
        Asked::Whole(ids) => {
            let served = |id| held.get(id).cloned().map_or(Served::Absent, Served::Held);
            abi::encode(&ids.iter().map(served).collect::<Vec<Served>>())
        }
        Asked::Ranges(ranges) => {
            let mut records = (ranges.len() as u32).to_le_bytes().to_vec();
            for (id, offset, len) in ranges {
                let Some(framed) = held.get(id) else {
                    records.push(0);
                    continue;
                };
                let (_, body) = blob::parse(framed).unwrap();
                records.push(1);
                records.extend_from_slice(&body[*offset as usize..(offset + len) as usize]);
            }
            records
        }
    }
}

fn ask_at(path: &str, body: &[u8]) -> Asked {
    match path {
        route::BLOBS => Asked::Whole(abi::decode(body).unwrap()),
        route::BLOBS_RANGES => Asked::Ranges(abi::decode(body).unwrap()),
        other => panic!("a blob read asks nothing at {other}"),
    }
}

fn body(len: usize, seed: usize) -> Vec<u8> {
    (0..len).map(|n| ((n * 31 + seed) % 251) as u8).collect()
}

fn framed(len: usize, seed: usize) -> Vec<u8> {
    blob::frame("output", &body(len, seed)).unwrap()
}

fn id_of(framed: &[u8]) -> BlobId {
    blob::id_of(HashKind::Sha256, framed).unwrap()
}

const COUNT: usize = 4;
const BEFORE_A_BLOB: usize = 1 + 4;
const BEFORE_A_RANGE: usize = 1;

fn body_before(cut: usize, body_len: usize) -> u64 {
    let header = blob::header("output", body_len as u64).len();
    (cut - COUNT - BEFORE_A_BLOB - header) as u64
}

#[tokio::test]
async fn a_blob_cut_midway_is_gone_on_from_the_byte_held() {
    let len = 1 << 20;
    let whole = framed(len, 0);
    let id = id_of(&whole);
    let node = Node::holding(std::slice::from_ref(&whole), vec![Turn::Cut(700_000)]);
    let read = node.read(vec![id]).await.unwrap();
    assert!(read == vec![Served::Held(whole.clone())]);
    let held = body_before(700_000, len);
    let rest = Asked::Ranges(vec![(id, held, len as u64 - held)]);
    assert_eq!(node.asked(), vec![Asked::Whole(vec![id]), rest]);
    let node = Node::holding(std::slice::from_ref(&whole), vec![Turn::Cut(700_000)]);
    assert!(node.client.blob(id).await.unwrap() == Some(whole));
}

#[tokio::test]
async fn a_blob_longer_than_a_piece_is_read_whole_though_one_connection_crawls() {
    let len = 3 * PIECE as usize + 9;
    let whole = framed(len, 12);
    let id = id_of(&whole);
    for crawling in 0..3 {
        let mut turns: Vec<Turn> = (0..crawling).map(|_| Turn::Whole).collect();
        turns.push(Turn::Crawls(1000));
        let node = Node::holding(std::slice::from_ref(&whole), turns);
        assert!(node.client.blob(id).await.unwrap() == Some(whole.clone()));
        let asked = node.asked();
        assert_eq!(asked[0], Asked::Whole(vec![id]));
        let pieces = [
            Asked::Ranges(vec![(id, PIECE, PIECE)]),
            Asked::Ranges(vec![(id, 2 * PIECE, PIECE)]),
        ];
        assert_eq!(asked[1..3], pieces);
    }
}

#[tokio::test]
async fn a_blob_cut_again_and_again_is_read_whole_while_each_answer_brings_more() {
    let len = 1 << 20;
    let whole = framed(len, 1);
    let id = id_of(&whole);
    let turns = vec![Turn::Cut(400_000), Turn::Cut(300_000), Turn::Cut(6)];
    let node = Node::holding(std::slice::from_ref(&whole), turns);
    let read = node.read(vec![id]).await.unwrap();
    assert!(read == vec![Served::Held(whole)]);
    let first = body_before(400_000, len);
    let second = first + (300_000 - COUNT - BEFORE_A_RANGE) as u64;
    let third = second + 1;
    let from = |held: u64| Asked::Ranges(vec![(id, held, len as u64 - held)]);
    let asked = vec![
        Asked::Whole(vec![id]),
        from(first),
        from(second),
        from(third),
    ];
    assert_eq!(node.asked(), asked);
}

#[tokio::test]
async fn a_run_cut_inside_one_blob_asks_its_rest_alone_and_then_the_blobs_after_it() {
    let run = [framed(300, 2), framed(500, 3), framed(400, 4)];
    let ids: Vec<BlobId> = run.iter().map(|framed| id_of(framed)).collect();
    let inside_the_second = BEFORE_A_BLOB + run[0].len() + 100;
    let node = Node::holding(&run, vec![Turn::Cut(COUNT + inside_the_second)]);
    let read = node.read(ids.clone()).await.unwrap();
    let served: Vec<Served> = run.iter().cloned().map(Served::Held).collect();
    assert_eq!(read, served);
    let held = body_before(COUNT + 100, 500);
    let asked = vec![
        Asked::Whole(ids.clone()),
        Asked::Ranges(vec![(ids[1], held, 500 - held)]),
        Asked::Whole(vec![ids[2]]),
    ];
    assert_eq!(node.asked(), asked);
}

#[tokio::test]
async fn wherever_an_answer_is_cut_the_run_is_read_whole_unless_it_brought_nothing() {
    let run = [framed(9, 5), framed(7, 6)];
    let ids: Vec<BlobId> = run.iter().map(|framed| id_of(framed)).collect();
    let served: Vec<Served> = run.iter().cloned().map(Served::Held).collect();
    let answer = abi::encode(&served).len();
    let brings_a_byte = COUNT + BEFORE_A_BLOB + blob::header("output", 9).len();
    for cut in 0..answer {
        let node = Node::holding(&run, vec![Turn::Cut(cut)]);
        let read = node.read(ids.clone()).await;
        let brought_nothing = cut < brings_a_byte;
        if brought_nothing {
            let ended = read.unwrap_err();
            assert_eq!(ended.transient(), Some("source_dropped"), "cut at {cut}");
            assert_eq!(node.asked().len(), 1, "cut at {cut}");
            continue;
        }
        assert_eq!(read.unwrap(), served, "cut at {cut}");
    }
}

#[tokio::test]
async fn an_answer_that_brings_nothing_more_ends_the_read_with_its_cut() {
    let whole = framed(3000, 7);
    let id = id_of(&whole);
    let tag_of_the_range = COUNT + BEFORE_A_RANGE;
    for nothing_more in [0, COUNT, tag_of_the_range] {
        let turns = vec![Turn::Cut(1000), Turn::Cut(nothing_more)];
        let node = Node::holding(std::slice::from_ref(&whole), turns);
        let ended = node.client.blob(id).await.unwrap_err();
        assert_eq!(ended.transient(), Some("source_dropped"), "{ended}");
        assert_eq!(node.asked().len(), 2);
    }
}

#[tokio::test]
async fn a_blob_the_node_lets_go_of_or_refuses_after_a_cut_is_answered_so() {
    let whole = framed(3000, 8);
    let id = id_of(&whole);
    let turns = vec![Turn::Cut(1000), Turn::Released];
    let node = Node::holding(std::slice::from_ref(&whole), turns);
    assert_eq!(node.client.blob(id).await.unwrap(), None);
    let turns = vec![Turn::Cut(1000), Turn::Refuses];
    let node = Node::holding(&[whole], turns);
    let refused = node.client.blob(id).await.unwrap_err();
    assert!(
        matches!(&refused, Error::Refused(refusal) if refusal.reason == reason::WRONG_STATE),
        "{refused}"
    );
}

#[tokio::test]
async fn a_blob_joined_from_two_answers_is_checked_against_its_id() {
    let whole = framed(3000, 9);
    let id = id_of(&whole);
    let turns = vec![Turn::Cut(1000), Turn::OtherBytes];
    let node = Node::holding(&[whole], turns);
    let joined = node.client.blob(id).await;
    assert!(
        matches!(joined, Err(Error::Misnamed(misnamed)) if misnamed == id),
        "{joined:?}"
    );
}

#[tokio::test]
async fn ranges_cut_midway_go_on_from_the_byte_held_with_the_ranges_after_it() {
    let whole = framed(3000, 10);
    let id = id_of(&whole);
    let ranges = [(id, 100, 50), (id, 1000, 900), (id, 2000, 10)];
    let into_the_second = BEFORE_A_RANGE + 50 + BEFORE_A_RANGE + 400;
    let turns = vec![Turn::Cut(COUNT + into_the_second)];
    let node = Node::holding(&[whole], turns);
    let answers = node.client.blob_ranges(&ranges).await.unwrap();
    let read: Vec<Served> = answers.try_collect().await.unwrap();
    let body = body(3000, 10);
    let served = [&body[100..150], &body[1000..1900], &body[2000..2010]];
    let served: Vec<Served> = served.map(|bytes| Served::Held(bytes.to_vec())).to_vec();
    assert_eq!(read, served);
    let rest = Asked::Ranges(vec![(id, 1400, 500), (id, 2000, 10)]);
    assert_eq!(node.asked(), vec![Asked::Ranges(ranges.to_vec()), rest]);
}

#[tokio::test]
async fn a_file_laid_out_from_leaves_is_whole_though_the_answer_was_cut() {
    let sizes = [400usize, 400, 150];
    let run: Vec<Vec<u8>> = (11..).zip(sizes).map(|(n, len)| framed(len, n)).collect();
    let leaves = run
        .iter()
        .zip(sizes)
        .enumerate()
        .map(|(at, (framed, len))| Leaf {
            id: id_of(framed),
            offset: at as u64 * 400,
            len: len as u64,
        })
        .collect();
    let node = Node::holding(&run, vec![Turn::Cut(600)]);
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("read");
    let read = node
        .client
        .read_leaves(leaves, to.clone(), NonZeroUsize::MIN);
    read.await.unwrap();
    let laid: Vec<u8> = (11..)
        .zip(sizes)
        .flat_map(|(n, len)| body(len, n))
        .collect();
    assert_eq!(std::fs::read(&to).unwrap(), laid);
}

#[tokio::test]
async fn a_read_of_no_blobs_asks_the_node_nothing() {
    let node = Node::holding(&[], Vec::new());
    let mut answers = Box::pin(node.client.blob_stream(Vec::new()).await.unwrap());
    assert!(answers.next().await.is_none());
    assert_eq!(node.asked(), Vec::new());
}

/// The protocols that the first connection of whoever `asks` offers the node to speak.
async fn offered<T>(asks: impl AsyncFnOnce(Client) -> node_client::Result<T>) -> Vec<String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(format!("https://{}", listener.local_addr().unwrap()));
    let hears = tokio::task::spawn_blocking(move || {
        let (mut connection, _) = listener.accept().unwrap();
        let mut hello = rustls::server::Acceptor::default();
        loop {
            hello.read_tls(&mut connection).unwrap();
            if let Some(hello) = hello.accept().ok().unwrap() {
                let hello = hello.client_hello();
                let named = |name: &[u8]| String::from_utf8(name.to_vec()).unwrap();
                return hello.alpn().unwrap().map(named).collect();
            }
        }
    });
    let (offered, answered) = tokio::join!(hears, asks(client));
    assert!(answered.is_err(), "the node only hears");
    offered.unwrap()
}

#[tokio::test]
async fn a_read_in_pieces_gives_each_ask_a_connection_of_its_own() {
    let id = BlobId::Sha256([7; 32]);
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("read");
    let leaf = Leaf {
        id,
        offset: 0,
        len: 1,
    };
    let streams = NonZeroUsize::new(2).unwrap();
    assert_eq!(
        offered(async |node| node.status().await).await,
        ["h2", "http/1.1"]
    );
    assert_eq!(
        offered(async |node| node.blob(id).await).await,
        ["http/1.1"]
    );
    let leaves = async |node: Client| node.read_leaves(vec![leaf], to, streams).await;
    assert_eq!(offered(leaves).await, ["http/1.1"]);
}
