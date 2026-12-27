//! What a block writes into the store, and what a pinned reader costs it while blocks go on.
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
    storage.commit(height, writes).unwrap();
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

#[test]
fn a_row_that_comes_and_goes_inside_a_block_is_written_nowhere() {
    let block = |app: &[(&str, Option<&str>)], quiet: &[(&str, Option<&str>)]| {
        let keys = |rows: &[(&str, Option<&str>)]| -> BTreeMap<Vec<u8>, Slot> {
            rows.iter()
                .map(|(key, value)| (key.as_bytes().to_vec(), value.map(Vec::from)))
                .collect()
        };
        Writes {
            programs: [("app", keys(app)), ("quiet", keys(quiet))]
                .map(|(program, keys)| (program.to_owned(), keys))
                .into(),
            local: Default::default(),
        }
    };
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    storage.recount("app").unwrap();
    let held = [("changed", Some("1")), ("deleted", Some("1"))];
    storage.commit(1, block(&held, &[])).unwrap();

    let written_before = storage.db().stats().visible_seqno;
    let moved = [("changed", Some("2")), ("deleted", None)];
    let passing = [("passing", None)];
    let writes = block(&[moved.as_slice(), &passing].concat(), &passing);
    let written = storage.commit(2, writes).unwrap();
    let kept = block(&moved, &[]);
    assert_eq!(written, kept);
    assert_eq!(storage.pending().unwrap(), Some(Pending::of(2, &kept)));
    let app = storage.read_whole("app").unwrap();
    assert_eq!(storage.counted("app").unwrap(), Some(app));
    assert_eq!(storage.counted("quiet").unwrap(), None);

    let rows_moved = moved.len() as u64;
    let of_the_block = [
        totals_key("app"),
        TOTALS_AT.into(),
        HEIGHT.into(),
        PENDING.into(),
    ];
    assert_eq!(
        storage.db().stats().visible_seqno - written_before,
        rows_moved + of_the_block.len() as u64
    );
}
