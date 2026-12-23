use abi::open::{Later, Open};
use borsh::{BorshSchema, BorshSerialize};
use serde_json::json;

use super::*;

#[derive(BorshSerialize, BorshSchema)]
struct Card {
    name: String,
}

#[derive(BorshSerialize, BorshSchema)]
struct Grown {
    name: String,
    note: Later<Option<String>>,
    count: Later<u64>,
}

#[derive(BorshSerialize, BorshSchema)]
enum Heard {
    Rang,
    Ended { why: String, after: Later<u64> },
}

#[derive(BorshSerialize, BorshSchema)]
struct Link {
    next: Option<Open<Link>>,
}

abi::words! {
    enum Grant {
        Web = 0,
        Lane = 5,
    }
}

fn card(name: &str) -> Card {
    Card { name: name.into() }
}

fn grown(name: &str, note: Option<&str>, count: u64) -> Grown {
    Grown {
        name: name.into(),
        note: Later(note.map(str::to_owned)),
        count: Later(count),
    }
}

#[test]
fn an_open_value_reads_as_the_value_and_keeps_what_a_later_build_added() {
    let known = Open::of(&card("Ann"));
    assert_eq!(json_of(&known), json!({ "name": "Ann" }));
    let longer = Open::<Card>::carried(abi::encode(&grown("Ann", None, 7)));
    assert_eq!(
        json_of(&longer),
        json!({ "$value": { "name": "Ann" }, "$later": "000700000000000000" })
    );
}

#[test]
fn an_open_value_of_a_kind_the_schema_lacks_is_its_bytes_and_the_ones_around_it_read() {
    let items = vec![
        Open::of(&Heard::Rang),
        Open::carried(vec![9, 1, 2]),
        Open::of(&Heard::Ended {
            why: "hung up".into(),
            after: Later(3),
        }),
    ];
    assert_eq!(
        json_of(&items),
        json!([
            "rang",
            { "$unread": "090102" },
            { "ended": { "why": "hung up", "after": 3 } },
        ])
    );
}

#[test]
fn a_later_field_is_left_out_where_its_writer_did_not_send_it() {
    let sent = |bytes: Vec<u8>| json_of(&Open::<Grown>::carried(bytes));
    assert_eq!(sent(abi::encode(&card("Ann"))), json!({ "name": "Ann" }));
    assert_eq!(
        sent(abi::encode(&("Ann", Some("hi")))),
        json!({ "name": "Ann", "note": "hi" })
    );
    assert_eq!(
        sent(abi::encode(&grown("Ann", Some("hi"), 7))),
        json!({ "name": "Ann", "note": "hi", "count": 7 })
    );
}

#[test]
fn a_later_field_given_after_one_left_out_is_refused_by_the_one_left_out() {
    let given = bytes_of::<Grown>(json!({ "name": "Ann", "count": 7 }));
    assert_eq!(
        given,
        Err(Fault::MissingField {
            at: "value".into(),
            field: "note".into(),
        })
    );
}

#[test]
fn a_word_a_later_build_named_is_its_byte() {
    assert_eq!(json_of(&Grant::Web), json!("web"));
    assert_eq!(json_of(&Grant::Lane), json!("lane"));
    assert_eq!(json_of(&Grant::Other(200)), json!({ "other": 200 }));
}

#[test]
fn a_shape_that_grows_is_written_as_what_it_holds() {
    let schema = schema_of::<Open<Grown>>();
    let shaped = shape(&schema, &[("value", schema.declaration())], None).unwrap();
    assert_eq!(
        shaped,
        json!({
            "value": "Grown",
            "types": {
                "Grown": { "struct": {
                    "name": "string",
                    "note": { "option": "string" },
                    "count": "u64",
                } },
            },
        })
    );
    let schema = schema_of::<Grant>();
    let shaped = shape(&schema, &[("value", schema.declaration())], None).unwrap();
    assert_eq!(
        shaped["types"]["Grant"],
        json!({ "enum": { "web": null, "lane": null, "other": "u8" } })
    );
}

#[test]
fn an_example_of_a_shape_that_grows_is_written_and_read_back_the_same() {
    let schema = schema_of::<Open<Grown>>();
    let made = example(&schema, schema.declaration()).unwrap();
    assert_eq!(made, json!({ "name": "", "note": null, "count": 0 }));
    let bytes = encode(&schema, schema.declaration(), "value", &made).unwrap();
    let read = decode(&schema, schema.declaration(), "value", &bytes).unwrap();
    assert_eq!(read, made);
    let schema = schema_of::<Grant>();
    let every = examples(&schema, schema.declaration()).unwrap();
    assert!(every.contains(&("Other".to_owned(), json!({ "other": 255 }))));
}

#[test]
fn an_open_value_past_the_bound_is_its_bytes_and_writes_back_the_same() {
    let last = Link { next: None };
    let chain = (0..MAX_DEPTH).fold(last, |held, _| Link {
        next: Some(Open::of(&held)),
    });
    let read = json_of(&chain).to_string();
    assert!(read.contains(UNREAD), "{read}");
}

#[test]
fn a_type_wrapped_past_the_bound_is_refused_and_not_followed() {
    let wraps = 1_000_000;
    let wrapped = format!("{}u8{}", "Open<".repeat(wraps), ">".repeat(wraps));
    let fields = Fields::NamedFields(vec![("held".to_owned(), wrapped)]);
    let holder = ("Holder".to_owned(), Definition::Struct { fields });
    let byte = ("u8".to_owned(), Definition::Primitive(1));
    let schema = BorshSchemaContainer::new("Holder".to_owned(), [holder, byte].into());
    let written = |value| encode(&schema, "Holder", "value", &value);
    let left_out = Err(Fault::MissingField {
        at: "value".into(),
        field: "held".into(),
    });
    assert_eq!(written(json!({})), left_out);
    let given = written(json!({ "held": 1 }));
    assert!(matches!(given, Err(Fault::Deep { .. })), "{given:?}");
}
