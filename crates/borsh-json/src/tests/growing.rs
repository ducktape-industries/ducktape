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

#[derive(BorshSerialize, BorshSchema)]
struct Filter {
    folder: Option<u64>,
    depth: Later<u64>,
}

#[derive(BorshSerialize, BorshSchema)]
enum Search {
    Every(Open<Filter>),
    Under { folder: u64, filter: Open<Filter> },
}

#[test]
fn a_struct_grown_by_a_later_field_may_still_be_left_out() {
    let sent_by_an_older_build = || Open::<Filter>::carried(abi::encode(&None::<u64>));
    for (written, value) in [
        (json!("every"), Search::Every(sent_by_an_older_build())),
        (
            json!({ "under": { "folder": 7 } }),
            Search::Under {
                folder: 7,
                filter: sent_by_an_older_build(),
            },
        ),
    ] {
        let bytes = abi::encode(&value);
        assert_eq!(bytes_of::<Search>(written.clone()), Ok(bytes), "{written}");
    }
    let whole = Filter {
        folder: None,
        depth: Later(3),
    };
    let given = json!({ "every": { "depth": 3 } });
    assert_eq!(
        bytes_of::<Search>(given),
        Ok(abi::encode(&Search::Every(Open::of(&whole))))
    );
}

#[derive(BorshSerialize, BorshSchema)]
enum Asked {
    After { count: u64, depth: Later<u64> },
}

#[test]
fn a_bare_name_is_refused_by_what_it_needs_and_by_no_later_field() {
    let asked = Open::of(&Asked::After {
        count: 1,
        depth: Later(2),
    });
    assert_eq!(
        json_of(&asked),
        json!({ "after": { "count": 1, "depth": 2 } })
    );
    assert_eq!(
        bytes_of::<Open<Asked>>(json!("after"))
            .unwrap_err()
            .to_string(),
        "at value.after: expected {\"after\": {\"count\": value}}, got the string \"after\""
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
    for value in [json!({}), json!({ "held": 1 })] {
        let refused = written(value);
        assert!(matches!(refused, Err(Fault::Deep { .. })), "{refused:?}");
    }
}
