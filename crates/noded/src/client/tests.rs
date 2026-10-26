use super::*;

fn ranges(lengths: &[u64], bytes: Vec<u8>) -> impl Stream<Item = Result<Option<Vec<u8>>>> {
    let body: Body = Box::pin(futures::stream::iter(
        bytes
            .into_iter()
            .map(|byte| Ok(bytes::Bytes::from(vec![byte]))),
    ));
    let answer = Answer {
        layout: Layout::Ranges(lengths.iter().copied().collect()),
        ..Answer::default()
    };
    futures::stream::unfold(Some(Reading { body, answer }), next_blob)
}

#[tokio::test]
async fn ranges_decode_split_bytes_missing_and_empty_records_in_order() {
    let mut wire = 3u32.to_le_bytes().to_vec();
    wire.extend_from_slice(&[1, b'a', b'b', b'c', 0, 1]);
    let read: Vec<_> = ranges(&[3, 5, 0], wire).try_collect().await.unwrap();
    assert_eq!(read, vec![Some(b"abc".to_vec()), None, Some(Vec::new())]);
}

#[tokio::test]
async fn a_cut_retains_completed_records_and_reports_the_unfinished_range() {
    let mut wire = 2u32.to_le_bytes().to_vec();
    wire.extend_from_slice(&[1, b'a', 1, b'b']);
    let read = ranges(&[1, 2], wire);
    futures::pin_mut!(read);
    assert_eq!(read.next().await.unwrap().unwrap(), Some(b"a".to_vec()));
    assert!(matches!(read.next().await, Some(Err(Error::Short))));
    assert!(read.next().await.is_none());
}

#[tokio::test]
async fn a_range_answer_refuses_a_different_count_or_an_unknown_tag() {
    assert!(
        ranges(&[0], 0u32.to_le_bytes().to_vec())
            .try_collect::<Vec<_>>()
            .await
            .is_err()
    );
    let mut wire = 1u32.to_le_bytes().to_vec();
    wire.push(2);
    assert!(ranges(&[0], wire).try_collect::<Vec<_>>().await.is_err());
}
