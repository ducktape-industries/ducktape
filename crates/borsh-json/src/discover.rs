//! A program's ops and queries as an agent finds and uses them, whichever harness asks: the
//! programs that run, one program's index, one op or query unfolded, or every shape at once; and
//! the words and inputs of the tools that answer them, so every harness says the same.
use std::collections::BTreeMap;

use borsh::schema::{BorshSchemaContainer, Declaration};
use serde_json::{Map, Value, json};

use crate::decode::decode_editable;
use crate::encode::encode_packed;
use crate::tools::{Described, Told};
use crate::{
    Fault, Interface, Kind, Variants, kind, named, shape, spelled, variant_example, variant_named,
    variant_shape, variants,
};

pub const SCHEMA: &str = "network_schema";
pub const QUERY: &str = "network_query";
pub const CALL: &str = "network_call";

pub const SCHEMA_DESCRIPTION: &str = "Everything this network can do is a program it runs, so look here before saying something is missing or has to be installed: with no program it lists every program and what it is for. What a program's ops and queries are and how to write them, from the code it runs. With no program: every program that runs, each with what it is for (`about`). With a program alone: its index, `about` and each op and query by name with what it does. With a program and an `op` (or a `query`), a variant's name: what it does (`description`), an `example` to edit and send with network_call (or network_query), its `shape`, the shape of what it `returns` (what network_call reads an op's output as, a query's reply), and each type those name under `types`. With `whole`: every shape of the program at once (`op`, `query`, `reply`, `returns` and `types`). With `guide`: the headings of the guide the program's code carries, its manual. With a `heading` of it: that section of the guide, from the heading to the next of its level or a higher one. A shape is a type name; \"null\"; \"bool\"; \"string\"; an integer type such as \"u64\", written as a JSON number (u128 and i128 as decimal strings); \"hex\", bytes as hex ({\"hex\": N}: exactly N bytes), which an op or a query may also write as {\"utf8\": text} for bytes that are text (a reply always reads as hex); {\"option\": shape}, null or the value; {\"vec\": shape}, an array (with \"len\", exactly that many), and a map is a vec of [key, value] tuples; {\"tuple\": [shapes]}, an array; {\"struct\": {field: shape}}, an object, where a field that is an option may be left out, and so may a struct of nothing but fields that may; {\"enum\": {variant: shape}}, one variant by its name in snake_case, written \"variant\" when its shape is null or one that may be left out, and {\"variant\": value} otherwise.";

pub const QUERY_DESCRIPTION: &str = "Ask a program a query, written in the query shape network_schema gives for it (network_schema with the program and the query's name gives an example to edit), and read its reply in its reply shape. A query changes nothing. An answer that does not read as the program's reply comes back as `unread`, why it does not, with its length in bytes (`len`) and their `sha256`, never the bytes themselves.";

pub const CALL_DESCRIPTION: &str = "How you act on the network: whatever a program offers, is one op sent here. Send a program an op, written in the op shape network_schema gives for it (network_schema with the program and the op's name gives an example to edit), as your own account. The op is yours: the program applies it where it allows your account and refuses it otherwise, with its reason. The output of an op that returns an HTTP response comes back as the answer's `status`, `headers` and `body`: JSON where the body parses as JSON, else text where it is UTF-8, else hex, as `body_as` says. Any other output comes back in `returned` as JSON in the shape network_schema's `returns` gives for the op; output that does not read so comes back as `unread`, why it does not, with its length in bytes (`len`) and their `sha256`, never the bytes themselves.";

fn object(properties: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": properties, "required": required })
}

pub fn program_input() -> Value {
    json!({ "type": "string", "description": "a program id" })
}

pub fn schema_input() -> Value {
    object(
        json!({
            "program": {
                "type": "string",
                "description": "a program id; omitted, every program that runs"
            },
            "op": {
                "type": "string",
                "description": "one op of the program, by its variant's name"
            },
            "query": {
                "type": "string",
                "description": "one query of the program, by its variant's name"
            },
            "whole": {
                "type": "boolean",
                "description": "every shape of the program at once"
            },
            "guide": {
                "type": "boolean",
                "description": "the headings of the program's guide, the manual its code carries"
            },
            "heading": {
                "type": "string",
                "description": "one heading of the program's guide, as guide lists it, like \"## Heading\": that section of it"
            },
        }),
        &[],
    )
}

pub fn query_input() -> Value {
    object(
        json!({
            "program": program_input(),
            "query": { "description": "the query, in the program's query shape" },
        }),
        &["program", "query"],
    )
}

pub fn call_input() -> Value {
    object(
        json!({
            "program": program_input(),
            "op": { "description": "the op, in the program's op shape" },
        }),
        &["program", "op"],
    )
}

// What a network_schema call asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    Roster,
    Index(String),
    Whole(String),
    Op(String, String),
    Query(String, String),
    Guide(String),
    Heading(String, String),
}

impl Ask {
    pub fn of(
        program: Option<String>,
        op: Option<String>,
        query: Option<String>,
        whole: Option<bool>,
        guide: Option<bool>,
        heading: Option<String>,
    ) -> Result<Ask, String> {
        let whole = whole == Some(true);
        let guide = guide == Some(true);
        let Some(program) = program else {
            let names_a_part =
                op.is_some() || query.is_some() || whole || guide || heading.is_some();
            return match names_a_part {
                true => Err(
                    "op, query, whole, guide and heading tell of one program: give its program too"
                        .into(),
                ),
                false => Ok(Ask::Roster),
            };
        };
        match (op, query, whole, guide, heading) {
            (None, None, false, false, None) => Ok(Ask::Index(program)),
            (None, None, true, false, None) => Ok(Ask::Whole(program)),
            (Some(op), None, false, false, None) => Ok(Ask::Op(program, op)),
            (None, Some(query), false, false, None) => Ok(Ask::Query(program, query)),
            (None, None, false, true, None) => Ok(Ask::Guide(program)),
            (None, None, false, false, Some(heading)) => Ok(Ask::Heading(program, heading)),
            _ => Err("network_schema gives a program's index, one op, one query, the whole program, its guide's headings or one section of its guide: give at most one of op, query, whole, guide and heading".into()),
        }
    }
}

// Why an answer could not be given: what was asked does not exist, or the code's sections do not
// read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Asked(String),
    Corrupt(String),
}

fn corrupt(fault: Fault) -> Refusal {
    Refusal::Corrupt(fault.to_string())
}

fn said(text: &str) -> Value {
    match text.trim().is_empty() {
        true => Value::Null,
        false => json!(text),
    }
}

// Every program that runs, each with what its code says it is for, or why that does not read.
pub fn roster(programs: Vec<(String, Result<Described, String>)>) -> Value {
    let listed: Vec<Value> = programs
        .into_iter()
        .map(|(program, told)| match told {
            Ok(told) => json!({ "program": program, "about": said(&told.about) }),
            Err(why) => json!({ "program": program, "unread": why }),
        })
        .collect();
    json!({ "programs": listed })
}

struct GuideHeading<'a> {
    at: usize,
    level: usize,
    line: &'a str,
}

fn guide_text<'a>(program: &str, guide: Option<&'a [u8]>) -> Result<&'a str, Refusal> {
    let guide = guide
        .ok_or_else(|| Refusal::Asked(format!("program {program}'s code carries no guide")))?;
    std::str::from_utf8(guide)
        .map_err(|_| Refusal::Corrupt(format!("program {program}'s guide is no UTF-8 text")))
}

fn guide_headings_in(guide: &str) -> Vec<GuideHeading<'_>> {
    let mut fenced = false;
    let mut at = 0;
    let mut found = Vec::new();
    for whole_line in guide.split_inclusive('\n') {
        let start = at;
        at += whole_line.len();
        let line = whole_line.trim_end();
        let indented = line.trim_start();
        let is_fence = indented.starts_with("```") || indented.starts_with("~~~");
        if is_fence {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let level = line.bytes().take_while(|byte| *byte == b'#').count();
        let is_heading = (1..=6).contains(&level) && line[level..].starts_with(' ');
        if is_heading {
            found.push(GuideHeading {
                at: start,
                level,
                line,
            });
        }
    }
    found
}

pub fn guide_headings(program: &str, guide: Option<&[u8]>) -> Result<Value, Refusal> {
    let text = guide_text(program, guide)?;
    let headings: Vec<&str> = guide_headings_in(text)
        .into_iter()
        .map(|heading| heading.line)
        .collect();
    Ok(json!({ "program": program, "headings": headings }))
}

pub fn guide_section(program: &str, guide: Option<&[u8]>, asked: &str) -> Result<Value, Refusal> {
    let text = guide_text(program, guide)?;
    let headings = guide_headings_in(text);
    let asked = asked.trim();
    let Some(place) = headings.iter().position(|heading| heading.line == asked) else {
        let listed: Vec<&str> = headings.iter().map(|heading| heading.line).collect();
        return Err(Refusal::Asked(format!(
            "program {program}'s guide has no heading {asked:?}; its headings are {}",
            listed.join(", ")
        )));
    };
    let opened = &headings[place];
    let end = headings[place + 1..]
        .iter()
        .find(|next| next.level <= opened.level)
        .map_or(text.len(), |next| next.at);
    Ok(json!({
        "program": program,
        "heading": opened.line,
        "text": text[opened.at..end].trim_end(),
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Op,
    Query,
}

impl Side {
    pub(crate) fn other(self) -> Side {
        match self {
            Side::Op => Side::Query,
            Side::Query => Side::Op,
        }
    }

    pub(crate) fn not_the_other(self, name: &str) -> String {
        match self {
            Side::Op => format!("{name} is an op, not a query: it is sent, not asked"),
            Side::Query => format!("{name} is a query, not an op: it is asked, not sent"),
        }
    }

    pub(crate) fn word(self) -> &'static str {
        match self {
            Side::Op => "op",
            Side::Query => "query",
        }
    }

    fn plural(self) -> &'static str {
        match self {
            Side::Op => "ops",
            Side::Query => "queries",
        }
    }

    pub(crate) fn declaration(self, interface: &Interface) -> &str {
        match self {
            Side::Op => &interface.op,
            Side::Query => &interface.query,
        }
    }

    fn told(self, described: &Described) -> &BTreeMap<String, Told> {
        match self {
            Side::Op => &described.ops,
            Side::Query => &described.queries,
        }
    }
}

// A program's index: what it is for, and each op and query by name with what it does, null where
// its code says nothing of one; a deprecated one is left out.
pub fn index(program: &str, interface: &Interface, told: &Described) -> Value {
    let listed = |side: Side| {
        let group = side.told(told);
        let each = variants(&interface.schema, side.declaration(interface))
            .into_iter()
            .filter(|name| group.get(name).is_none_or(|one| one.deprecated.is_none()))
            .map(|name| {
                let description = group
                    .get(&name)
                    .map_or(Value::Null, |one| said(&one.description));
                (spelled(&name), description)
            });
        Value::Object(each.collect())
    };
    let mut index = json!({
        "program": program,
        "about": said(&told.about),
        "ops": listed(Side::Op),
        "queries": listed(Side::Query),
    });
    if told.ops.is_empty() && told.queries.is_empty() {
        index["note"] = json!(format!(
            "program {program}'s code describes none of its ops and queries; network_schema with one of them still gives its shape and an example made from it"
        ));
    }
    index
}

// One op or query: what it does, an example (the code's own, else one made from its shape), its
// shape, the shape of what it returns, and each type those name.
pub fn unfold(
    program: &str,
    interface: &Interface,
    told: &Described,
    side: Side,
    name: &str,
) -> Result<Value, Refusal> {
    let schema = &interface.schema;
    let declaration = side.declaration(interface);
    let Some(variant) = variant_named(schema, declaration, name) else {
        let other = side.other();
        if variant_named(schema, other.declaration(interface), name).is_some() {
            return Err(Refusal::Asked(format!(
                "in program {program}, {}",
                other.not_the_other(name)
            )));
        }
        let known: Vec<String> = variants(schema, declaration)
            .iter()
            .map(String::as_str)
            .map(spelled)
            .collect();
        return Err(Refusal::Asked(format!(
            "program {program} has no {} {name}; its {} are {}",
            side.word(),
            side.plural(),
            known.join(", ")
        )));
    };
    let told = side.told(told).get(&variant);
    let (shape, mut types) = apart(variant_shape(schema, declaration, name).map_err(corrupt)?);
    let mut answer = Map::new();
    answer.insert("program".into(), json!(program));
    answer.insert(side.word().into(), json!(spelled(&variant)));
    if let Some(told) = told.filter(|told| !told.description.trim().is_empty()) {
        answer.insert("description".into(), json!(told.description));
    }
    let deprecated = told.and_then(|told| told.deprecated.as_deref());
    if let Some(note) = deprecated {
        answer.insert("deprecated".into(), json!(note));
    }
    let example = match told.and_then(|told| told.example.clone()) {
        Some(example) => Some(respelled(schema, declaration, side.word(), example)),
        None if deprecated.is_some() => None,
        None => variant_example(schema, declaration, name).map_err(corrupt)?,
    };
    if let Some(example) = example {
        answer.insert("example".into(), example);
    }
    answer.insert("shape".into(), shape);
    let returns = match side {
        Side::Op => returned_by(interface, &variant)?,
        Side::Query => told
            .and_then(|told| told.returns.clone())
            .map(|stored| reshaped(interface, stored)),
    };
    if let Some(returns) = returns {
        let (returns, reached) = apart(returns);
        types.extend(reached);
        answer.insert("returns".into(), returns);
    }
    answer.insert("types".into(), Value::Object(types));
    Ok(Value::Object(answer))
}

fn respelled(
    schema: &BorshSchemaContainer,
    declaration: &str,
    root: &str,
    example: Value,
) -> Value {
    let read = encode_packed(schema, declaration, root, &example)
        .and_then(|bytes| decode_editable(schema, declaration, root, &bytes));
    read.unwrap_or(example)
}

fn reshaped(interface: &Interface, stored: Value) -> Value {
    let named = match &stored["returns"] {
        Value::String(name) => Some(name.clone()),
        Value::Object(one) if one.len() == 1 => one.keys().next().cloned(),
        _ => None,
    };
    let fresh = named.and_then(|name| {
        let Ok(Kind::Enum { variants, .. }) = kind(&interface.schema, &interface.reply) else {
            return None;
        };
        let (_, variant, _) = packed(variants, &name)?;
        variant_shape(&interface.schema, &interface.reply, &spelled(variant)).ok()
    });
    fresh.unwrap_or(stored)
}

pub(crate) fn packed<'v>(
    variants: &'v Variants,
    given: &str,
) -> Option<&'v (i64, String, Declaration)> {
    named(variants, given).or_else(|| variants.iter().find(|(_, name, _)| name == given))
}

fn returned_by(interface: &Interface, op: &str) -> Result<Option<Value>, Refusal> {
    let declared = interface
        .returns
        .iter()
        .flatten()
        .find(|(returning, _)| returning == op);
    let Some((_, of)) = declared else {
        return Ok(None);
    };
    let shaped = shape(&interface.schema, &[("returns", of.as_str())], None).map_err(corrupt)?;
    Ok(Some(shaped))
}

// A shape written as `{"returns": shape, "types": {..}}`, as its shape and its types.
fn apart(shaped: Value) -> (Value, Map<String, Value>) {
    match shaped {
        Value::Object(mut parts) if parts.contains_key("returns") => {
            let types = match parts.remove("types") {
                Some(Value::Object(types)) => types,
                _ => Map::new(),
            };
            (parts.remove("returns").unwrap_or_default(), types)
        }
        other => (other, Map::new()),
    }
}

pub fn whole(program: &str, interface: &Interface) -> Result<Value, Refusal> {
    let mut shape = interface.shape().map_err(corrupt)?;
    shape["program"] = json!(program);
    Ok(shape)
}

pub fn replied(interface: &Interface, answer: &[u8]) -> Value {
    match interface.decode_reply(answer) {
        Ok(reply) => json!({ "reply": reply }),
        Err(fault) => crate::interface::unread_bytes(answer, &fault.to_string()),
    }
}
