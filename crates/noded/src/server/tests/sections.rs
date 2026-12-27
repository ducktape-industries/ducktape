use super::*;

use abi::section::{schema, tools};
use node_client::wire::Served;

use crate::section::tests::{custom, module};

fn section(name: &str) -> Part {
    Part::Section {
        name: name.into(),
        kept: Arc::default(),
    }
}

#[test]
fn a_section_is_the_same_from_the_store_and_from_a_blob_brought_whole() {
    let dir = tempfile::tempdir().unwrap();
    let store = blob::Blobs::open(dir.path()).unwrap();
    let view: Vec<u8> = (0..3_000_000).map(|n: usize| (n % 251) as u8).collect();
    let code = module(&[
        custom("ducktape.view", &view),
        custom(schema::SECTION, b"schema"),
    ]);
    let framed = blob::frame("program", &code).unwrap();
    let id = blob::id_of(abi::HashKind::Sha256, &framed).unwrap();
    assert_eq!(section(schema::SECTION).held(&store, &id).unwrap(), None);
    store.write(&id, &framed).unwrap();
    for (name, carried) in [
        (schema::SECTION, Some(b"schema".to_vec())),
        (tools::SECTION, None),
    ] {
        let carried = Some(abi::encode(&carried));
        assert_eq!(section(name).held(&store, &id).unwrap(), carried);
        assert_eq!(section(name).of(framed.clone()).unwrap(), carried);
    }
    let read = section("ducktape.view").held(&store, &id).unwrap();
    assert!(read == Some(abi::encode(&Some(view))));
}

#[test]
fn what_is_no_module_is_a_failed_record_and_not_one_that_carries_nothing() {
    let framed = blob::frame("page", b"a page of text").unwrap();
    let id = blob::id_of(abi::HashKind::Sha256, &framed).unwrap();
    let read = section(schema::SECTION).of(framed);
    let read = read.map(|read| read.map_or(Read::Unnamed, Read::Bytes));
    let Served::Failed(refusal) = outcome(id, read).unwrap() else {
        panic!("a blob that is no module is a failed record");
    };
    assert_eq!(refusal.reason, reason::INVALID_INPUT);
}

#[test]
fn a_blobs_size_is_its_bodys_from_the_store_and_from_a_blob_brought_whole() {
    let dir = tempfile::tempdir().unwrap();
    let store = blob::Blobs::open(dir.path()).unwrap();
    let framed = blob::frame("program", &[7; 70_000]).unwrap();
    let id = blob::id_of(abi::HashKind::Sha256, &framed).unwrap();
    assert_eq!(Part::Size.held(&store, &id).unwrap(), None);
    store.write(&id, &framed).unwrap();
    let size = Some(abi::encode(&70_000u64));
    assert_eq!(Part::Size.held(&store, &id).unwrap(), size);
    assert_eq!(Part::Size.of(framed).unwrap(), size);
}
