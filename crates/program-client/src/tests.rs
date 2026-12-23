use super::*;

fn module(customs: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = b"\0asm\x01\0\0\0".to_vec();
    for (name, payload) in customs {
        let mut body = vec![name.len() as u8];
        body.extend(name.as_bytes());
        body.extend(*payload);
        out.push(0);
        out.push(body.len() as u8);
        out.extend(body);
    }
    out
}

#[test]
fn a_renamed_program_is_found_under_its_new_name_while_that_one_runs() {
    let code = BlobId::Sha256([1; 32]);
    let programs = BTreeMap::from([("ducktape-industries/arcade".to_owned(), code)]);
    let renames = vec![
        ("arcade".to_owned(), "ducktape-industries/arcade".to_owned()),
        ("board".to_owned(), "ducktape-industries/board".to_owned()),
    ];
    assert!(successor(&programs, &renames, "arcade") == Some(&code));
    assert!(successor(&programs, &renames, "board").is_none());
    assert!(successor(&programs, &renames, "chat").is_none());
    assert!(successor(&programs, &[], "arcade").is_none());
    let later = BlobId::Sha256([2; 32]);
    let both = BTreeMap::from([("b".to_owned(), code), ("c".to_owned(), later)]);
    let reused = [
        ("a".to_owned(), "b".to_owned()),
        ("a".to_owned(), "c".to_owned()),
    ];
    assert!(successor(&both, &reused, "a") == Some(&later));
}

#[test]
fn a_kept_schema_reads_back_under_its_own_code_id_alone() {
    let dir = tempfile::tempdir().unwrap();
    let folder = schemas(dir.path());
    let code = BlobId::Sha256([1; 32]);
    let other = BlobId::Sha256([2; 32]);
    assert_eq!(kept(&folder, &code), None);
    keep(&folder, &code, b"schema").unwrap();
    assert_eq!(kept(&folder, &code), Some(b"schema".to_vec()));
    assert_eq!(kept(&folder, &other), None);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
}

#[test]
fn each_section_is_found_by_its_name_among_a_codes_custom_sections() {
    let code = module(&[
        ("ducktape.view", b"view"),
        (borsh_json::SECTION, b"schema"),
        (abi::section::tools::SECTION, b"{}"),
    ]);
    assert_eq!(
        section(&code, borsh_json::SECTION).unwrap(),
        Some(&b"schema"[..])
    );
    assert_eq!(
        section(&code, abi::section::tools::SECTION).unwrap(),
        Some(&b"{}"[..])
    );
    let viewed = module(&[("ducktape.view", b"view")]);
    assert_eq!(section(&viewed, borsh_json::SECTION).unwrap(), None);
    assert!(section(b"not a module", borsh_json::SECTION).is_err());
}
