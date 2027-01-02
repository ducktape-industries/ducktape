use std::collections::HashMap;
use std::sync::Arc;

use super::*;
use axum::Router;
use axum::routing::post;

use crate::sim;
use crate::wire::route;

fn serving(framed: Vec<Vec<u8>>) -> Client {
    let held: HashMap<BlobId, Vec<u8>> = framed
        .into_iter()
        .map(|framed| (blob::id_of(abi::HashKind::Sha256, &framed).unwrap(), framed))
        .collect();
    let held = Arc::new(held);
    let by_ids = move |body: bytes::Bytes| async move {
        let ids: Vec<BlobId> = abi::decode(&body).unwrap();
        let answers: Vec<Option<&[u8]>> = ids
            .iter()
            .map(|id| held.get(id).map(Vec::as_slice))
            .collect();
        wire(&answers)
    };
    sim::client(Router::new().route(route::BLOBS, post(by_ids)))
}

fn answering(body: Vec<u8>) -> Client {
    sim::client(Router::new().route(route::BLOBS, post(move || async move { body })))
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
    let node = answering(wire(&[
        Some(&framed[0]),
        Some(&framed[1]),
        Some(&framed[2]),
    ]));
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("read");
    node.read_leaves(leaves, to.clone(), ONE).await.unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), bodies.concat());
}

#[tokio::test]
async fn a_read_ends_naming_every_leaf_the_node_lacks() {
    let bodies: [&[u8]; 3] = [b"held", b"lacking", b"lacking too"];
    let (framed, leaves) = laid(&bodies);
    let node = answering(wire(&[Some(&framed[0]), None, None]));
    let dir = tempfile::tempdir().unwrap();
    let read = node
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
    let node = answering(wire(&[Some(&other)]));
    let dir = tempfile::tempdir().unwrap();
    let read = node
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
fn the_leaves_are_cut_into_runs_of_a_piece_as_they_follow_each_other() {
    let leaf = |len| Leaf {
        id: BlobId::Sha256([0; 32]),
        offset: 0,
        len,
    };
    let cut = |lens: &[u64]| -> Vec<usize> {
        let leaves: Vec<Leaf> = lens.iter().copied().map(leaf).collect();
        runs(&leaves).into_iter().map(<[Leaf]>::len).collect()
    };
    let half = PIECE / 2;
    assert_eq!(cut(&[half, half, half, half, 7]), vec![2, 2, 1]);
    assert_eq!(cut(&[1, 2, 3]), vec![3]);
    assert_eq!(cut(&[PIECE + 1, 1]), vec![1, 1]);
    assert_eq!(cut(&[]), Vec::<usize>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn several_streams_each_land_their_runs_and_together_name_every_lacking_leaf() {
    let len = |n: u8| (PIECE / 2) as usize + usize::from(n);
    let bodies: Vec<Vec<u8>> = (0..7u8).map(|n| vec![n; len(n)]).collect();
    let borrowed: Vec<&[u8]> = bodies.iter().map(Vec::as_slice).collect();
    let (framed, leaves) = laid(&borrowed);
    let lacking = [1, 5];
    let held = framed
        .iter()
        .enumerate()
        .filter(|(index, _)| !lacking.contains(index))
        .map(|(_, framed)| framed.clone())
        .collect();
    let node = serving(held);
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("read");
    let read = node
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
        assert!(written[range] == expected[..], "leaf {index}");
    }
    let whole = serving(framed);
    whole
        .read_leaves(leaves, to.clone(), NonZeroUsize::new(3).unwrap())
        .await
        .unwrap();
    assert!(std::fs::read(&to).unwrap() == bodies.concat());
}

#[tokio::test]
async fn a_run_whose_answer_never_ends_is_read_by_a_stream_that_came_free() {
    let bodies: Vec<Vec<u8>> = (0..3u8).map(|n| vec![n; PIECE as usize]).collect();
    let borrowed: Vec<&[u8]> = bodies.iter().map(Vec::as_slice).collect();
    let (framed, leaves) = laid(&borrowed);
    let crawling = leaves[0].id;
    let crawls = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let answering = move |body: bytes::Bytes| async move {
        let ids: Vec<BlobId> = abi::decode(&body).unwrap();
        if ids == [crawling] && crawls.swap(false, std::sync::atomic::Ordering::Relaxed) {
            std::future::pending::<()>().await;
        }
        let at = leaves.iter().position(|leaf| ids == [leaf.id]).unwrap();
        wire(&[Some(&framed[at])])
    };
    let (_, leaves) = laid(&borrowed);
    let node = sim::client(Router::new().route(route::BLOBS, post(answering)));
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("read");
    let streams = NonZeroUsize::new(2).unwrap();
    node.read_leaves(leaves, to.clone(), streams).await.unwrap();
    assert!(std::fs::read(&to).unwrap() == bodies.concat());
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
