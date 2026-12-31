// An approved command judged against the computer: which bytes its checksum covers, and which folder
// it may write.
use abi::role::halo::{Given, Opened};

use super::*;

fn at(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PathBuf {
    let path = fs::canonicalize(dir.path()).unwrap().join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, bytes).unwrap();
    path
}

fn approved(file: &Path, parts: Option<&Path>, folder: &Path) -> Approved {
    let named = |path: &Path| path.to_str().unwrap().to_owned();
    Approved {
        file: named(file),
        words: vec!["acp".into()],
        parts: parts.map(named),
        sha256: None,
        folder: named(folder),
        connect: vec![53, 443],
        by: 18,
    }
}

#[test]
fn one_file_is_summed_by_its_bytes_and_started_where_its_link_leads() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "versions/1.6.4/agy", b"agy");
    let link = file.ancestors().nth(3).unwrap().join("agy");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let approved = approved(&link, None, dir.path());
    let found = found(&approved).unwrap();
    let sha256: [u8; 32] = Sha256::digest(b"agy").into();
    assert_eq!((&found.file, found.sha256), (&file, sha256));
    let argv = found.argv(&approved).unwrap();
    assert_eq!(argv, [file.to_str().unwrap(), "acp"]);
}

#[test]
fn the_parts_of_a_command_are_summed_by_what_they_are_called_hold_and_lead_to() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "node", b"node");
    at(&dir, "parts/index.js", b"index");
    let lib = at(&dir, "parts/lib/a.js", b"a");
    let root = fs::canonicalize(dir.path()).unwrap();
    let parts = root.join("parts");
    std::os::unix::fs::symlink("lib/a.js", parts.join("main")).unwrap();
    let sum = || found(&approved(&file, Some(&parts), &root)).map(|found| found.sha256);
    let first = sum().unwrap();
    assert_eq!(sum().unwrap(), first);
    fs::write(&lib, b"b").unwrap();
    let rewritten = sum().unwrap();
    fs::write(&lib, b"a").unwrap();
    assert_eq!(sum().unwrap(), first);
    fs::rename(&lib, parts.join("lib/b.js")).unwrap();
    let renamed = sum().unwrap();
    fs::rename(parts.join("lib/b.js"), &lib).unwrap();
    fs::remove_file(parts.join("main")).unwrap();
    std::os::unix::fs::symlink("index.js", parts.join("main")).unwrap();
    let led_elsewhere = sum().unwrap();
    let sums = [first, rewritten, renamed, led_elsewhere];
    let distinct = std::collections::BTreeSet::from(sums);
    assert_eq!(distinct.len(), sums.len());
    std::os::unix::fs::symlink(&file, parts.join("out")).unwrap();
    let refused = sum().unwrap_err();
    assert!(refused.sentence.contains("leads out"), "{refused}");
}

#[test]
fn a_command_writes_a_folder_that_holds_neither_itself_nor_anything_of_its_halo() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "bin/agy", b"agy");
    let index = at(&dir, "app/index.js", b"index");
    let root = fs::canonicalize(dir.path()).unwrap();
    let halo = root.join("halo");
    fs::create_dir_all(halo.join("placed/acp")).unwrap();
    let judged_beside = |written: &Path, at: &Path| {
        let approved = approved(&file, index.parent(), at);
        let anothers = Given {
            folders: vec![Opened {
                path: written.to_str().unwrap().to_owned(),
                writable: true,
            }],
            ..Given::default()
        };
        folder(
            &approved,
            &found(&approved).unwrap(),
            std::slice::from_ref(&halo),
            &Written::of([&anothers].into_iter(), &[]),
        )
    };
    let judged = |at: &Path| judged_beside(&root.join("anothers"), at);
    assert_eq!(judged(&root.join("neon")).unwrap(), root.join("neon"));
    let kept_out = ["", "bin", "app", "app/data", "halo", "halo/placed/acp"];
    for named in kept_out {
        let refused = judged(&root.join(named)).unwrap_err();
        assert_eq!(refused.reason, reason::INVALID_INPUT, "{named:?}");
    }
    let through_a_link = root.join("elsewhere");
    std::os::unix::fs::symlink(&halo, &through_a_link).unwrap();
    assert!(judged(&through_a_link).is_err());
    assert!(judged(Path::new("neon")).is_err(), "a path is absolute");
    // Whoever writes around the folder, the file or its parts could put something else in their place.
    let neon = root.join("work/neon");
    for written in ["work", "bin"] {
        let refused = judged_beside(&root.join(written), &neon).unwrap_err();
        assert_eq!(refused.reason, reason::INVALID_INPUT, "{written:?}");
    }
    assert!(!neon.exists(), "nothing is made where it is refused");
    assert_eq!(judged_beside(&neon, &neon).unwrap(), neon);
}

#[test]
fn an_approval_lies_under_its_computer_its_program_and_its_name() {
    let node = [7, 0, 7];
    let keys = keys(&node, "acp", "agy");
    for (key, of_the_computer) in keys.iter().zip(rows_of(&node)) {
        assert!(key.starts_with(&of_the_computer));
    }
    let said = [
        &b"approved/\x07\0\xff\x07\0\0acp\0\0agy\0\0"[..],
        b"approved-places/\x07\0\xff\x07\0\0acp\0\0agy\0\0",
    ];
    assert_eq!(keys, said);
}

#[test]
fn the_place_named_beside_an_approval_is_read_with_it_or_the_approval_is_not() {
    let approved = approved(Path::new("/apps/agy"), None, Path::new("/w/neon"));
    let read = |place: Option<Vec<u8>>| {
        let row = abi::encode(&approved);
        Rows { row, place }.read()
    };
    assert_eq!(read(None), Ok((approved.clone(), None)));
    let place = ApprovedPlace {
        ip: [100, 64, 0, 7],
        port: 22,
    };
    let written = abi::encode(&Open::of(&place));
    let named = "100.64.0.7:22".parse().unwrap();
    assert_eq!(read(Some(written)), Ok((approved.clone(), Some(named))));
    let unknown = abi::encode(&Open::<ApprovedPlace>::carried(vec![100, 64]));
    assert_eq!(read(Some(unknown)).unwrap_err().reason, reason::WRONG_STATE);
}

#[test]
fn an_approval_kept_by_a_halo_from_before_places_names_none() {
    let kept: Rows = serde_json::from_str(r#"{"command":"agy","row":[7]}"#).unwrap();
    let row = vec![7];
    assert_eq!(kept, Rows { row, place: None });
}
