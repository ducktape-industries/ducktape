use std::cell::Cell;

use abi::section::schema::SECTION;

use super::{Carried, carried};

const DATA: u8 = 11;

fn section_of(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut section = vec![kind];
    let mut left = body.len();
    while left >= 0x80 {
        section.push(left as u8 | 0x80);
        left >>= 7;
    }
    section.push(left as u8);
    section.extend_from_slice(body);
    section
}

pub(crate) fn custom(name: &str, payload: &[u8]) -> Vec<u8> {
    let mut body = vec![name.len() as u8];
    body.extend_from_slice(name.as_bytes());
    body.extend_from_slice(payload);
    section_of(super::CUSTOM, &body)
}

pub(crate) fn module(sections: &[Vec<u8>]) -> Vec<u8> {
    [b"\0asm\x01\0\0\0".to_vec(), sections.concat()].concat()
}

fn part(module: &[u8], offset: u64, want: u64) -> Vec<u8> {
    let (start, end) = blob::window(module.len() as u64, offset, want);
    module[start as usize..end as usize].to_vec()
}

fn read_of(module: &[u8], name: &str) -> crate::Result<Option<Carried>> {
    carried(name, |offset, want| Ok(Some(part(module, offset, want))))
}

fn refused(module: &[u8]) -> bool {
    matches!(
        read_of(module, SECTION),
        Err(crate::Error::Io(error)) if error.kind() == std::io::ErrorKind::InvalidInput
    )
}

#[test]
fn a_section_is_read_without_the_code_and_the_view_beside_it() {
    let schema = vec![7; 54_000];
    let code = module(&[
        section_of(DATA, &vec![1; 5 << 20]),
        custom("ducktape.view", &vec![2; 10 << 20]),
        custom(SECTION, &schema),
        custom("ducktape.guide", b"guide"),
    ]);
    let bytes_read = Cell::new(0);
    let read = carried(SECTION, |offset, want| {
        let part = part(&code, offset, want);
        bytes_read.set(bytes_read.get() + part.len());
        Ok(Some(part))
    });
    assert!(read.unwrap() == Some(Some(schema.clone())));
    let beside_the_section = bytes_read.get() - schema.len();
    assert!(beside_the_section < 1 << 14, "{beside_the_section}");
}

#[test]
fn a_section_is_told_from_one_of_the_same_length_and_from_none() {
    let code = module(&[
        custom("ducktape.tuuls", b"another"),
        custom("d", b""),
        custom("ducktape.tools", b"{}"),
        custom("ducktape.guide", b""),
    ]);
    let read = |name| read_of(&code, name).unwrap();
    assert_eq!(read("ducktape.tools"), Some(Some(b"{}".to_vec())));
    assert_eq!(read("ducktape.guide"), Some(Some(Vec::new())));
    assert_eq!(read("d"), Some(Some(Vec::new())));
    assert_eq!(read(SECTION), Some(None));
    assert_eq!(read_of(&module(&[]), SECTION).unwrap(), Some(None));
}

#[test]
fn what_is_no_module_or_ends_inside_the_section_is_refused_and_never_said_to_carry_none() {
    let whole = module(&[custom(SECTION, b"schema")]);
    assert!(refused(b""));
    assert!(refused(b"\0asm"));
    assert!(refused(b"a page of text"));
    assert!(refused(&whole[..whole.len() - 1]));
    let mut ends_inside_its_name = custom(SECTION, b"");
    ends_inside_its_name[1] = 3;
    assert!(refused(&module(&[ends_inside_its_name])));
}

#[test]
fn a_module_let_go_of_while_it_is_read_is_not_there() {
    let code = module(&[section_of(DATA, &[1; 9000]), custom(SECTION, b"schema")]);
    let held_until = |last: u64| {
        carried(SECTION, |offset, want| {
            Ok((offset < last).then(|| part(&code, offset, want)))
        })
    };
    let schema_at = code.len() as u64 - custom(SECTION, b"schema").len() as u64;
    for last in [0, 1, schema_at, schema_at + 1] {
        assert_eq!(held_until(last).unwrap(), None);
    }
    let all = held_until(u64::MAX).unwrap();
    assert_eq!(all, Some(Some(b"schema".to_vec())));
}
