// A blob read against a node whose answers end part way: the read goes on from the byte it holds,
// and ends when the node refuses, no longer serves the blob or brings nothing more.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

use abi::{BlobId, HashKind, Refusal, reason};
use futures::{StreamExt as _, TryStreamExt as _};
use node_client::wire::{Served, route};
use node_client::{Client, Error, Leaf};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// How the node treats one request; past the last turn it answers whole.
enum Turn {
    Cut(usize),
    Released,
    Refuses,
    OtherBytes,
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
    async fn holding(framed: &[Vec<u8>], turns: Vec<Turn>) -> Node {
        let held: HashMap<BlobId, Vec<u8>> = framed
            .iter()
            .map(|framed| (id_of(framed), framed.clone()))
            .collect();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = Client::new(format!("http://{}", listener.local_addr().unwrap()));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let heard = asked.clone();
        tokio::spawn(async move {
            let mut turns = turns.into_iter();
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let ask = ask_on(&mut stream).await;
                heard.lock().unwrap().push(ask.clone());
                let (status, answer, sent) = answer(&held, &ask, turns.next());
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    answer.len()
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&answer[..sent]).await.unwrap();
            }
        });
        Node { client, asked }
    }

    fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }

    async fn read(&self, ids: Vec<BlobId>) -> node_client::Result<Vec<Served>> {
        self.client.blob_stream(ids).await?.try_collect().await
    }
}

fn answer(
    held: &HashMap<BlobId, Vec<u8>>,
    ask: &Asked,
    turn: Option<Turn>,
) -> (u16, Vec<u8>, usize) {
    let mut records = records_of(held, ask);
    match turn {
        None => (200, records.clone(), records.len()),
        Some(Turn::Cut(sent)) => (200, records, sent),
        Some(Turn::Released) => {
            let released = records_of(&HashMap::new(), ask);
            (200, released.clone(), released.len())
        }
        Some(Turn::Refuses) => {
            let refusal = abi::encode(&Refusal::new(reason::WRONG_STATE, "no more"));
            (400, refusal.clone(), refusal.len())
        }
        Some(Turn::OtherBytes) => {
            let last = records.len() - 1;
            records[last] ^= 1;
            (200, records, last + 1)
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

async fn ask_on(stream: &mut tokio::net::TcpStream) -> Asked {
    let mut read = Vec::new();
    let mut chunk = [0; 1024];
    let body_at = loop {
        if let Some(end) = read.windows(4).position(|end| end == b"\r\n\r\n") {
            break end + 4;
        }
        let n = stream.read(&mut chunk).await.unwrap();
        read.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&read[..body_at]).to_ascii_lowercase();
    let length: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map(|length| length.trim().parse().unwrap())
        .unwrap();
    while read.len() < body_at + length {
        let n = stream.read(&mut chunk).await.unwrap();
        read.extend_from_slice(&chunk[..n]);
    }
    let body = &read[body_at..];
    match head.split(' ').nth(1).unwrap() {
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
    let node = Node::holding(std::slice::from_ref(&whole), vec![Turn::Cut(700_000)]).await;
    let read = node.read(vec![id]).await.unwrap();
    assert!(read == vec![Served::Held(whole.clone())]);
    let held = body_before(700_000, len);
    let rest = Asked::Ranges(vec![(id, held, len as u64 - held)]);
    assert_eq!(node.asked(), vec![Asked::Whole(vec![id]), rest]);
    let node = Node::holding(std::slice::from_ref(&whole), vec![Turn::Cut(700_000)]).await;
    assert!(node.client.blob(id).await.unwrap() == Some(whole));
}

#[tokio::test]
async fn a_blob_cut_again_and_again_is_read_whole_while_each_answer_brings_more() {
    let len = 1 << 20;
    let whole = framed(len, 1);
    let id = id_of(&whole);
    let turns = vec![Turn::Cut(400_000), Turn::Cut(300_000), Turn::Cut(6)];
    let node = Node::holding(std::slice::from_ref(&whole), turns).await;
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
    let node = Node::holding(&run, vec![Turn::Cut(COUNT + inside_the_second)]).await;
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
        let node = Node::holding(&run, vec![Turn::Cut(cut)]).await;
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
        let node = Node::holding(std::slice::from_ref(&whole), turns).await;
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
    let node = Node::holding(std::slice::from_ref(&whole), turns).await;
    assert_eq!(node.client.blob(id).await.unwrap(), None);
    let turns = vec![Turn::Cut(1000), Turn::Refuses];
    let node = Node::holding(&[whole], turns).await;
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
    let node = Node::holding(&[whole], turns).await;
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
    let node = Node::holding(&[whole], turns).await;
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
    let node = Node::holding(&run, vec![Turn::Cut(600)]).await;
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
    let node = Node::holding(&[], Vec::new()).await;
    let mut answers = Box::pin(node.client.blob_stream(Vec::new()).await.unwrap());
    assert!(answers.next().await.is_none());
    assert_eq!(node.asked(), Vec::new());
}
