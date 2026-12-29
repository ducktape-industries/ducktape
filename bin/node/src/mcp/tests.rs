use std::cell::RefCell;
use std::collections::BTreeMap;

use abi::{BlobId, Outcome, Refusal};
use borsh_json::Interface;
use borsh_json::discover;
use borsh_json::tools::{Described, Told};
use noded::wire::TxEnd;
use serde_json::{Value, json};

use super::{Landed, Network, serve};
use crate::json::Code;
use crate::told::Codes;

#[derive(borsh::BorshSchema)]
#[allow(dead_code)]
struct Roots {
    op: Op,
    query: Ask,
    reply: Answer,
    returns: Returns,
}

#[derive(borsh::BorshSchema, borsh::BorshSerialize)]
#[allow(dead_code)]
enum Op {
    Count { by: u64 },
    Reset,
}

#[derive(borsh::BorshSchema, borsh::BorshSerialize)]
#[allow(dead_code)]
enum Ask {
    Total,
}

#[derive(borsh::BorshSchema, borsh::BorshSerialize)]
#[allow(dead_code)]
enum Answer {
    Total(u64),
}

#[derive(borsh::BorshSchema)]
#[allow(dead_code, non_snake_case)]
struct Returns {
    Count: u64,
}

const WHOM: &str = "You act as account 7.";
const COUNTER: &str = "counts what it is told";
const COUNT: &str = "add by to the count";
const GUIDE: &str = "# counter\n\nCounts what it is told.\n\n## Counting\n\nSend count with by.\n\n## Resetting\n\nOnly its owner resets it.\n";

fn code() -> Code {
    let schema = borsh::schema::BorshSchemaContainer::for_type::<Roots>();
    let told = Told {
        description: COUNT.into(),
        example: Some(json!({ "count": { "by": 1 } })),
        returns: None,
        deprecated: None,
    };
    let described = Described {
        about: COUNTER.into(),
        ops: BTreeMap::from([("Count".to_owned(), told)]),
        queries: BTreeMap::new(),
    };
    Code {
        interface: Interface::read(&abi::encode(&schema)).map_err(|fault| fault.to_string()),
        told: Ok(described),
    }
}

mod files {
    use std::collections::BTreeMap;

    use abi::BlobId;
    use abi::section::schema::{interface, returns};
    use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};
    use borsh_json::Interface;
    use borsh_json::tools::Described;

    use crate::json::Code;

    pub const PROGRAM: &str = "ducktape-industries/files";

    #[derive(Debug, PartialEq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Op {
        Commit {
            base: Option<BlobId>,
            message: String,
            changes: Vec<Change>,
        },
    }

    #[derive(Debug, PartialEq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Change {
        Put {
            path: String,
            exec: bool,
            meta: BTreeMap<String, String>,
            content: Content,
        },
    }

    #[derive(Debug, PartialEq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Content {
        Chunks { size: u64, chunks: Vec<BlobId> },
    }

    #[derive(Debug, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Query {
        Head,
        Stat {
            path: String,
            at: Option<BlobId>,
        },
        Read {
            path: String,
            at: Option<BlobId>,
            offset: u64,
            len: u64,
        },
    }

    #[derive(BorshSerialize, BorshSchema)]
    pub struct Head {
        pub id: BlobId,
    }

    #[derive(BorshSerialize, BorshSchema)]
    pub struct Entry {
        pub node: Node,
        pub meta: BTreeMap<String, String>,
    }

    #[derive(BorshSerialize, BorshSchema)]
    pub enum Node {
        File { file: BlobId, size: u64, exec: bool },
    }

    #[derive(BorshSerialize, BorshSchema)]
    pub enum Reply {
        Head(Option<Head>),
        Stat {
            snapshot: Option<BlobId>,
            entry: Option<Entry>,
        },
        Contents {
            snapshot: BlobId,
            size: u64,
            offset: u64,
            bytes: Vec<u8>,
            eof: bool,
        },
    }

    pub fn code() -> Code {
        let returning = [returns::<BlobId>("Commit")];
        let schema = interface::<Op, Query, Reply>(PROGRAM, &returning, &[]);
        Code {
            interface: Interface::read(&abi::encode(&schema)).map_err(|fault| fault.to_string()),
            told: Ok(Described::default()),
        }
    }

    pub fn answered(query: Query) -> Reply {
        match query {
            Query::Head => Reply::Head(None),
            Query::Stat { at, path } => Reply::Stat {
                snapshot: at,
                entry: (path == "/shared/kept").then(|| Entry {
                    node: Node::File {
                        file: BlobId::Sha256([4; 32]),
                        size: 1,
                        exec: true,
                    },
                    meta: BTreeMap::from([("by".to_owned(), "hand".to_owned())]),
                }),
            },
            Query::Read { .. } => Reply::Contents {
                snapshot: BlobId::Sha256([3; 32]),
                size: 5,
                offset: 0,
                bytes: b"hello".to_vec(),
                eof: true,
            },
        }
    }
}

#[derive(Default)]
struct Fake {
    sent: RefCell<Vec<(String, Vec<u8>)>>,
    put: RefCell<Vec<(String, Vec<Vec<u8>>)>>,
    goes_on: bool,
}

impl Codes for Fake {
    async fn running(
        &self,
        only: Option<&str>,
    ) -> Result<Vec<(String, Result<Code, String>)>, String> {
        if only == Some(files::PROGRAM) {
            return Ok(vec![(files::PROGRAM.to_owned(), Ok(files::code()))]);
        }
        let all = vec![
            ("counter".to_owned(), Ok(code())),
            (
                "broken".to_owned(),
                Err("its code does not read".to_owned()),
            ),
        ];
        Ok(all
            .into_iter()
            .filter(|(program, _)| only.is_none_or(|only| program.as_str() == only))
            .collect())
    }

    async fn guide(&self, program: &str) -> Result<Option<Vec<u8>>, String> {
        match program {
            "counter" => Ok(Some(GUIDE.as_bytes().to_vec())),
            "broken" => Ok(None),
            other => Err(format!("no program named {other} runs on this network")),
        }
    }
}

impl Network for Fake {
    async fn whom(&self) -> String {
        WHOM.into()
    }

    async fn query(&self, program: &str, request: Vec<u8>) -> Result<Vec<u8>, String> {
        match program {
            "counter" => Ok(abi::encode(&Answer::Total(7))),
            files::PROGRAM => Ok(abi::encode(&files::answered(
                abi::decode(&request).unwrap(),
            ))),
            other => panic!("{other} was asked"),
        }
    }

    async fn send(&self, program: &str, payload: Vec<u8>) -> Result<Landed, String> {
        self.sent
            .borrow_mut()
            .push((program.to_owned(), payload.clone()));
        let refused = payload == abi::encode(&Op::Reset);
        let outcome = match (program, refused) {
            (_, true) => Outcome::Rejected(Refusal::new("unauthorized", "not yours")),
            (files::PROGRAM, false) => Outcome::Applied {
                output: abi::encode(&BlobId::Sha256([9; 32])),
            },
            (_, false) => Outcome::Applied {
                output: abi::encode(&5u64),
            },
        };
        Ok(Landed {
            id: "0a".to_owned(),
            height: 4,
            outcome,
            end: self.goes_on.then_some(TxEnd::Waits),
        })
    }

    async fn ended(&self, id: &str, said: String) -> Result<Value, String> {
        Ok(json!({ "id": id, "under_way": said }))
    }

    async fn put(&self, kind: &str, bodies: Vec<Vec<u8>>) -> Result<Vec<BlobId>, String> {
        let ids = (0..bodies.len())
            .map(|at| BlobId::Sha256([at as u8 + 1; 32]))
            .collect();
        self.put.borrow_mut().push((kind.to_owned(), bodies));
        Ok(ids)
    }
}

fn session(fake: &Fake, messages: &[Value]) -> Vec<Value> {
    let input: String = messages
        .iter()
        .map(|message| format!("{message}\n"))
        .collect();
    exchanged(fake, &input)
}

fn exchanged(fake: &Fake, input: &str) -> Vec<Value> {
    let mut output = Vec::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime
        .block_on(serve(fake, input.as_bytes(), &mut output))
        .unwrap();
    String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn answer(answers: &[Value], id: u64) -> &Value {
    answers
        .iter()
        .find(|answer| answer["id"] == json!(id))
        .unwrap_or_else(|| panic!("no answer to {id} in {answers:?}"))
}

fn calling(id: u64, name: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    })
}

fn told(answers: &[Value], id: u64) -> Value {
    let result = &answer(answers, id)["result"];
    assert_eq!(result.get("isError"), None, "{result}");
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

fn refused(answers: &[Value], id: u64) -> String {
    let result = &answer(answers, id)["result"];
    assert_eq!(result["isError"], json!(true), "{result}");
    result["content"][0]["text"].as_str().unwrap().to_owned()
}

#[test]
fn a_session_initializes_lists_its_tools_and_answers_each_network_tool() {
    let fake = Fake::default();
    let answers = session(
        &fake,
        &[
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } } }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
            calling(3, "network_schema", json!({})),
            calling(
                4,
                "network_schema",
                json!({ "program": "counter", "op": "count" }),
            ),
            calling(
                5,
                "network_query",
                json!({ "program": "counter", "query": "total" }),
            ),
            calling(
                6,
                "network_call",
                json!({ "program": "counter", "op": { "count": { "by": 2 } } }),
            ),
            json!({ "jsonrpc": "2.0", "id": 7, "method": "ping" }),
        ],
    );
    assert_eq!(
        answers.len(),
        7,
        "a notification takes no answer: {answers:?}"
    );

    let initialized = &answer(&answers, 1)["result"];
    assert_eq!(initialized["protocolVersion"], json!("2025-03-26"));
    assert_eq!(initialized["instructions"], json!(WHOM));
    assert_eq!(initialized["serverInfo"]["name"], json!("ducktape"));
    assert_eq!(
        initialized["capabilities"]["tools"],
        json!({ "listChanged": false })
    );

    let listed = answer(&answers, 2)["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = listed
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "network_schema",
            "network_query",
            "network_call",
            "network_ended",
            "files_read",
            "files_write"
        ]
    );
    assert_eq!(listed[2]["description"], json!(discover::CALL_DESCRIPTION));
    assert_eq!(listed[2]["inputSchema"], discover::call_input());
    assert_eq!(listed[0]["inputSchema"], discover::schema_input());

    assert_eq!(
        told(&answers, 3),
        json!({ "programs": [
            { "program": "counter", "about": COUNTER },
            { "program": "broken", "unread": "its code does not read" },
        ] })
    );
    let unfolded = told(&answers, 4);
    assert_eq!(unfolded["description"], json!(COUNT));
    assert_eq!(unfolded["example"], json!({ "count": { "by": 1 } }));
    assert_eq!(told(&answers, 5), json!({ "reply": { "total": 7 } }));
    assert_eq!(
        told(&answers, 6),
        json!({ "ok": true, "returned": 5, "landed": 4 })
    );
    assert_eq!(
        *fake.sent.borrow(),
        vec![("counter".to_owned(), abi::encode(&Op::Count { by: 2 }))]
    );
    assert_eq!(answer(&answers, 7)["result"], json!({}));
}

#[test]
fn a_programs_guide_answers_its_headings_and_one_section_and_a_missing_one_is_refused() {
    let fake = Fake::default();
    let answers = session(
        &fake,
        &[
            calling(
                1,
                "network_schema",
                json!({ "program": "counter", "guide": true }),
            ),
            calling(
                2,
                "network_schema",
                json!({ "program": "counter", "heading": "## Counting" }),
            ),
            calling(
                3,
                "network_schema",
                json!({ "program": "broken", "guide": true }),
            ),
            calling(
                4,
                "network_schema",
                json!({ "program": "counter", "heading": "## Shouting" }),
            ),
            calling(
                5,
                "network_schema",
                json!({ "program": "nobody", "guide": true }),
            ),
        ],
    );
    assert_eq!(
        told(&answers, 1),
        json!({ "program": "counter", "headings": ["# counter", "## Counting", "## Resetting"] })
    );
    assert_eq!(
        told(&answers, 2),
        json!({ "program": "counter", "heading": "## Counting", "text": "## Counting\n\nSend count with by." })
    );
    let none = refused(&answers, 3);
    assert!(none.contains("guide"), "{none}");
    let unheaded = refused(&answers, 4);
    assert!(unheaded.contains("## Shouting"), "{unheaded}");
    assert_eq!(
        refused(&answers, 5),
        "no program named nobody runs on this network"
    );
}

#[test]
fn a_refused_encode_or_a_rejected_op_is_a_tool_error_and_a_bad_message_a_protocol_one() {
    let fake = Fake::default();
    let answers = session(
        &fake,
        &[
            calling(
                1,
                "network_call",
                json!({ "program": "counter", "op": { "count": { "by": "two" } } }),
            ),
            calling(
                2,
                "network_call",
                json!({ "program": "counter", "op": "reset" }),
            ),
            calling(
                3,
                "network_schema",
                json!({ "program": "counter", "op": "shout" }),
            ),
            calling(4, "network_schema", json!({ "program": "nobody" })),
            calling(5, "chat_post", json!({})),
            json!({ "jsonrpc": "2.0", "id": 6, "method": "resources/list" }),
        ],
    );
    let encode = refused(&answers, 1);
    assert!(encode.starts_with("at op.count.by: "), "{encode}");
    assert_eq!(
        *fake.sent.borrow(),
        vec![("counter".to_owned(), abi::encode(&Op::Reset))],
        "an op that does not encode is never sent"
    );
    assert_eq!(refused(&answers, 2), "rejected unauthorized: not yours");
    let unknown = refused(&answers, 3);
    assert!(
        unknown.starts_with("program counter has no op shout; its ops are count, reset"),
        "{unknown}"
    );
    assert_eq!(
        refused(&answers, 4),
        "no program named nobody runs on this network"
    );
    let tool = &answer(&answers, 5)["error"];
    assert_eq!(tool["code"], json!(-32602));
    assert!(
        tool["message"]
            .as_str()
            .unwrap()
            .contains("there is no tool chat_post; the tools are network_schema"),
        "{tool}"
    );
    assert_eq!(answer(&answers, 6)["error"]["code"], json!(-32601));

    let broken = exchanged(
        &fake,
        "{not json\n\n{\"jsonrpc\": \"2.0\", \"id\": 8, \"result\": {}}\n",
    );
    assert_eq!(
        broken.len(),
        1,
        "a blank line and a response take no answer: {broken:?}"
    );
    assert_eq!(broken[0]["id"], Value::Null);
    assert_eq!(broken[0]["error"]["code"], json!(-32700));
}

#[test]
fn a_file_is_written_as_its_chunks_then_one_commit_and_read_back_as_text() {
    let fake = Fake::default();
    let big = "a".repeat(blob::parts::SIZE as usize + 1);
    let answers = session(
        &fake,
        &[
            calling(
                1,
                "files_write",
                json!({ "path": "/shared/a.md", "content": "hello", "message": "a note" }),
            ),
            calling(2, "files_read", json!({ "path": "/shared/a.md" })),
        ],
    );
    let snapshot = hex::encode([9; 32]);
    assert_eq!(
        told(&answers, 1),
        json!({ "snapshot": snapshot, "landed": 4 })
    );
    assert_eq!(
        *fake.put.borrow(),
        vec![("chunk".to_owned(), vec![b"hello".to_vec()])]
    );
    let commit = files::Op::Commit {
        base: None,
        message: "a note".into(),
        changes: vec![files::Change::Put {
            path: "/shared/a.md".into(),
            exec: false,
            meta: BTreeMap::new(),
            content: files::Content::Chunks {
                size: 5,
                chunks: vec![BlobId::Sha256([1; 32])],
            },
        }],
    };
    assert_eq!(
        *fake.sent.borrow(),
        vec![(files::PROGRAM.to_owned(), abi::encode(&commit))]
    );
    assert_eq!(
        told(&answers, 2),
        json!({ "snapshot": hex::encode([3; 32]), "size": 5, "offset": 0, "eof": true, "text": "hello" })
    );

    let fake = Fake::default();
    let answers = session(
        &fake,
        &[
            calling(
                1,
                "files_write",
                json!({ "path": "/shared/big", "content": big }),
            ),
            calling(
                2,
                "files_write",
                json!({ "path": "/shared/empty", "content": "" }),
            ),
        ],
    );
    told(&answers, 1);
    told(&answers, 2);
    let put = fake.put.borrow();
    assert_eq!(put.len(), 1, "an empty file puts no chunk");
    let sizes: Vec<usize> = put[0].1.iter().map(Vec::len).collect();
    assert_eq!(sizes, [blob::parts::SIZE as usize, 1]);
}

#[test]
fn a_file_written_over_keeps_its_mode_and_what_is_said_of_it() {
    let fake = Fake::default();
    let write = json!({ "path": "/shared/kept", "content": "" });
    told(&session(&fake, &[calling(1, "files_write", write)]), 1);
    let sent = fake.sent.borrow();
    let files::Op::Commit { changes, .. } = abi::decode(&sent[0].1).unwrap();
    let [files::Change::Put { exec, meta, .. }] = changes.as_slice() else {
        panic!("one put: {changes:?}");
    };
    assert!(*exec);
    assert_eq!(meta["by"], "hand");
}

fn profile(kind: Value) -> Value {
    json!({"number": 60, "name": "scout", "kind": kind})
}

#[test]
fn only_an_agent_accounts_key_is_served_and_any_other_is_refused_with_how_to_make_one() {
    let agent = json!({"program": {
        "manager": 21,
        "category": "agent",
        "standing": "active",
        "script": null,
    }});
    let (seated, manager) = super::agent(Some(profile(agent))).unwrap();
    assert_eq!((seated.number, manager), (60, 21));
    let person = super::agent(Some(profile(json!("user")))).unwrap_err();
    assert!(
        person.starts_with("this workspace's active wallet key acts as account 60 (scout), a person's own account. ducktape mcp signs only as an agent account"),
        "{person}"
    );
    assert!(person.contains("create_agent"), "{person}");
    let system = super::agent(Some(profile(json!({"system": "chat"})))).unwrap_err();
    assert!(system.contains("program chat's own account"), "{system}");
    let none = super::agent(None).unwrap_err();
    assert!(
        none.starts_with("this workspace's active wallet key acts as no account. "),
        "{none}"
    );
    assert!(none.contains("add_key"), "{none}");
}

#[test]
fn a_call_that_goes_on_past_its_block_is_under_way_and_asked_about_by_its_id() {
    let fake = Fake {
        goes_on: true,
        ..Fake::default()
    };
    let count = json!({ "program": "counter", "op": { "count": { "by": 2 } } });
    let write = json!({ "path": "/shared/a.md", "content": "hello" });
    let answers = session(
        &fake,
        &[
            calling(1, "network_call", count),
            calling(2, "files_write", write),
            calling(3, "network_ended", json!({ "id": "0a" })),
        ],
    );
    let said = "the op goes on past its block and can still be refused; network_ended with its id says how it stands";
    let goes_on = json!({ "landed": 4, "id": "0a", "under_way": said });
    assert_eq!(told(&answers, 1), goes_on);
    assert_eq!(told(&answers, 2), goes_on);
    assert_eq!(told(&answers, 3), json!({ "id": "0a", "under_way": said }));
}
