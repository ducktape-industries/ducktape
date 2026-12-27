use abi::section::schema::{interface, returns};
use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};
use serde_json::json;

use super::*;

#[derive(Debug, BorshSerialize, BorshDeserialize, BorshSchema)]
enum Op {
    Count { by: u64 },
    Reset,
    Name(String),
}

fn declared() -> BorshSchemaContainer {
    let returning = [returns::<u64>("Count"), returns::<()>("Reset")];
    interface::<Op, u8, Option<u64>>("counter", &returning, &[])
}

fn counter() -> Interface {
    Interface::read(&abi::encode(&declared())).unwrap()
}

#[test]
fn a_section_reads_as_its_roots_and_what_each_op_returns() {
    let read = counter();
    assert_eq!(read.schema.declaration(), declared().declaration());
    let roots = (read.op.as_str(), read.query.as_str(), read.reply.as_str());
    assert_eq!(roots, ("Op", "u8", "Option<u64>"));
    let returns = vec![
        ("Count".to_owned(), "u64".to_owned()),
        ("Reset".to_owned(), "()".to_owned()),
    ];
    assert_eq!(read.returns, Some(returns));
}

#[test]
fn a_section_that_is_no_interface_says_why() {
    assert_eq!(Interface::read(b"\x05"), Err(Unreadable::NotBorsh));
    let plain = BorshSchemaContainer::for_type::<u64>();
    assert_eq!(
        Interface::read(&abi::encode(&plain)),
        Err(Unreadable::NoRoots)
    );
}

#[test]
fn ops_queries_and_replies_go_both_ways_through_the_interface() {
    let read = counter();
    let op = json!({ "count": { "by": 3 } });
    let bytes = read.encode_op(&op).unwrap();
    assert_eq!(bytes, abi::encode(&Op::Count { by: 3 }));
    assert_eq!(read.decode_op(&bytes).unwrap(), op);
    assert_eq!(read.encode_query(&json!(7)).unwrap(), [7]);
    let reply = abi::encode(&Some(9u64));
    assert_eq!(read.decode_reply(&reply).unwrap(), json!(9));
    let missing = read.encode_op(&json!({ "count": {} })).unwrap_err();
    assert!(
        matches!(&missing, Fault::MissingField { field, .. } if field == "by"),
        "{missing}"
    );
    let shape = read.shape().unwrap();
    assert_eq!(shape["returns"]["count"], json!("u64"));
}

#[test]
fn an_output_reads_in_the_type_its_op_returns_else_as_why_with_its_length_and_sha256() {
    let read = counter();
    let count = abi::encode(&Op::Count { by: 1 });
    assert_eq!(read.returned("counter", &count, &[]), json!({ "ok": true }));
    let seven = abi::encode(&7u64);
    assert_eq!(
        read.returned("counter", &count, &seven),
        json!({ "ok": true, "returned": 7 })
    );
    let short = read.returned("counter", &count, &[1, 2]);
    assert_eq!(
        (&short["len"], &short["sha256"]),
        (
            &json!(2),
            &json!("a12871fee210fb8619291eaea194581cbd2531e4b23759d225f6806923f63222")
        )
    );
    assert!(short.get("returned").is_none(), "{short}");
    let why = short["unread"].as_str().unwrap();
    assert!(why.starts_with("the output does not read as u64, the type the schema of program counter names for its op count: "), "{why}");
    let name = abi::encode(&Op::Name("x".into()));
    let unnamed = read.returned("counter", &name, &[1]);
    assert_eq!(
        unnamed["unread"],
        json!("the schema of program counter names no type for what its op name returns")
    );
}

#[test]
fn a_reply_that_does_not_read_answers_why_with_its_length_and_sha256_not_its_bytes() {
    let replied = crate::discover::replied(&counter(), &[1, 2, 3]);
    assert_eq!(
        (&replied["len"], &replied["sha256"]),
        (
            &json!(3),
            &json!("039058c6f2c0cb492c533b0a4d14ef77cc0f78abccced5287d84a1a2011cfb81")
        )
    );
    assert!(replied["unread"].is_string(), "{replied}");
    assert!(replied.get("bytes").is_none(), "{replied}");
}

#[test]
fn a_value_with_holes_is_checked_everywhere_but_at_its_holes() {
    let read = counter();
    let hole: fn(&Value) -> bool = |value| value.as_str().is_some_and(|text| text.starts_with('$'));
    assert_eq!(
        read.op_fits(&json!({ "count": { "by": "$n" } }), hole),
        Ok(())
    );
    assert_eq!(read.op_fits(&json!({ "name": "$who" }), hole), Ok(()));
    assert_eq!(read.op_fits(&json!("$any"), hole), Ok(()));
    let unknown = json!({ "count": { "by": "$n", "times": 2 } });
    assert_eq!(
        read.op_fits(&unknown, hole).unwrap_err().to_string(),
        "at op.count: there is no field times; the fields are by"
    );
    let wrong = read.op_fits(&json!({ "count": { "by": "three" } }), hole);
    let wrong = wrong.unwrap_err().to_string();
    assert!(
        wrong.starts_with("at op.count.by: expected an integer"),
        "{wrong}"
    );
    assert!(read.encode_op(&json!({ "count": { "by": "$n" } })).is_err());
}

#[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
struct Listed {
    items: Vec<Row>,
    next: Option<Vec<u8>>,
}

#[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
struct Row {
    id: u32,
    tags: Vec<String>,
}

#[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
enum Answer {
    Jobs(Listed),
    Job(Option<Row>),
    Gone,
}

#[test]
fn a_path_reaches_the_type_decode_writes_there() {
    let schema = BorshSchemaContainer::for_type::<Answer>();
    let at = |path: &str| declared_at(&schema, "Answer", "reply", path);
    assert_eq!(at(""), Ok("Answer".to_owned()));
    assert_eq!(at("jobs.items"), Ok("Vec<Row>".to_owned()));
    assert_eq!(at("jobs.next"), Ok("Option<Vec<u8>>".to_owned()));
    assert_eq!(at("jobs.items.0.tags.2"), Ok("String".to_owned()));
    assert_eq!(at("job.id"), Ok("u32".to_owned()));
    let rust = at("Jobs.items").unwrap_err().to_string();
    assert_eq!(
        rust,
        "at reply: there is no variant named Jobs; the variants are jobs, job, gone"
    );
    let field = at("jobs.after").unwrap_err().to_string();
    assert_eq!(
        field,
        "at reply.jobs: there is no field after; the fields are items, next"
    );
    let variant = at("Shown.items").unwrap_err().to_string();
    assert_eq!(
        variant,
        "at reply: there is no variant named Shown; the variants are jobs, job, gone"
    );
    let index = at("jobs.items.first").unwrap_err().to_string();
    assert_eq!(
        index,
        "at reply.jobs.items: expected an index, got the step first"
    );
    assert!(at("gone.since").is_err());
}
