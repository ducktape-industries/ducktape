use abi::section::schema::{HttpResponse, interface, returns};
use abi::section::tools::{Tool, Tools};
use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};
use serde_json::json;

use super::*;
use crate::tools::{Described, check, read, section};

#[derive(Debug, BorshSerialize, BorshDeserialize, BorshSchema)]
enum PollOp {
    Open { id: String, choices: Vec<String> },
    Close(u64),
    Vote,
}

#[derive(Debug, BorshSerialize, BorshDeserialize, BorshSchema)]
enum PollQuery {
    Poll { id: String },
    Polls,
}

#[derive(Debug, BorshSerialize, BorshDeserialize, BorshSchema)]
enum PollReply {
    Poll(Option<u64>),
}

fn tool(variant: &'static str, description: &'static str, example: Option<Vec<u8>>) -> Tool {
    Tool {
        variant,
        description,
        example,
        ..Tool::default()
    }
}

fn poll_queries() -> Vec<Tool> {
    vec![
        tool("Poll", "One poll by id.", None),
        tool("Polls", "", None),
    ]
}

fn poll_tools() -> Tools {
    let open = PollOp::Open {
        id: "lunch".into(),
        choices: vec!["noodles".into(), "rice".into()],
    };
    let ops = vec![
        tool(
            "Open",
            "Open a poll with its choices.",
            Some(abi::encode(&open)),
        ),
        tool(
            "Close",
            "Close a poll by number.",
            Some(abi::encode(&PollOp::Close(3))),
        ),
        tool("Vote", "Vote.", Some(abi::encode(&PollOp::Close(7)))),
    ];
    Tools {
        about: "Polls anyone opens and closes.",
        ops,
        queries: poll_queries(),
        ..Tools::default()
    }
}

fn poll() -> Interface {
    Interface::read(
        &borsh::to_vec(&interface::<PollOp, PollQuery, PollReply>(
            "poll",
            &[returns::<u64>("Open")],
            &[],
        ))
        .unwrap(),
    )
    .unwrap()
}

fn problems(section: serde_json::Value) -> Vec<String> {
    check(&poll(), &read(section.to_string().as_bytes()).unwrap())
}

#[test]
fn the_section_writes_each_example_as_json_and_each_return_as_its_shape() {
    let written = section(&poll(), &poll_tools()).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&written).unwrap();
    assert_eq!(
        value["ops"]["Open"],
        json!({
            "description": "Open a poll with its choices.",
            "example": { "open": { "id": "lunch", "choices": ["noodles", "rice"] } },
            "returns": { "returns": "u64", "types": {} },
        })
    );
    assert_eq!(value["ops"]["Close"]["example"], json!({ "close": 3 }));
    assert_eq!(value["queries"]["Polls"], json!({ "example": "polls" }));
    assert_eq!(
        check(&poll(), &read(&written).unwrap()),
        [
            "op Vote's example is a Close",
            "query Polls has no description",
        ]
    );
    assert_eq!(section(&poll(), &Tools::default()).unwrap(), b"{}");
}

#[test]
fn a_query_returns_the_reply_variant_its_tool_names() {
    let mut tools = poll_tools();
    tools.queries[0].reply = "Poll";
    let written = read(&section(&poll(), &tools).unwrap()).unwrap();
    assert_eq!(
        written.queries["Poll"].returns,
        Some(json!({ "returns": { "poll": { "option": "u64" } }, "types": {} }))
    );
}

#[test]
fn every_variant_left_out_or_unknown_or_without_a_description_is_a_problem() {
    let section = json!({
        "about": "Polls.",
        "ops": {
            "Open": { "description": " ", "example": { "open": { "id": "", "choices": [] } } },
            "Close": { "example": { "close": 1 } },
            "Shut": { "description": "Shut." },
        },
        "queries": {},
    });
    assert_eq!(
        problems(section),
        [
            "op Vote is not described",
            "op Close has no description",
            "op Open has no description",
            "op Shut is described, and the op has no variant Shut",
            "query Poll is not described",
            "query Polls is not described",
        ]
    );
    let silent = check(&poll(), &Described::default());
    assert_eq!(silent.len(), 6, "{silent:?}");
    let about = json!({
        "ops": {
            "Open": { "description": "Open.", "example": { "open": { "id": "", "choices": [] } } },
            "Close": { "description": "Close.", "example": { "close": "7" } },
            "Vote": { "description": "Vote.", "example": "vote" },
        },
        "queries": {
            "Poll": { "description": "One.", "example": { "poll": { "id": { "utf8": "x" } } } },
            "Polls": { "description": "All.", "example": "polls" },
        },
    });
    let left = problems(about);
    assert_eq!(left.len(), 2, "{left:?}");
    assert_eq!(left[0], "about says nothing of what the program is for");
    assert!(
        left[1].starts_with("query Poll's example does not encode"),
        "{left:?}"
    );
}

#[test]
fn a_section_is_read_by_the_keys_it_knows_and_refused_when_it_is_no_object() {
    let grown = json!({
        "about": "Polls.",
        "since": 3,
        "ops": { "Open": { "description": "Open.", "cost": 1 }, "Vote": {} },
    });
    let described = read(grown.to_string().as_bytes()).unwrap();
    assert_eq!(described.ops["Open"].description, "Open.");
    assert_eq!(described.ops["Vote"].description, "");
    assert!(described.queries.is_empty());
    assert_eq!(read(b"{}").unwrap(), Described::default());
    assert!(read(b"[]").is_err());
    assert!(read(br#"{"ops":{"Open":{"description":1}}}"#).is_err());
    assert!(read(br#"{"ops":{"Open":[]}}"#).is_err());
}

#[test]
fn one_variant_is_named_and_made_alone() {
    let poll = poll();
    let ops = crate::variants(&poll.schema, &poll.op);
    assert_eq!(ops, ["Open", "Close", "Vote"]);
    assert!(crate::variants(&poll.schema, "u64").is_empty());
    let made = |name: &str| crate::variant_example(&poll.schema, &poll.op, name).unwrap();
    assert_eq!(made("close"), Some(json!({ "close": 0 })));
    assert_eq!(made("vote"), Some(json!("vote")));
    assert_eq!(made("Close"), None);
    assert_eq!(made("shut"), None);
}

#[test]
fn a_network_schema_ask_is_one_of_seven_and_a_mixed_one_says_what_to_give() {
    use crate::discover::Ask;
    let some = |text: &str| Some(text.to_owned());
    let poll = || some("poll");
    assert_eq!(Ask::of(None, None, None, None, None, None), Ok(Ask::Roster));
    assert_eq!(
        Ask::of(None, None, None, Some(false), Some(false), None),
        Ok(Ask::Roster)
    );
    assert_eq!(
        Ask::of(poll(), None, None, None, None, None),
        Ok(Ask::Index("poll".into()))
    );
    assert_eq!(
        Ask::of(poll(), None, None, Some(true), None, None),
        Ok(Ask::Whole("poll".into()))
    );
    assert_eq!(
        Ask::of(poll(), some("Open"), None, None, None, None),
        Ok(Ask::Op("poll".into(), "Open".into()))
    );
    assert_eq!(
        Ask::of(poll(), None, some("Poll"), None, None, None),
        Ok(Ask::Query("poll".into(), "Poll".into()))
    );
    assert_eq!(
        Ask::of(poll(), None, None, None, Some(true), None),
        Ok(Ask::Guide("poll".into()))
    );
    assert_eq!(
        Ask::of(poll(), None, None, None, None, some("## Voting")),
        Ok(Ask::Heading("poll".into(), "## Voting".into()))
    );
    assert!(Ask::of(None, some("Open"), None, None, None, None).is_err());
    assert!(Ask::of(None, None, None, None, Some(true), None).is_err());
    assert!(Ask::of(poll(), some("Open"), None, Some(true), None, None).is_err());
    assert!(Ask::of(poll(), some("Open"), some("Poll"), None, None, None).is_err());
    assert_eq!(
        Ask::of(poll(), None, None, None, Some(true), some("## Voting")),
        Ok(Ask::Heading("poll".into(), "## Voting".into()))
    );
    assert!(
        Ask::of(
            poll(),
            None,
            None,
            Some(true),
            Some(true),
            some("## Voting")
        )
        .is_err()
    );
    assert!(Ask::of(poll(), some("Open"), None, None, None, some("## Voting")).is_err());
}

#[test]
fn a_guide_answers_its_headings_and_one_section_up_to_the_next_of_its_level() {
    use crate::discover::{Refusal, guide_headings, guide_section};
    let guide: &[u8] = b"# poll\n\nPolls anyone opens.\n\n## Voting\n\nVote once.\n\n```\n## not a heading\n```\n\n### Changing a vote\n\nVote again.\n\n## Closing\n\nThe opener closes it.\n";
    assert_eq!(
        guide_headings("poll", Some(guide)).unwrap(),
        json!({
            "program": "poll",
            "headings": ["# poll", "## Voting", "### Changing a vote", "## Closing"],
        })
    );
    let voting = guide_section("poll", Some(guide), "## Voting").unwrap();
    assert_eq!(voting["heading"], json!("## Voting"));
    assert_eq!(
        voting["text"],
        json!(
            "## Voting\n\nVote once.\n\n```\n## not a heading\n```\n\n### Changing a vote\n\nVote again."
        )
    );
    let closing = guide_section("poll", Some(guide), " ## Closing ").unwrap();
    assert_eq!(
        closing["text"],
        json!("## Closing\n\nThe opener closes it.")
    );
    let Err(Refusal::Asked(why)) = guide_section("poll", Some(guide), "## Tallies") else {
        panic!("a heading the guide lacks is refused")
    };
    assert_eq!(
        why,
        "program poll's guide has no heading \"## Tallies\"; its headings are # poll, ## Voting, ### Changing a vote, ## Closing"
    );
    let Err(Refusal::Asked(why)) = guide_headings("poll", None) else {
        panic!("a program whose code carries no guide says so")
    };
    assert_eq!(why, "program poll's code carries no guide");
    let Err(Refusal::Corrupt(_)) = guide_headings("poll", Some(&[0xff, 0xfe])) else {
        panic!("a guide that is no UTF-8 reads as corrupt")
    };
}

#[test]
fn the_index_and_an_unfolded_op_read_the_section_and_the_schema_together() {
    use crate::discover::{Refusal, Side, index, roster, unfold};
    let poll = poll();
    let told = read(&section(&poll, &poll_tools()).unwrap()).unwrap();
    let listed = index("poll", &poll, &told);
    assert_eq!(listed["about"], json!("Polls anyone opens and closes."));
    assert_eq!(
        listed["ops"]["open"],
        json!("Open a poll with its choices.")
    );
    assert_eq!(listed["queries"]["polls"], serde_json::Value::Null);
    assert!(listed.get("note").is_none(), "{listed}");
    let silent = index("poll", &poll, &Described::default());
    assert!(silent["note"].as_str().unwrap().contains("describes none"));

    let open = unfold("poll", &poll, &told, Side::Op, "open").unwrap();
    assert_eq!(
        open["example"],
        json!({ "open": { "id": "lunch", "choices": ["noodles", "rice"] } })
    );
    assert_eq!(open["returns"], json!("u64"));
    assert_eq!(
        open["shape"],
        json!({ "open": { "struct": { "id": "string", "choices": { "vec": "string" } } } })
    );
    let made = unfold("poll", &poll, &Described::default(), Side::Op, "close").unwrap();
    assert_eq!(made["example"], json!({ "close": 0 }));
    assert!(made.get("description").is_none(), "{made}");
    let Err(Refusal::Asked(why)) = unfold("poll", &poll, &told, Side::Query, "Open") else {
        panic!("a query poll lacks is refused")
    };
    assert_eq!(
        why,
        "program poll has no query Open; its queries are poll, polls"
    );

    let rows = roster(vec![
        ("poll".into(), Ok(told)),
        ("odd".into(), Err("no JSON".into())),
    ]);
    assert_eq!(
        rows,
        json!({ "programs": [
            { "program": "poll", "about": "Polls anyone opens and closes." },
            { "program": "odd", "unread": "no JSON" },
        ] })
    );
}

#[test]
fn an_http_answer_reads_as_its_status_headers_and_body() {
    #[derive(BorshSerialize, BorshSchema)]
    enum Fetch {
        Get(String),
    }
    let returning = [returns::<HttpResponse>("Get")];
    let schema = interface::<Fetch, (), ()>("fetch", &returning, &[]);
    let fetch = Interface::read(&abi::encode(&schema)).unwrap();
    let asked = abi::encode(&Fetch::Get("/".into()));
    let answer = |body: &[u8]| {
        let response = abi::role::halo::http::Response {
            status: 200,
            headers: vec![("content-type".into(), "text/plain".into())],
            body: body.to_vec(),
        };
        fetch.returned("fetch", &asked, &abi::encode(&response))
    };
    assert_eq!(answer(br#"{"a":1}"#)["body"], json!({ "a": 1 }));
    assert_eq!(answer(b"plain")["body_as"], json!("text"));
    assert_eq!(answer(&[0xff])["body"], json!("ff"));
    let broken = fetch.returned("fetch", &asked, b"no");
    assert_eq!(broken["len"], json!(2));
    assert!(broken.get("returned").is_none(), "{broken}");
    assert!(
        broken["unread"]
            .as_str()
            .unwrap()
            .starts_with("the answer is no HTTP response")
    );
}

#[test]
fn a_type_a_program_names_http_response_reads_as_its_own_fields() {
    #[derive(BorshSerialize, BorshSchema)]
    enum Fetch {
        Head(String),
        Whole(String),
    }
    #[derive(BorshSerialize, BorshSchema)]
    struct HttpResponse {
        status: u16,
    }
    let returning = [
        returns::<HttpResponse>("Head"),
        returns::<abi::section::schema::HttpResponse>("Whole"),
    ];
    let schema = interface::<Fetch, (), ()>("fetch", &returning, &[]);
    let fetch = Interface::read(&abi::encode(&schema)).unwrap();
    let head = abi::encode(&Fetch::Head("/".into()));
    let read = fetch.returned("fetch", &head, &abi::encode(&HttpResponse { status: 204 }));
    assert_eq!(read["returned"], json!({ "status": 204 }));
    let whole = abi::encode(&Fetch::Whole("/".into()));
    let response = abi::role::halo::http::Response {
        status: 200,
        headers: Vec::new(),
        body: b"plain".to_vec(),
    };
    let read = fetch.returned("fetch", &whole, &abi::encode(&response));
    assert_eq!(read["body"], json!("plain"));
}

#[test]
fn an_unfolded_variant_is_asked_and_answered_in_snake_case_over_a_section_packed_before_it() {
    use crate::discover::{Refusal, Side, index, unfold};
    let poll = poll();
    let packed = json!({
        "about": "Polls.",
        "ops": { "Open": {
            "description": "Open.",
            "example": { "Open": { "id": "x", "choices": [] } },
        } },
        "queries": { "Poll": {
            "description": "One.",
            "returns": { "returns": { "Poll": { "option": "u64" } }, "types": {} },
        } },
    });
    let told = read(packed.to_string().as_bytes()).unwrap();
    assert_eq!(index("poll", &poll, &told)["ops"]["open"], json!("Open."));
    let open = unfold("poll", &poll, &told, Side::Op, "open").unwrap();
    assert_eq!(open["op"], json!("open"));
    assert_eq!(
        open["example"],
        json!({ "open": { "id": "x", "choices": [] } })
    );
    assert_eq!(
        open["shape"],
        json!({ "open": { "struct": { "id": "string", "choices": { "vec": "string" } } } })
    );
    let Err(Refusal::Asked(rust)) = unfold("poll", &poll, &told, Side::Op, "Open") else {
        panic!("an op asked by its Rust name is refused")
    };
    assert_eq!(
        rust,
        "program poll has no op Open; its ops are open, close, vote"
    );
    let asked = unfold("poll", &poll, &told, Side::Query, "poll").unwrap();
    assert_eq!(asked["returns"], json!({ "poll": { "option": "u64" } }));
    let Err(Refusal::Asked(why)) = unfold("poll", &poll, &told, Side::Query, "open") else {
        panic!("a query poll lacks is refused")
    };
    assert_eq!(
        why,
        "in program poll, open is an op, not a query: it is sent, not asked"
    );
    let Err(Refusal::Asked(why)) = unfold("poll", &poll, &told, Side::Op, "polls") else {
        panic!("an op poll lacks is refused")
    };
    assert_eq!(
        why,
        "in program poll, polls is a query, not an op: it is asked, not sent"
    );
}

#[test]
fn an_op_asked_as_a_query_and_a_query_sent_as_an_op_are_told_which_they_are() {
    let poll = poll();
    let sent = poll.encode_query(&json!({ "close": 3 })).unwrap_err();
    assert_eq!(
        sent.to_string(),
        "at query: close is an op, not a query: it is sent, not asked"
    );
    let asked = poll.encode_op(&json!({ "polls": {} })).unwrap_err();
    assert_eq!(
        asked.to_string(),
        "at op: polls is a query, not an op: it is asked, not sent"
    );
    let unknown = poll.encode_op(&json!({ "shut": 3 })).unwrap_err();
    assert_eq!(
        unknown.to_string(),
        "at op: there is no variant named shut; the variants are open, close, vote"
    );
}

#[derive(Debug, BorshSerialize, BorshDeserialize, BorshSchema)]
enum LampOp {
    Switch(u64),
    On(u64),
}

#[test]
fn a_deprecated_variant_carries_its_note_and_no_example_and_leaves_the_index() {
    let mut on = tool("On", "Turn a lamp on.", None);
    on.deprecated = Some("Switch toggles a lamp now.");
    let switch = tool(
        "Switch",
        "Switch a lamp.",
        Some(abi::encode(&LampOp::Switch(1))),
    );
    let tools = Tools {
        about: "Lamps anyone switches.",
        ops: vec![switch, on],
        queries: poll_queries(),
        ..Tools::default()
    };
    let schema = interface::<LampOp, PollQuery, PollReply>("lamp", &[], &[]);
    let lamp = Interface::read(&abi::encode(&schema)).unwrap();
    let written = read(&section(&lamp, &tools).unwrap()).unwrap();
    let on = &written.ops["On"];
    assert_eq!(on.deprecated.as_deref(), Some("Switch toggles a lamp now."));
    assert_eq!(on.example, None);
    let problems = check(&lamp, &written);
    assert!(
        !problems.iter().any(|problem| problem.contains("On")),
        "{problems:?}"
    );
    let index = crate::discover::index("lamp", &lamp, &written);
    assert_eq!(index["ops"], json!({ "switch": "Switch a lamp." }));
    let unfolded =
        crate::discover::unfold("lamp", &lamp, &written, crate::discover::Side::Op, "on").unwrap();
    assert_eq!(unfolded["deprecated"], json!("Switch toggles a lamp now."));
    assert!(unfolded.get("example").is_none());
}

#[derive(Debug, BorshSerialize, BorshDeserialize, BorshSchema)]
enum RefOp {
    Point {
        name: Vec<u8>,
        digest: [u8; 4],
        pack: Vec<u8>,
    },
}

#[test]
fn an_example_shows_bytes_that_are_text_as_that_text_and_a_digest_as_hex() {
    let point = RefOp::Point {
        name: b"refs/heads/dev".to_vec(),
        digest: *b"dev!",
        pack: vec![0, 1],
    };
    let tools = Tools {
        about: "Names of commits.",
        ops: vec![tool("Point", "Point a name.", Some(abi::encode(&point)))],
        queries: poll_queries(),
        ..Tools::default()
    };
    let schema = interface::<RefOp, PollQuery, PollReply>("refs", &[], &[]);
    let refs = Interface::read(&abi::encode(&schema)).unwrap();
    let written = read(&section(&refs, &tools).unwrap()).unwrap();
    let side = crate::discover::Side::Op;
    let unfolded = crate::discover::unfold("refs", &refs, &written, side, "point").unwrap();
    let example = json!({
        "point": { "name": { "utf8": "refs/heads/dev" }, "digest": "64657621", "pack": "0001" }
    });
    assert_eq!(unfolded["example"], example);
    assert_eq!(refs.encode_op(&example).unwrap(), abi::encode(&point));
}
