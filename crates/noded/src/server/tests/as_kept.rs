use super::*;

fn store() -> (tempfile::TempDir, blob::Blobs) {
    let dir = tempfile::tempdir().unwrap();
    let store = blob::Blobs::open(dir.path()).unwrap();
    (dir, store)
}

fn named_as(body: &[u8]) -> (BlobId, Vec<u8>) {
    let framed = blob::frame("part", body).unwrap();
    let id = blob::id_of(abi::HashKind::Sha256, &framed).unwrap();
    (id, framed)
}

fn kept(store: &blob::Blobs, body: &[u8]) -> BlobId {
    let (id, framed) = named_as(body);
    store.write(&id, &framed).unwrap();
    id
}

fn archive(len: usize) -> Vec<u8> {
    let mut word = 0x9e37_79b9_7f4a_7c15_u64;
    let words = std::iter::repeat_with(|| {
        word ^= word << 13;
        word ^= word >> 7;
        word ^= word << 17;
        word
    });
    words.flat_map(u64::to_le_bytes).take(len).collect()
}

fn text(len: usize) -> Vec<u8> {
    let lines = (0..).flat_map(|n: u32| format!("line {n} of a page\n").into_bytes());
    lines.take(len).collect()
}

#[test]
fn an_archive_leaves_as_it_is_kept_in_a_segment_or_in_a_file_of_its_own() {
    let (_dir, store) = store();
    for len in [300_000, 17 << 20] {
        let archive = kept(&store, &archive(len));
        assert!(stay_as_kept(&store, &[archive]).unwrap(), "{len}");
    }
    let page = kept(&store, &text(300_000));
    assert!(!stay_as_kept(&store, &[page]).unwrap());
}

#[test]
fn an_answer_of_both_is_told_by_what_most_of_its_bytes_do() {
    let (_dir, store) = store();
    let archive = kept(&store, &archive(300_000));
    let note = kept(&store, &text(1_000));
    let page = kept(&store, &text(300_000));
    assert!(stay_as_kept(&store, &[archive, note]).unwrap());
    assert!(!stay_as_kept(&store, &[archive, page]).unwrap());
}

#[test]
fn small_bodies_and_one_that_is_not_here_tell_nothing_so_their_answer_is_coded() {
    let (_dir, store) = store();
    let small: Vec<BlobId> = archive(100_000)
        .chunks(1_000)
        .map(|body| kept(&store, body))
        .collect();
    assert!(!stay_as_kept(&store, &small).unwrap());
    let archive = kept(&store, &archive(300_000));
    let (elsewhere, _) = named_as(b"held by another node");
    assert!(!stay_as_kept(&store, &[archive, elsewhere]).unwrap());
    assert!(!stay_as_kept(&store, &[]).unwrap());
}
