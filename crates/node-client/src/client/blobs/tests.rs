use super::*;

async fn bytewise(asked: usize, bytes: Vec<u8>) -> Result<Answer> {
    let bytes = bytes
        .into_iter()
        .map(|byte| Ok(bytes::Bytes::from(vec![byte])));
    Answer::counted(Box::pin(futures::stream::iter(bytes)), asked).await
}

async fn every_record(answer: &mut Answer, of: &[Wanted]) -> Result<Vec<Served>> {
    let mut read = Vec::new();
    for wanted in of {
        match answer.record(*wanted).await? {
            Record::Read(served) => read.push(served),
            Record::Cut(cut) => return Err(cut),
        }
    }
    Ok(read)
}

const ID: BlobId = BlobId::Sha256([7; 32]);

fn ranges(lengths: &[u64]) -> Vec<Wanted> {
    lengths
        .iter()
        .map(|&len| Wanted::Range {
            id: ID,
            offset: 0,
            len,
        })
        .collect()
}

#[tokio::test]
async fn ranges_decode_split_bytes_missing_and_empty_records_in_order() {
    let mut wire = 3u32.to_le_bytes().to_vec();
    wire.extend_from_slice(&[1, b'a', b'b', b'c', 0, 1]);
    let mut answer = bytewise(3, wire).await.unwrap();
    let read = every_record(&mut answer, &ranges(&[3, 5, 0])).await;
    let served = vec![
        Served::Held(b"abc".to_vec()),
        Served::Absent,
        Served::Held(Vec::new()),
    ];
    assert_eq!(read.unwrap(), served);
    assert_eq!(answer.landed(), 3);
}

#[tokio::test]
async fn a_failed_record_carries_its_refusal_and_the_answer_goes_on_past_it() {
    let failed = Served::Failed(Refusal::new(reason::NOT_FOUND, "not held here"));
    let records = vec![
        Served::Held(b"blob 1\0a".to_vec()),
        failed.clone(),
        Served::Absent,
        Served::Held(Vec::new()),
    ];
    let mut answer = bytewise(4, abi::encode(&records)).await.unwrap();
    let read = every_record(&mut answer, &[Wanted::Whole(ID); 4]).await;
    assert_eq!(read.unwrap(), records);
    let mut wire = 2u32.to_le_bytes().to_vec();
    wire.extend(abi::encode(&failed));
    wire.extend_from_slice(&[1, b'x']);
    let mut answer = bytewise(2, wire).await.unwrap();
    let read = every_record(&mut answer, &ranges(&[0, 1])).await;
    assert_eq!(read.unwrap(), vec![failed, Served::Held(b"x".to_vec())]);
}

#[tokio::test]
async fn an_answer_that_counts_other_blobs_than_asked_or_opens_a_record_oddly_is_refused() {
    let none = 0u32.to_le_bytes().to_vec();
    assert!(matches!(bytewise(1, none).await, Err(Error::Decode(_))));
    let mut wire = 1u32.to_le_bytes().to_vec();
    wire.push(3);
    for wanted in [Wanted::Whole(ID), ranges(&[0])[0]] {
        let mut answer = bytewise(1, wire.clone()).await.unwrap();
        let read = every_record(&mut answer, &[wanted]).await;
        assert!(matches!(read, Err(Error::Decode(_))), "{read:?}");
    }
}

#[test]
fn what_is_left_of_a_blob_is_a_range_of_its_body_once_its_header_is_held() {
    let framed = blob::frame("output", b"0123456789").unwrap();
    let header = framed.len() - 10;
    let whole = Wanted::Whole(ID);
    assert_eq!(whole.past(&[]), whole);
    assert_eq!(whole.past(&framed[..header - 1]), whole);
    let rest = |offset, len| Wanted::Range {
        id: ID,
        offset,
        len,
    };
    assert_eq!(whole.past(&framed[..header]), rest(0, 10));
    assert_eq!(whole.past(&framed[..header + 4]), rest(4, 6));
    assert_eq!(rest(20, 9).past(b"0123"), rest(24, 5));
}
