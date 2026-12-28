//! Where a pack keeps the nodes its operations complete, against the tree itself, and how its
//! operations lie in it, none of them unpacking to more than it says.
use commonware_runtime::{Runner as _, Storage as _, deterministic};
use commonware_storage::merkle::mem::Mem;

use super::*;

const LEAVES: u64 = 1000;

fn nodes() -> impl Iterator<Item = Node> {
    let size = *Position::try_from(Location::new(LEAVES)).unwrap();
    (0..size).map(|position| Node::at(Position::new(position)))
}

#[test]
fn a_pack_places_the_nodes_it_keeps_where_it_looks_for_them() {
    for stretch in [
        0..64,
        0..1000,
        5..64,
        64..128,
        100..900,
        511..513,
        512..1000,
    ] {
        let kept: Vec<Position<Family>> = nodes()
            .filter(|node| stretch.contains(&node.last) && node.height >= LOWEST_KEPT_HEIGHT)
            .map(|node| node.position)
            .collect();
        let placed: Vec<Position<Family>> = kept_places(&stretch).collect();
        assert_eq!(placed, kept, "{stretch:?}");
        for (at, position) in (0..).zip(kept) {
            let node = Node::at(position);
            let before = kept_nodes(node.last) - kept_nodes(stretch.start);
            assert_eq!(before + u64::from(node.height - LOWEST_KEPT_HEIGHT), at);
        }
    }
}

#[test]
fn a_low_node_is_hashed_from_the_operations_under_it_and_the_peaks_before_them() {
    let ops: Vec<Op> = (0..LEAVES)
        .map(|n| Op::Delete(digest(&n.to_be_bytes())))
        .collect();
    let hasher = Tree::new();
    let mut tree = Mem::new();
    let leaves = ops.iter().fold(tree.new_batch(), |batch, op| {
        batch.add(&hasher, &op.encode())
    });
    let leaves = leaves.merkleize(&tree, &hasher);
    tree.apply_batch(&leaves).unwrap();
    for from in [0, 1, 5, 33, 63] {
        let peak = |position| {
            let peaks: Vec<_> = Family::nodes_to_pin(Location::new(from)).collect();
            let node = peaks.contains(&position).then(|| tree.get_node(position));
            node.flatten()
        };
        let under = nodes().filter(|node| node.last >= from && node.height < LOWEST_KEPT_HEIGHT);
        for node in under.take(200) {
            let first = node.first.max(from);
            let under = &ops[first as usize..=node.last as usize];
            let hashed = hashed_from_ops(node, under, first, &peak).unwrap();
            assert_eq!(Some(hashed), tree.get_node(node.position));
        }
    }
}

#[test]
fn an_operation_is_read_as_it_was_packed() {
    let row = |key: &[u8], value: &[u8]| {
        abi::encode(&abi::Entry {
            key: key.to_vec(),
            value: value.to_vec(),
        })
    };
    let ops = [
        Op::Update(digest(b"key"), row(b"key", b"value")),
        Op::Update(digest(b"another"), row(b"key", b"value")),
        Op::Update(digest(b""), row(b"", &[7; 300])),
        Op::Update(digest(b"no row"), vec![9; 3]),
        Op::Update(digest(b"empty"), Vec::new()),
        Op::Delete(digest(b"key")),
        Op::Commit(Some(vec![1, 2, 3]), Location::new(40)),
        Op::Commit(None, Location::new(0)),
    ];
    let mut bytes = Vec::new();
    for op in &ops {
        pack_op(op, &mut bytes);
    }
    let with_digests: usize = ops.iter().map(|op| op.encode().len()).sum();
    let one_digest = 32;
    assert!(bytes.len() + one_digest < with_digests);
    let chunk = Chunk::of(100, bytes.clone()).unwrap();
    assert_eq!(chunk.end(), 100 + ops.len() as u64);
    for (at, op) in (100..).zip(&ops) {
        assert_eq!(&chunk.op(at).unwrap(), op);
    }
    assert!(chunk.op(chunk.end()).is_err());
    bytes.pop();
    assert!(Chunk::of(100, bytes).is_err());
}

#[test]
fn the_first_layout_of_a_head_reads_as_it_was_written() {
    let number = |n: u64| n.to_le_bytes().to_vec();
    let count = |n: u32| n.to_le_bytes().to_vec();
    let one = count(1);
    let bytes = [
        number(5),
        [one.clone(), vec![1; 32]].concat(),
        [one.clone(), vec![2; 32]].concat(),
        [one, number(3), number(7), count(9)].concat(),
    ]
    .concat();
    let head: Head = stored::decode(&bytes).unwrap();
    assert_eq!(head.start, 5);
    assert_eq!(
        (head.peaks.as_slice(), head.nodes.as_slice()),
        (&[[1; 32]][..], &[[2; 32]][..])
    );
    let placed: Vec<_> = head
        .chunks
        .iter()
        .map(|placed| (placed.ops_end, placed.bytes_end, placed.unpacked_bytes))
        .collect();
    assert_eq!(placed, [(3, 7, 9)]);
    assert_eq!(stored::encode(&head), bytes);
}

#[test]
fn a_head_holds_its_stretch_only_with_its_chunks_end_to_end() {
    let head = |start, ends: &[(u64, u64)]| Head {
        start,
        peaks: Vec::new(),
        nodes: Vec::new(),
        chunks: ends
            .iter()
            .map(|(ops_end, bytes_end)| Placed {
                ops_end: *ops_end,
                bytes_end: *bytes_end,
                unpacked_bytes: 9,
            })
            .collect(),
    };
    let stretch = 5..12;
    assert!(head(5, &[(3, 40), (7, 90)]).holds(&stretch, 90));
    let others = [
        head(4, &[(3, 40), (7, 90)]),
        head(5, &[(3, 40), (6, 90)]),
        head(5, &[(3, 40), (7, 80)]),
        head(5, &[(3, 95), (7, 90)]),
        head(5, &[(8, 40), (7, 90)]),
        head(5, &[]),
    ];
    assert!(others.iter().all(|head| !head.holds(&stretch, 90)));
}

#[test]
fn what_is_too_long_for_a_frame_lies_as_it_is_and_reads_whole_or_as_damage() {
    deterministic::Runner::default().start(|context| async move {
        let small = Op::Delete(digest(b"small"));
        let long = Op::Update(digest(b"long"), vec![7; MOST_FRAMED]);
        let ops = [small.clone(), long, small];
        let (blob, _) = context.open("packs", b"pack").await.unwrap();
        let mut packing = Packing::new(blob, 5).unwrap();
        packing.append(&ops).await.unwrap();
        packing
            .finish(&[digest(b"peak"); 100], |_| None)
            .await
            .unwrap();

        let (blob, size) = context.open("packs", b"pack").await.unwrap();
        assert!(size > MOST_FRAMED as u64, "{size}");
        let pack = Pack::open(blob, size, &(5..8)).await.unwrap();
        assert_eq!(pack.bytes(), 100 * 32 + 3 * size_of::<Placed>());
        for (at, op) in (5..).zip(&ops) {
            let chunk = pack.chunk(pack.chunk_of(at)).await.unwrap();
            assert_eq!((chunk.first, chunk.end()), (at, at + 1));
            assert!(&chunk.op(at).unwrap() == op, "{at} reads otherwise");
        }

        drop(pack);
        let (blob, _) = context.open("packs", b"pack").await.unwrap();
        let within_the_long_one = MOST_FRAMED as u64 / 2;
        let changed = blob.write_at(within_the_long_one, vec![8], WriteOptions::default());
        changed.await.unwrap();
        blob.sync().await.unwrap();
        drop(blob);
        let (blob, size) = context.open("packs", b"pack").await.unwrap();
        let pack = Pack::open(blob, size, &(5..8)).await.unwrap();
        let read = pack.chunk(pack.chunk_of(6)).await;
        assert!(matches!(read, Err(merkle::Error::DataCorrupted(_))));
    });
}

#[test]
fn a_frame_that_would_unpack_to_more_than_its_bound_is_refused() {
    let mut compressor = Compressor::new(LEVEL).unwrap();
    let most = vec![0; MOST_FRAMED];
    let frame = framed(&most, &mut compressor).unwrap();
    assert!(frame.len() < 100);
    assert!(unframed(&frame, MOST_FRAMED as u32).unwrap() == most);
    for says in [
        0,
        1,
        MOST_FRAMED as u32 - 1,
        MOST_FRAMED as u32 + 1,
        u32::MAX,
    ] {
        let refused = unframed(&frame, says);
        assert!(matches!(refused, Err(merkle::Error::DataCorrupted(_))));
    }
    let longer = compressor.compress(&vec![0; MOST_FRAMED + 1]).unwrap();
    for says in [MOST_FRAMED as u32, MOST_FRAMED as u32 + 1] {
        assert!(unframed(&longer, says).is_err(), "{says}");
    }
}
