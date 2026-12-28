use super::*;

#[test]
fn allocated_sums_a_tree_and_a_missing_path_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("a").join("b");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("file"), vec![7u8; 20_000]).unwrap();
    std::fs::write(dir.path().join("top"), vec![1u8; 9_000]).unwrap();
    let file = allocated(&nested.join("file")).unwrap().unwrap();
    let tree = allocated(dir.path()).unwrap().unwrap();
    assert!(tree >= file + allocated(&dir.path().join("top")).unwrap().unwrap());
    assert_eq!(allocated(&dir.path().join("missing")).unwrap(), None);
}

#[cfg(unix)]
#[test]
fn allocated_counts_blocks_on_disk_not_a_sparse_length() {
    let dir = tempfile::tempdir().unwrap();
    let sparse = dir.path().join("sparse");
    let file = std::fs::File::create(&sparse).unwrap();
    file.set_len(64 << 20).unwrap();
    assert!(allocated(&sparse).unwrap().unwrap() < 64 << 20);
    let written = dir.path().join("written");
    std::fs::write(&written, vec![3u8; 64 << 10]).unwrap();
    assert!(allocated(&written).unwrap().unwrap() >= 64 << 10);
}

#[test]
fn workspace_lists_only_the_stores_own_directories_with_their_bytes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(host::BLOBS_DIR)).unwrap();
    std::fs::create_dir(dir.path().join("runtime")).unwrap();
    std::fs::create_dir(dir.path().join(host::STATE_DIR)).unwrap();
    std::fs::write(dir.path().join("state").join("rows"), vec![1u8; 4096]).unwrap();
    std::fs::write(dir.path().join("anchor"), b"a").unwrap();
    std::fs::write(dir.path().join(".bash_history"), b"ls").unwrap();
    std::fs::create_dir(dir.path().join("operator")).unwrap();
    let entries = workspace(dir.path()).unwrap();
    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, [host::BLOBS_DIR, "runtime", host::STATE_DIR]);
    assert_eq!(
        entries[2].allocated_bytes,
        allocated(&dir.path().join("state")).unwrap()
    );
}

#[test]
fn a_reader_that_has_the_workspaces_bytes_makes_the_node_count_none() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(host::BLOBS_DIR)).unwrap();
    let from_before_the_field = abi::encode(&(None::<String>, 0u32));
    let first: Ask = abi::open::read(&from_before_the_field).unwrap();
    assert_eq!(counted(dir.path(), &first).unwrap().len(), 1);
    let again = Ask {
        without_workspace: abi::open::Later(true),
        ..first
    };
    assert!(counted(dir.path(), &again).unwrap().is_empty());
    let read: Option<(Option<String>, u32)> = abi::open::read(&abi::encode(&again));
    assert_eq!(read, Some((None, 0)));
}

#[test]
fn blob_log_carries_every_usage_field_in_wire_order() {
    let usage = blob::Usage {
        segments: 1,
        segment_bytes: 2,
        live_bytes: 3,
        dead_bytes: 4,
        records: 5,
        framed_files: 6,
        framed_bytes: 7,
    };
    let expected: Vec<u8> = (1u64..=7).flat_map(u64::to_le_bytes).collect();
    assert_eq!(abi::encode(&super::blob_log(usage)), expected);
}
