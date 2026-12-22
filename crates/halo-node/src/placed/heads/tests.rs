// What a halo reads of a module's heads section: what it says, and each head from code that says
// nothing, says what this halo does not know, or is no module.
use wasm_encoder::{CustomSection, Module};

use super::*;

fn module(sections: &[(&str, &[u8])]) -> Vec<u8> {
    let mut module = Module::new();
    for (name, data) in sections {
        module.section(&CustomSection {
            name: (*name).into(),
            data: (*data).into(),
        });
    }
    module.finish()
}

#[test]
fn code_is_handed_the_heads_its_section_says() {
    let none = abi::encode(&Heads::None);
    let each = abi::encode(&Heads::Each);
    let quiet = module(&[("ducktape.schema", &[9]), (HEADS, &none)]);
    assert_eq!(declared(&quiet), Heads::None);
    assert_eq!(declared(&module(&[(HEADS, &each)])), Heads::Each);
}

#[test]
fn code_that_says_nothing_this_halo_reads_is_handed_each_head() {
    assert_eq!(declared(&module(&[("ducktape.schema", &[0])])), Heads::Each);
    assert_eq!(declared(&module(&[(HEADS, &[7])])), Heads::Each);
    assert_eq!(declared(&module(&[(HEADS, &[])])), Heads::Each);
    assert_eq!(declared(b"no module"), Heads::Each);
}
