use super::*;

use std::sync::atomic::AtomicUsize;

use futures::TryStreamExt as _;
use node_client::wire::Served;

use crate::turns::tests::stranger;

#[tokio::test]
async fn tiny_pieces_share_a_compression_job_and_keep_the_tail() {
    let input_size = zstd::zstd_safe::CCtx::in_size();
    let pieces =
        futures::stream::iter((0..=input_size).map(|_| Ok(vec![Bytes::from_static(&[0])])));
    let mut batches = compression_batches(pieces).boxed();
    let first = batches.next().await.unwrap().unwrap();
    assert_eq!(first.len(), input_size);
    let tail = batches.next().await.unwrap().unwrap();
    assert_eq!(tail, vec![Bytes::from_static(&[0])]);
    assert!(batches.next().await.is_none());
}

#[tokio::test]
async fn a_batch_keeps_large_pieces_whole_and_stops_reading_at_the_input_goal() {
    let header = Bytes::from_static(&[1]);
    let body = Bytes::from(vec![7; zstd::zstd_safe::CCtx::in_size()]);
    let tail = Bytes::from_static(&[0]);
    let pieces = vec![vec![header.clone(), body.clone()], vec![tail.clone()]];
    let read = Arc::new(AtomicUsize::new(0));
    let observed = read.clone();
    let pieces = futures::stream::iter(pieces.into_iter().map(Ok)).inspect(move |_| {
        observed.fetch_add(1, Ordering::SeqCst);
    });
    let mut batches = compression_batches(pieces).boxed();
    assert_eq!(batches.next().await.unwrap().unwrap(), vec![header, body]);
    assert_eq!(read.load(Ordering::SeqCst), 1);
    assert_eq!(batches.next().await.unwrap().unwrap(), vec![tail]);
    assert!(batches.next().await.is_none());
}

#[tokio::test]
async fn compression_reads_only_when_polled_and_keeps_one_batch_ahead() {
    let input_size = zstd::zstd_safe::CCtx::in_size();
    let pieces = vec![
        vec![Bytes::from(vec![1; input_size])],
        vec![Bytes::from(vec![2; input_size])],
        vec![Bytes::from(vec![3; input_size])],
    ];
    let read = Arc::new(AtomicUsize::new(0));
    let observed = read.clone();
    let pieces = futures::stream::iter(pieces.into_iter().map(Ok)).inspect(move |_| {
        observed.fetch_add(1, Ordering::SeqCst);
    });
    let mut answer = compressed(pieces, Compressor::new().unwrap(), stranger()).boxed();
    assert_eq!(read.load(Ordering::SeqCst), 0);
    answer.next().await.unwrap().unwrap();
    assert_eq!(read.load(Ordering::SeqCst), 2);
    drop(answer);
    assert_eq!(read.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn blob_records_decode_in_order_across_batches_with_missing_failed_and_repeated_blobs() {
    let big = blob::frame(
        "part",
        &vec![7; zstd::zstd_safe::CCtx::in_size() + zstd::zstd_safe::CCtx::out_size()],
    )
    .unwrap();
    let records = vec![
        Served::Absent,
        Served::Held(blob::frame("part", b"").unwrap()),
        Served::Held(big.clone()),
        Served::Failed(Refusal::new(reason::NOT_FOUND, "not held here")),
        Served::Held(big),
        Served::Absent,
    ];
    let count = Bytes::copy_from_slice(&(records.len() as u32).to_le_bytes());
    let mut pieces = vec![vec![count]];
    pieces.extend(records.iter().cloned().map(encoded));
    let plain = plain_bytes(&pieces);
    assert_eq!(abi::decode::<Vec<Served>>(&plain).unwrap(), records);
    let packed = packed(pieces).await;
    assert_eq!(zstd::decode_all(packed.as_slice()).unwrap(), plain);
}

#[test]
fn a_run_reads_many_small_blobs_and_ends_at_a_full_job_a_long_run_or_a_body_not_here() {
    let ids: Vec<BlobId> = (0..100u8)
        .map(|n| blob::id_of(abi::HashKind::Sha256, &[n]).unwrap())
        .collect();
    let of = |size: usize| move |_: &BlobId| Ok(Some(Read::Bytes(vec![7; size])));
    let full = zstd::zstd_safe::CCtx::in_size();
    assert_eq!(run_of(&ids, of(1)).len(), 64);
    assert_eq!(run_of(&ids[..5], of(1)).len(), 5);
    assert_eq!(run_of(&ids, of(full)).len(), 1);
    assert_eq!(run_of(&ids, of(full.div_ceil(3))).len(), 3);
    assert_eq!(run_of(&ids, |_| Ok(Some(Read::Unnamed))).len(), 64);
    let elsewhere = ids[2];
    let run = run_of(&ids, |id| {
        let here = *id != elsewhere;
        Ok(here.then(|| Read::Bytes(vec![7])))
    });
    assert_eq!(run.len(), 2);
    assert!(run_of(&ids[2..], |_| Ok(None)).is_empty());
    let broken = run_of(&ids[..2], |_| {
        Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe).into())
    });
    assert!(broken.len() == 2 && broken.iter().all(Result::is_err));
}

#[tokio::test]
async fn an_empty_stream_and_an_empty_blob_answer_both_finish() {
    let count = Bytes::copy_from_slice(&0u32.to_le_bytes());
    for pieces in [Vec::new(), vec![vec![count]]] {
        let plain = plain_bytes(&pieces);
        let packed = packed(pieces).await;
        assert!(!packed.is_empty());
        assert_eq!(zstd::decode_all(packed.as_slice()).unwrap(), plain);
    }
}

#[test]
fn a_blob_the_node_cannot_serve_is_a_failed_record_and_only_an_unnamed_one_is_absent() {
    let id = blob::id_of(abi::HashKind::Sha256, b"held elsewhere").unwrap();
    assert_eq!(outcome(id, Ok(Read::Unnamed)).unwrap(), Served::Absent);
    assert_eq!(
        outcome(id, Ok(Read::Bytes(b"framed".to_vec()))).unwrap(),
        Served::Held(b"framed".to_vec())
    );
    assert_eq!(
        outcome(id, Ok(Read::Fetching)).unwrap(),
        Served::Failed(unheld(id))
    );
    let broken = std::io::Error::from(std::io::ErrorKind::BrokenPipe);
    let Served::Failed(refusal) = outcome(id, Err(broken.into())).unwrap() else {
        panic!("a blob the node could not read is a failed record");
    };
    assert_eq!(refusal.reason, reason::CORRUPT);
    let outside = std::io::Error::new(std::io::ErrorKind::InvalidInput, "beyond its body");
    let Served::Failed(refusal) = outcome(id, Err(outside.into())).unwrap() else {
        panic!("a range outside its blob is a failed record");
    };
    assert_eq!(refusal.reason, reason::INVALID_INPUT);
}

#[tokio::test]
async fn a_blob_the_node_has_no_room_to_read_ends_the_answer_and_is_never_said_to_be_missing() {
    let id = blob::id_of(abi::HashKind::Sha256, b"asked in a flood").unwrap();
    let full = || crate::Error::Full;
    assert!(matches!(outcome(id, Err(full())), Err(crate::Error::Full)));
    let count = vec![Bytes::copy_from_slice(&2u32.to_le_bytes())];
    let pieces = futures::stream::iter([Ok(count), Err(full()), Ok(Vec::new())]);
    let answer = compressed(pieces, Compressor::new().unwrap(), stranger());
    let read: Vec<_> = answer.collect().await;
    assert!(matches!(read.last(), Some(Err(crate::Error::Full))));
}

#[test]
fn only_a_reader_that_asks_for_outcomes_reads_a_failed_record_and_any_other_reads_it_absent() {
    let failed = Served::Failed(Refusal::new(reason::NOT_FOUND, "not held here"));
    let mut asking = axum::http::HeaderMap::new();
    asking.insert(
        node_client::wire::OUTCOMES_HEADER,
        axum::http::HeaderValue::from_static("1"),
    );
    let stated = Records::asked(&asking);
    let options = Records::asked(&axum::http::HeaderMap::new());
    assert_eq!(stated.of(failed.clone()), failed);
    assert_eq!(options.of(failed.clone()), Served::Absent);
    for served in [Served::Absent, Served::Held(b"framed".to_vec())] {
        assert_eq!(stated.of(served.clone()), served);
        assert_eq!(options.of(served.clone()), served);
    }
    let record = encoded(options.of(failed));
    let old: Option<Vec<u8>> = abi::decode(&record[0]).unwrap();
    assert_eq!(old, None);
}

#[test]
fn a_range_record_carries_its_bytes_bare_and_a_failure_as_its_refusal() {
    let failed = Served::Failed(Refusal::new(reason::INVALID_INPUT, "beyond its body"));
    let mut wire = Vec::new();
    for served in [
        Served::Held(b"abc".to_vec()),
        Served::Absent,
        failed.clone(),
    ] {
        for part in ranged(served) {
            wire.extend_from_slice(&part);
        }
    }
    assert_eq!(
        Served::ranged(&wire, 3).unwrap(),
        Some((Served::Held(b"abc".to_vec()), 4))
    );
    assert_eq!(
        Served::ranged(&wire[4..], 0).unwrap(),
        Some((Served::Absent, 1))
    );
    assert_eq!(
        Served::ranged(&wire[5..], 0).unwrap(),
        Some((failed, wire.len() - 5))
    );
}

#[tokio::test]
async fn code_that_repeats_megabytes_back_is_packed_once() {
    let mut state = 1u64;
    let shared: Vec<u8> = std::iter::repeat_with(|| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as u8
    })
    .take(5 << 20)
    .collect();
    let plain = [shared.clone(), shared.clone()].concat();
    let pieces = || vec![vec![Bytes::from(shared.clone())]; 2];
    let compressor = Compressor::of_code(plain.len() as u64).unwrap();
    let packed_code = packed_by(compressor, pieces()).await;
    assert!(packed_code.len() < shared.len() + shared.len() / 50);
    assert!(packed(pieces()).await.len() > plain.len() * 9 / 10);
    assert!(zstd::decode_all(packed_code.as_slice()).unwrap() == plain);
}

#[tokio::test]
async fn whoever_reads_a_few_kilobytes_of_code_holds_no_more_than_that_to_unpack_them() {
    use std::io::Read as _;
    let manifest = b"a view's manifest\n".repeat(200);
    let asked = manifest.len() as u64;
    let pieces = vec![vec![Bytes::from(manifest.clone())]];
    let packed = packed_by(Compressor::of_code(asked).unwrap(), pieces).await;
    let mut reader = zstd::Decoder::new(packed.as_slice()).unwrap();
    reader.window_log_max(12).unwrap();
    let mut plain = Vec::new();
    reader.read_to_end(&mut plain).unwrap();
    assert_eq!(plain, manifest);
    for asked in [0, u64::MAX] {
        assert!(Compressor::of_code(asked).is_ok());
    }
}

#[test]
fn one_output_scratch_survives_empty_small_and_full_input_batches() {
    let mut compressor = Compressor::new().unwrap();
    let room = compressor.room.as_ptr();
    let mut packed = Vec::new();
    let mut plain = Vec::new();
    for parts in [
        Vec::new(),
        vec![Bytes::from_static(b"head")],
        vec![Bytes::from(vec![7; zstd::zstd_safe::CCtx::in_size()])],
        vec![Bytes::from_static(b"tail")],
    ] {
        for part in &parts {
            plain.extend_from_slice(part);
        }
        let (next, out) = compressor.compress(&parts).unwrap();
        assert_eq!(next.room.as_ptr(), room);
        assert_eq!(next.room.len(), zstd::zstd_safe::CCtx::out_size());
        packed.extend_from_slice(&out);
        compressor = next;
    }
    packed.extend(compressor.finish().unwrap());
    assert_eq!(zstd::decode_all(packed.as_slice()).unwrap(), plain);
}

fn plain_bytes(pieces: &[Vec<Bytes>]) -> Vec<u8> {
    pieces
        .iter()
        .flatten()
        .flat_map(|part| part.iter().copied())
        .collect()
}

async fn packed(pieces: Vec<Vec<Bytes>>) -> Vec<u8> {
    packed_by(Compressor::new().unwrap(), pieces).await
}

async fn packed_by(compressor: Compressor, pieces: Vec<Vec<Bytes>>) -> Vec<u8> {
    let pieces = futures::stream::iter(pieces.into_iter().map(Ok));
    compressed(pieces, compressor, stranger())
        .try_collect::<Vec<_>>()
        .await
        .unwrap()
        .into_iter()
        .flatten()
        .collect()
}
