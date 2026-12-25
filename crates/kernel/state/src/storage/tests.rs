//! What a pinned reader costs the store while blocks go on.
use super::*;

const REWRITES: u64 = 400;

fn value(height: u64) -> Vec<u8> {
    let mut word = height.wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let words = std::iter::repeat_with(|| {
        word ^= word << 13;
        word ^= word >> 7;
        word ^= word << 17;
        word.to_le_bytes()
    });
    words.take(128).flatten().collect()
}

fn rewrite(storage: &Storage, height: u64) {
    let keys = BTreeMap::from([(b"row".to_vec(), Some(value(height)))]);
    let writes = Writes {
        programs: BTreeMap::from([("harness".to_owned(), keys)]),
        local: Default::default(),
    };
    storage.commit(height, &writes).unwrap();
}

#[test]
fn a_pinned_reader_costs_a_row_one_version_however_many_blocks_rewrite_it() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    rewrite(&storage, 0);
    let pinned = storage.pinned();
    for height in 1..=REWRITES {
        rewrite(&storage, height);
        if height.is_multiple_of(REWRITES / 4) {
            storage.flush().unwrap();
        }
    }
    storage.db().compact_all().unwrap();

    let levels = storage.db().stats().levels;
    let kept: u64 = levels.iter().map(|(_, _, bytes)| bytes).sum();
    let ten_blocks = 10 * value(0).len() as u64;
    assert!(kept < ten_blocks, "{REWRITES} blocks left {kept} bytes");
    assert_eq!(pinned.get("harness", b"row").unwrap(), Some(value(0)));
    assert_eq!(
        storage.get("harness", b"row").unwrap(),
        Some(value(REWRITES))
    );
}
