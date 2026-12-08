//! A fixture a client speaks to in JSON carries its interface as a founding packs a program's: a
//! `ducktape.schema` section borsh-json reads, which writes the fixture's ops and reads what they
//! return.
use borsh_json::Interface;
use serde_json::json;
use wasmparser::{Parser, Payload};

fn interface(code: &[u8]) -> Interface {
    let section = Parser::new(0)
        .parse_all(code)
        .find_map(|payload| match payload.unwrap() {
            Payload::CustomSection(section) if section.name() == borsh_json::SECTION => {
                Some(section.data().to_vec())
            }
            _ => None,
        })
        .unwrap();
    Interface::read(&section).unwrap()
}

#[test]
fn valset_writes_a_vote_and_reads_what_it_returns() {
    let valset = interface(fixture_wasm::VALSET);
    let door = valset
        .encode_op(&json!({ "vote": { "door": { "open": true } } }))
        .unwrap();
    assert_eq!(door, [2, 3, 1]);
    let enacted = valset.returned("valset", &door, &[1]);
    assert_eq!(enacted, json!({ "ok": true, "returned": "enacted" }));
}

#[test]
fn programs_reads_its_ops_and_refuses_bytes_that_name_none() {
    let programs = interface(fixture_wasm::PROGRAMS);
    let removed = programs.decode_op(&[1, 1, 0, 0, 0, b'x']).unwrap();
    assert_eq!(removed, json!({ "remove": "x" }));
    assert!(programs.decode_op(&[0xff]).is_err());
}
