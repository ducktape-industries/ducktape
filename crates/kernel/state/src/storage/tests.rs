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
    let held = [
        ("changed", Some("1")),
        ("deleted", Some("1")),
        ("same", Some("1")),
    ];
    storage.commit(1, block(&held, &[])).unwrap();

    let written_before = storage.db().stats().visible_seqno;
    let moved = [
        ("changed", Some("2")),
        ("deleted", None),
        ("same", Some("1")),
    ];
    let passing = [("passing", None)];
    let writes = block(&[moved.as_slice(), &passing].concat(), &passing);
    let landed = storage.commit(2, writes).unwrap();
    let kept = block(&moved, &[]);
    assert_eq!(landed.writes, kept);
    let named = |keys: &[&str]| keys.iter().map(|key| key.as_bytes().to_vec()).collect();
    let by_program = |app: &[&str]| -> BTreeMap<String, BTreeSet<Vec<u8>>> {
        [("app", named(app)), ("quiet", named(&[]))]
            .map(|(program, keys)| (program.to_owned(), keys))
            .into()
    };
    assert_eq!(landed.stood, by_program(&["changed", "deleted", "same"]));
    assert_eq!(landed.changed, by_program(&["changed", "deleted"]));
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

#[test]
fn a_store_may_pack_once_another_core_that_reads_packs_worked_on_it_before_this_one() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    let runs = |core| {
        storage.runs_as(core).unwrap();
        storage.may_pack().unwrap()
    };
    rewrite(&storage, 0);
    assert!(!storage.may_pack().unwrap());
    assert!(!runs("b"));
    rewrite(&storage, 1);
    assert!(!runs("b"), "a core that starts again came before itself");
    assert!(runs("c"));
    rewrite(&storage, 2);
    assert!(storage.may_pack().unwrap());
    assert!(
        storage.is_run_by("c").unwrap(),
        "a block changes who worked here last"
    );
    assert!(runs("c"));

    let by_a_core_from_before_packs = || storage.mark(3, OpenTo::Every).unwrap();
    by_a_core_from_before_packs();
    assert!(!storage.may_pack().unwrap());
    assert!(!storage.is_run_by("c").unwrap());
    rewrite(&storage, 4);
    assert!(!runs("c"));
    assert!(runs("d"));
}

#[test]
fn a_store_counts_from_where_the_first_of_the_cores_that_read_stretches_had_caught_up() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    let since = || storage.stretches_read_since().unwrap();
    let catches_up = |core| storage.reads_stretches(core).unwrap();
    rewrite(&storage, 3);
    catches_up("b");
    assert_eq!(since(), None, "it has not named itself yet");
    storage.runs_as("b").unwrap();
    assert_eq!(since(), None, "it may be weeks behind its network");
    rewrite(&storage, 40);
    catches_up("b");
    assert_eq!(since(), Some(40));
    rewrite(&storage, 41);
    storage.runs_as("b").unwrap();
    catches_up("b");
    storage.runs_as("c").unwrap();
    catches_up("c");
    assert_eq!(since(), Some(40), "each of them read stretches");
    storage.mark(90, OpenTo::Every).unwrap();
    assert_eq!(
        since(),
        Some(40),
        "a state taken anew is worked on by the same core"
    );
    storage.runs_as("c").unwrap();
    assert_eq!(since(), Some(40));

    let by_a_core_from_before_stretches = Writer {
        height: 90,
        core: "a".to_owned(),
        after_a_reader: true,
    };
    let row = (
        WRITER.to_vec(),
        stored::encode(&by_a_core_from_before_stretches),
    );
    storage.write_rows(Change::puts(vec![row])).unwrap();
    assert_eq!(since(), None);
    storage.runs_as("c").unwrap();
    assert_eq!(since(), None);
    catches_up("c");
    assert_eq!(since(), Some(90));
}

#[test]
fn a_store_over_packs_or_stretches_names_its_height_as_no_core_from_before_them_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(dir.path()).unwrap();
    let height = || storage.raw(HEIGHT).unwrap().unwrap();
    rewrite(&storage, 7);
    let as_every_core_reads_it = 7u64.to_le_bytes();
    assert_eq!(height(), as_every_core_reads_it);
    storage.runs_as("ab").unwrap();
    let writer = [&as_every_core_reads_it[..], &[2, 0, 0, 0], b"ab", &[0]].concat();
    assert_eq!(storage.raw(WRITER).unwrap(), Some(writer));

    let closed = [(OpenTo::ReadersOfPacks, 2), (OpenTo::ReadersOfStretches, 3)];
    for (open_to, layout) in closed {
        storage.mark(7, open_to).unwrap();
        let in_its_layout = [&[0xFF; 8][..], &[layout, 0, 0, 0], &as_every_core_reads_it].concat();
        assert_eq!(height(), in_its_layout);
        assert_eq!(storage.height().unwrap(), Some(7));
        rewrite(&storage, 8);
        assert!(abi::decode::<u64>(&height()).is_err());
        assert_eq!(storage.open_to().unwrap(), open_to, "a block keeps it");
        assert_eq!(storage.height().unwrap(), Some(8));

        let with_no_core_named_at_its_height = || storage.mark(9, open_to).unwrap();
        with_no_core_named_at_its_height();
        assert!(!storage.is_run_by("ab").unwrap());
        assert!(
            storage.may_pack().unwrap(),
            "no core from before packs opens it"
        );
    }
    let by_a_core_from_before_stretches = stored::decode::<OverPacks>(&height());
    let refused = stored::Unread::Unknown {
        record: OverPacks::RECORD,
        layout: 3,
        newest: 2,
    };
    assert_eq!(by_a_core_from_before_stretches.err(), Some(refused));
}
