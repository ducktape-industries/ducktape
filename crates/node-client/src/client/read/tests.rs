use std::collections::HashMap;
use std::sync::Arc;

use super::*;
use tokio::io::AsyncReadExt as _;

async fn serving(framed: Vec<Vec<u8>>) -> String {
    let held: HashMap<BlobId, Vec<u8>> = framed
        .into_iter()
        .map(|framed| (blob::id_of(abi::HashKind::Sha256, &framed).unwrap(), framed))
        .collect();
    let held = Arc::new(held);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(answer_by_ids(stream, held.clone()));
        }
    });
    base
}

async fn answer_by_ids(mut stream: tokio::net::TcpStream, held: Arc<HashMap<BlobId, Vec<u8>>>) {
    let mut read = Vec::new();
    let mut chunk = [0; 1024];
    let head_end = loop {
        if let Some(at) = read.windows(4).position(|end| end == b"\r\n\r\n") {
            break at + 4;
        }
        let n = stream.read(&mut chunk).await.unwrap();
        read.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&read[..head_end]).to_ascii_lowercase();
    let length: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map(|length| length.trim().parse().unwrap())
        .unwrap();
    while read.len() < head_end + length {
        let n = stream.read(&mut chunk).await.unwrap();
        read.extend_from_slice(&chunk[..n]);
    }
    let ids: Vec<BlobId> = abi::decode(&read[head_end..head_end + length]).unwrap();
    let answers: Vec<Option<&[u8]>> = ids
        .iter()
        .map(|id| held.get(id).map(Vec::as_slice))
        .collect();
    let body = wire(&answers);
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&body).await.unwrap();
}

async fn answering(body: Vec<u8>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut read = Vec::new();
        while !read.windows(4).any(|end| end == b"\r\n\r\n") {
            let mut chunk = [0; 1024];
            let n = stream.read(&mut chunk).await.unwrap();
            read.extend_from_slice(&chunk[..n]);
        }
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&body).await.unwrap();
    });
    base
}

fn wire(answers: &[Option<&[u8]>]) -> Vec<u8> {
    let mut wire = (answers.len() as u32).to_le_bytes().to_vec();
    for answer in answers {
        match answer {
            Some(framed) => {
                wire.push(1);
                wire.extend_from_slice(&(framed.len() as u32).to_le_bytes());
                wire.extend_from_slice(framed);
            }
            None => wire.push(0),
        }
    }
    wire
}

fn laid(bodies: &[&[u8]]) -> (Vec<Vec<u8>>, Vec<Leaf>) {
    let framed: Vec<Vec<u8>> = bodies
        .iter()
        .map(|body| blob::frame("chunk", body).unwrap())
        .collect();
    let mut offset = 0;
    let leaves = framed
        .iter()
        .zip(bodies)
        .map(|(framed, body)| {
            let leaf = Leaf {
                id: blob::id_of(abi::HashKind::Sha256, framed).unwrap(),
                offset,
                len: body.len() as u64,
            };
            offset += leaf.len;
            leaf
        })
        .collect();
    (framed, leaves)
}

const ONE: NonZeroUsize = NonZeroUsize::MIN;

#[tokio::test]
async fn every_leaf_the_node_answers_lands_at_its_offset() {
    let bodies: [&[u8]; 3] = [b"the first leaf ", b"the second ", b"and the last"];
    let (framed, leaves) = laid(&bodies);
    let base = answering(wire(&[
        Some(&framed[0]),
        Some(&framed[1]),
        Some(&framed[2]),
    ]))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("read");
    Client::new(base)
        .read_leaves(leaves, to.clone(), ONE)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), bodies.concat());
}

#[tokio::test]
async fn a_read_ends_naming_every_leaf_the_node_lacks() {
    let bodies: [&[u8]; 3] = [b"held", b"lacking", b"lacking too"];
    let (framed, leaves) = laid(&bodies);
    let base = answering(wire(&[Some(&framed[0]), None, None])).await;
    let dir = tempfile::tempdir().unwrap();
    let read = Client::new(base)
        .read_leaves(leaves.clone(), dir.path().join("read"), ONE)
        .await;
    let Err(Error::Missing(missing)) = read else {
        panic!("a read with lacking leaves names them: {read:?}");
    };
    assert_eq!(missing, vec![leaves[1].id, leaves[2].id]);
}

#[tokio::test]
async fn bytes_that_are_not_the_leaf_end_the_read() {
    let bodies: [&[u8]; 1] = [b"what the leaf names"];
    let (_, leaves) = laid(&bodies);
    let other = blob::frame("chunk", b"other bytes").unwrap();
    let base = answering(wire(&[Some(&other)])).await;
    let dir = tempfile::tempdir().unwrap();
    let read = Client::new(base)
        .read_leaves(leaves.clone(), dir.path().join("read"), ONE)
        .await;
    assert!(
        matches!(read, Err(Error::Misnamed(id)) if id == leaves[0].id),
        "{read:?}"
    );
}

#[test]
fn a_leaf_laid_at_another_length_than_its_body_is_refused() {
    let bodies: [&[u8]; 1] = [b"five!"];
    let (framed, leaves) = laid(&bodies);
    let longer = Leaf {
        len: 6,
        ..leaves[0]
    };
    assert_eq!(leaf_body(&leaves[0], &framed[0]).unwrap(), b"five!");
    assert!(matches!(
        leaf_body(&longer, &framed[0]),
        Err(Error::Misnamed(_))
    ));
}

#[test]
fn the_leaves_are_cut_into_one_contiguous_range_a_stream() {
    let (_, leaves) = laid(&[b"a", b"b", b"c", b"d", b"e"]);
    let cut = |streams: usize| -> Vec<usize> {
        ranges(&leaves, NonZeroUsize::new(streams).unwrap())
            .map(<[Leaf]>::len)
            .collect()
    };
    assert_eq!(cut(1), vec![5]);
    assert_eq!(cut(2), vec![3, 2]);
    assert_eq!(cut(5), vec![1, 1, 1, 1, 1]);
    assert_eq!(cut(8), vec![1, 1, 1, 1, 1]);
    assert_eq!(ranges(&[], ONE).count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn several_streams_each_land_their_range_and_together_name_every_lacking_leaf() {
    let bodies: Vec<Vec<u8>> = (0..7u8).map(|n| vec![n; 3 + n as usize]).collect();
    let borrowed: Vec<&[u8]> = bodies.iter().map(Vec::as_slice).collect();
    let (framed, leaves) = laid(&borrowed);
    let lacking = [1, 5];
    let held = framed
        .iter()
        .enumerate()
        .filter(|(index, _)| !lacking.contains(index))
        .map(|(_, framed)| framed.clone())
        .collect();
    let base = serving(held).await;
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("read");
    let read = Client::new(base.clone())
        .read_leaves(leaves.clone(), to.clone(), NonZeroUsize::new(3).unwrap())
        .await;
    let Err(Error::Missing(missing)) = read else {
        panic!("a read with lacking leaves names them: {read:?}");
    };
    assert_eq!(missing, vec![leaves[1].id, leaves[5].id]);
    let written = std::fs::read(&to).unwrap();
    for (index, leaf) in leaves.iter().enumerate() {
        let range = leaf.offset as usize..(leaf.offset + leaf.len) as usize;
        let expected = match lacking.contains(&index) {
            true => vec![0; leaf.len as usize],
            false => bodies[index].clone(),
        };
        assert_eq!(written[range], expected[..], "leaf {index}");
    }
    let whole = serving(framed).await;
    Client::new(whole)
        .read_leaves(leaves, to.clone(), NonZeroUsize::new(3).unwrap())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), bodies.concat());
}

#[tokio::test]
async fn a_blob_body_is_read_only_as_the_blob_its_id_names() {
    let framed = blob::frame("file", b"an object").unwrap();
    let id = blob::id_of(abi::HashKind::Sha256, &framed).unwrap();
    let named = named_body(id, &framed).unwrap();
    assert_eq!(named, b"an object");
    let other = blob::frame("file", b"another").unwrap();
    assert!(matches!(named_body(id, &other), Err(Error::Misnamed(misnamed)) if misnamed == id));
}
