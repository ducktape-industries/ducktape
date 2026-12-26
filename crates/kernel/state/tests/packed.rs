//! A store packs the tables it writes and reads the plain ones beside them, and a build that writes
//! plain ones reads what it packed: a node moves onto this build and back over the same files.
use std::collections::BTreeMap;
use std::path::Path;

use fluent31::{Compression, Db, Options, WriteBatch};
use state::{Storage, Writes};

const PROGRAM: &str = "rows";
const ROWS: u64 = 20_000;

type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

fn rows(from: u64) -> Rows {
    (from..from + ROWS)
        .map(|row| {
            (
                row.to_be_bytes().to_vec(),
                format!("{row:032}").into_bytes(),
            )
        })
        .collect()
}

fn writes(rows: &Rows) -> Writes {
    let written = rows
        .iter()
        .map(|(key, value)| (key.clone(), Some(value.clone())))
        .collect();
    Writes {
        programs: BTreeMap::from([(PROGRAM.to_owned(), written)]),
        local: BTreeMap::new(),
    }
}

fn plain(dir: &Path) -> Db {
    let options = Options {
        wasm_enabled: false,
        compression: Compression::None,
        max_key_size: usize::MAX,
        max_value_size: usize::MAX,
        max_txn_write_bytes: usize::MAX,
        ..Options::default()
    };
    Db::open(dir, options).unwrap()
}

fn prefix() -> Vec<u8> {
    [PROGRAM.as_bytes(), &[0]].concat()
}

fn tables(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|file| file.unwrap())
        .filter(|file| file.file_name().to_string_lossy().ends_with(".tbl"))
        .map(|file| file.metadata().unwrap().len())
        .sum()
}

#[test]
fn a_store_keeps_rows_in_less_than_half_their_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let rows = rows(0);
    let bytes: usize = rows
        .iter()
        .map(|(key, value)| key.len() + value.len())
        .sum();
    let storage = Storage::open(temp.path()).unwrap();
    storage.commit(0, &writes(&rows)).unwrap();
    storage.flush().unwrap();
    let held = tables(temp.path());
    assert!(held > 0 && held < bytes as u64 / 2, "{held} for {bytes}");
}

#[test]
fn a_store_reads_whole_whichever_build_wrote_its_tables() {
    let temp = tempfile::tempdir().unwrap();
    let (older, newer) = (rows(0), rows(ROWS));
    let db = plain(temp.path());
    let mut batch = WriteBatch::new();
    for (key, value) in &older {
        batch.put([prefix(), key.clone()].concat(), value.clone());
    }
    db.write(batch).unwrap();
    db.flush().unwrap();
    drop(db);

    let storage = Storage::open(temp.path()).unwrap();
    storage.commit(1, &writes(&newer)).unwrap();
    storage.flush().unwrap();
    let all: Rows = older.into_iter().chain(newer).collect();
    let read: Rows = storage
        .iter(PROGRAM, b"", None, false)
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    assert!(read == all);
    drop(storage);

    let read: Rows = plain(temp.path())
        .iter(
            Some(&prefix()),
            Some(&[PROGRAM.as_bytes(), &[1]].concat()),
            false,
        )
        .unwrap()
        .map(|row| row.unwrap())
        .map(|(key, value)| (key[prefix().len()..].to_vec(), value))
        .collect();
    assert!(read == all);
}
