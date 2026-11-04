use tokio::io::AsyncReadExt as _;

use super::{Call, MOST_CHUNK, body, end, send};

#[test]
fn each_call_reads_back_from_its_meta_and_nothing_else_does() {
    for call in [Call::Submit, Call::Put, Call::PutPart] {
        assert_eq!(Call::of(call.meta()), Some(call));
    }
    assert_eq!(Call::of(b""), None);
    assert_eq!(Call::of(b"ducktape/other"), None);
}

#[tokio::test]
async fn a_body_arrives_whole_across_chunks_and_stops_at_its_end() {
    let sent: Vec<u8> = (0..MOST_CHUNK * 2 + 7).map(|at| at as u8).collect();
    let mut wire = Vec::new();
    send(&mut wire, &sent).await.unwrap();
    send(&mut wire, b"tail").await.unwrap();
    end(&mut wire).await.unwrap();
    wire.extend_from_slice(b"after");
    let mut read = Vec::new();
    body(std::io::Cursor::new(wire))
        .read_to_end(&mut read)
        .await
        .unwrap();
    assert_eq!(read, [sent.as_slice(), b"tail"].concat());
}

#[tokio::test]
async fn a_chunk_past_the_bound_is_refused() {
    let mut wire = (MOST_CHUNK as u32 + 1).to_le_bytes().to_vec();
    wire.extend(vec![0; 8]);
    let mut read = Vec::new();
    let refused = body(std::io::Cursor::new(wire))
        .read_to_end(&mut read)
        .await;
    assert_eq!(refused.unwrap_err().kind(), std::io::ErrorKind::InvalidData);
}
