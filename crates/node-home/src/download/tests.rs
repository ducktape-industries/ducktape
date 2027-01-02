use std::sync::Mutex;

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse as _, Response};
use node_client::sim;

use super::*;

/// A file a server holds under one name until another is put in its place, and how it answers for it.
struct Served {
    bytes: Vec<u8>,
    tag: &'static str,
    in_parts: bool,
    asked: Vec<(String, Option<String>)>,
}

type At = Arc<Mutex<Served>>;

fn file(len: u64) -> Vec<u8> {
    (0..len).map(|at| (at * 31 % 251) as u8).collect()
}

fn serving(bytes: Vec<u8>, in_parts: bool) -> (At, Arc<dyn Way>) {
    let served = Served {
        bytes,
        tag: "\"first\"",
        in_parts,
        asked: Vec::new(),
    };
    let at = At::new(Mutex::new(served));
    let here = at.clone();
    let answering =
        move |headers: HeaderMap| async move { answer(&mut here.lock().unwrap(), &headers) };
    let way = sim::way(Router::new().fallback(answering));
    (at, way)
}

fn answer(served: &mut Served, headers: &HeaderMap) -> Response {
    let said = |name| Some(headers.get(name)?.to_str().unwrap().to_owned());
    let (range, tag) = (said(RANGE).unwrap(), said(IF_RANGE));
    let is_this_file = tag.as_deref().is_none_or(|tag| tag == served.tag);
    served.asked.push((range.clone(), tag));
    if !(served.in_parts && is_this_file) {
        return served.bytes.clone().into_response();
    }
    let (start, last) = range
        .strip_prefix("bytes=")
        .unwrap()
        .split_once('-')
        .unwrap();
    let of = served.bytes.len();
    let start: usize = start.parse().unwrap();
    let end = of.min(last.parse::<usize>().unwrap() + 1);
    if start >= of {
        return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    }
    let range = format!("bytes {start}-{}/{of}", end - 1);
    let head = [(CONTENT_RANGE, range), (ETAG, served.tag.to_owned())];
    let part = served.bytes[start..end].to_vec();
    (StatusCode::PARTIAL_CONTENT, head, part).into_response()
}

async fn rest(mut download: Download) -> Result<Vec<u8>, Undelivered> {
    let mut read = Vec::new();
    while let Some(next) = download.next(|_| {}).await? {
        read.extend_from_slice(&next);
    }
    Ok(read)
}

#[tokio::test]
async fn a_file_comes_in_pieces_each_out_of_the_file_the_first_was() {
    let bytes = file(5 * PIECE + 3);
    let (at, way) = serving(bytes.clone(), true);
    let download = Download::open(way, "http://files/one", 1).await.unwrap();
    assert_eq!((download.from, download.of), (1, Some(5 * PIECE + 3)));
    assert!(rest(download).await.unwrap() == bytes[1..]);
    let asked = &at.lock().unwrap().asked;
    assert_eq!(asked[0], (format!("bytes=1-{PIECE}"), None));
    let of_the_first = |(_, tag): &(String, Option<String>)| tag.as_deref() == Some("\"first\"");
    assert!(
        asked.len() >= 6 && asked[1..].iter().all(of_the_first),
        "{asked:?}"
    );
}

#[tokio::test]
async fn a_server_that_answers_for_no_part_sends_the_whole_file_once() {
    let bytes = file(3 * PIECE);
    let (at, way) = serving(bytes.clone(), false);
    let download = Download::open(way, "http://files/one", 9).await.unwrap();
    assert_eq!(download.from, 0);
    assert!(rest(download).await.unwrap() == bytes);
    assert_eq!(at.lock().unwrap().asked.len(), 1);
}

#[tokio::test]
async fn a_file_put_in_the_place_of_the_one_being_read_ends_the_read() {
    let (at, way) = serving(file(20 * PIECE), true);
    let mut download = Download::open(way, "http://files/one", 0).await.unwrap();
    assert!(download.next(|_| {}).await.unwrap().is_some());
    at.lock().unwrap().tag = "\"second\"";
    let ended = rest(download).await;
    assert!(matches!(ended, Err(Undelivered::OtherBytes)), "{ended:?}");
}

#[tokio::test]
async fn a_read_from_past_the_last_byte_is_refused_as_the_server_says() {
    let (_, way) = serving(file(10), true);
    let refused = Download::open(way, "http://files/one", 10).await;
    let refused = refused.err().map(|why| why.to_string());
    assert_eq!(
        refused.as_deref(),
        Some("refused: 416 Range Not Satisfiable")
    );
}
