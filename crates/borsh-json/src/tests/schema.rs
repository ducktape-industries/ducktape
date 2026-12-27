use abi::section::schema::interface;
use borsh::schema::Definition;
use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};
use serde_json::json;

use super::*;

#[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
struct Marked;

#[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
struct Wrapped(u16);

#[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
struct Seldom {
    seen: u8,
}

#[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
enum Op {
    Count { by: u64, of: Vec<String> },
    Name(String),
    Both(Wrapped, (bool, [u8; 4])),
    Held(Option<Seldom>),
    Mark(Marked),
    Reset,
}

fn section() -> Vec<u8> {
    abi::encode(&interface::<Op, u8, Vec<i64>>("counter", &[], &[]))
}

#[test]
fn every_kind_of_type_reads_out_of_the_section_as_the_container_holds_it() {
    let container: BorshSchemaContainer = abi::decode(&section()).unwrap();
    let read = Schema::read(&section()).unwrap();
    assert_eq!(read.declaration(), container.declaration());
    for (name, definition) in container.definitions() {
        assert_eq!(read.get_definition(name), Some(definition), "{name}");
    }
    assert_eq!(read.get_definition("Nothing"), None);
}

#[test]
fn a_section_cut_anywhere_or_with_more_behind_it_is_no_schema() {
    let mut section = section();
    for cut in 0..section.len() {
        assert!(Schema::read(&section[..cut]).is_none(), "cut at {cut}");
    }
    section.push(0);
    assert!(Schema::read(&section).is_none());
}

#[test]
fn a_type_is_read_when_a_value_reaches_it_and_not_before() {
    let mut section = section();
    let field = section.windows(4).position(|at| at == b"seen").unwrap();
    section[field] = 0xff;
    let read = Interface::read(&section).unwrap();
    assert_eq!(
        read.encode_op(&json!({ "name": "Ada" })).unwrap(),
        abi::encode(&Op::Name("Ada".into()))
    );
    assert_eq!(
        read.encode_op(&json!({ "held": { "seen": 1 } })),
        Err(Fault::Undefined {
            declaration: "Seldom".into()
        })
    );
}

fn of_one(name: &str, definition: Definition) -> BorshSchemaContainer {
    let definitions = [
        (name.to_owned(), definition),
        ("()".to_owned(), Definition::Primitive(0)),
    ];
    BorshSchemaContainer::new(name.to_owned(), definitions.into())
}

fn list(length_width: u8, elements: &str) -> Definition {
    Definition::Sequence {
        length_width,
        length_range: 0..=u64::from(u32::MAX),
        elements: elements.to_owned(),
    }
}

#[test]
fn a_list_of_what_takes_no_bytes_is_refused_and_not_counted_out() {
    let schema = of_one("Nothings", list(4, "()"));
    let unsupported = Fault::Unsupported {
        declaration: "()".into(),
    };
    let most = abi::encode(&u32::MAX);
    let read = decode(&schema, "Nothings", "value", &most);
    assert_eq!(read, Err(unsupported));
}

#[test]
fn a_length_or_a_tag_wider_than_a_u64_is_refused() {
    let wide_tag = Definition::Enum {
        tag_width: 9,
        variants: vec![(0, "Only".into(), "()".into())],
    };
    for (definition, value) in [(list(9, "()"), json!([])), (wide_tag, json!("only"))] {
        let schema = of_one("Wide", definition);
        let unsupported = Fault::Unsupported {
            declaration: "Wide".into(),
        };
        assert_eq!(encode(&schema, "Wide", "value", &value), Err(unsupported));
    }
}
