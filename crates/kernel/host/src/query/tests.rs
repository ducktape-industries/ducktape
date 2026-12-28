//! What a query's host calls are answered, over a source whose rows and blobs the test holds.
use abi::open::Open;
use abi::session::Replay;
use abi::stowed::{HeldAs, Readers, Stowage, Stowed};
use abi::{
    Blob, BlobHeader, BlobId, Cause, Entry, HashKind, HostOp, HostReply, Origin, ProgramCall,
    ProgramId, Refusal, Roles, Root, Scan, reason,
};
use commonware_runtime::{Runner as _, deterministic};
use fixture_probe::{Reply, Step};
use runtime::{Host as _, Limits, Runtime};

use super::{Answer, Answering, At, Reads, Rows, alone, begun, served};

const NEWEST: &[u8] = b"newest";
const COMMITTED: &[u8] = b"committed";
const BODY: &[u8] = b"0123456789";

struct Source;

impl Reads for Source {
    type Fault = &'static str;
    type Waiting = ();

    fn version(&self) -> u64 {
        1
    }

    fn waiting(&self, _op: &HostOp) {}

    async fn get(&self, rows: Rows, _key: &[u8]) -> Answer<Option<Vec<u8>>, Self::Fault> {
        Ok(Ok(Some(row(rows))))
    }

    async fn scan(
        &self,
        rows: Rows,
        _scan: &Scan,
        _fuel: &mut Option<u64>,
    ) -> Answer<Vec<Entry>, Self::Fault> {
        Ok(Ok(vec![Entry {
            key: b"row".to_vec(),
            value: row(rows),
        }]))
    }

    async fn blob_header(
        &self,
        _id: &BlobId,
        _fuel: &mut Option<u64>,
    ) -> Answer<Option<BlobHeader>, Self::Fault> {
        Ok(Ok(Some(header())))
    }

    async fn blob(
        &self,
        _id: &BlobId,
        _fuel: &mut Option<u64>,
    ) -> Answer<Option<Blob>, Self::Fault> {
        Ok(Ok(Some(Blob {
            kind: "chunk".into(),
            body: BODY.to_vec(),
        })))
    }

    async fn blob_range(
        &self,
        _id: &BlobId,
        offset: u64,
        len: u64,
        _fuel: &mut Option<u64>,
    ) -> Answer<Option<Vec<u8>>, Self::Fault> {
        let (start, end) = blob::window(BODY.len() as u64, offset, len);
        Ok(Ok(Some(BODY[start as usize..end as usize].to_vec())))
    }

    async fn blob_stowed(&self, _id: &BlobId) -> Answer<Option<Stowed>, Self::Fault> {
        Ok(Ok(Some(stowed())))
    }

    async fn blob_stowage(&self) -> Answer<Stowage, Self::Fault> {
        Ok(Err(Refusal::new(reason::WRONG_STATE, "in a block")))
    }

    async fn blob_readers(&self) -> Answer<Readers, Self::Fault> {
        Ok(Ok(readers()))
    }

    async fn root(&self, _program: &str) -> Answer<Option<Root>, Self::Fault> {
        Err("the store does not read")
    }

    async fn ask(
        &self,
        program: ProgramId,
        call: ProgramCall,
        _fuel: &mut Option<u64>,
    ) -> Answer<Vec<u8>, Self::Fault> {
        Ok(match call {
            ProgramCall::Query(request) => Ok([program.into_bytes(), request].concat()),
            ProgramCall::Resource(key) => Ok([program, key].concat().into_bytes()),
            _ => Err(Refusal::new(
                reason::PROTOCOL,
                "neither a query nor a resource",
            )),
        })
    }

    async fn replay(&self, _replay: Replay, _fuel: &mut Option<u64>) -> Answer<Root, Self::Fault> {
        Ok(Err(Refusal::new(reason::UNAUTHORIZED, "no session here")))
    }
}

fn row(rows: Rows) -> Vec<u8> {
    match rows {
        Rows::Newest => NEWEST.to_vec(),
        Rows::Committed => COMMITTED.to_vec(),
    }
}

fn header() -> BlobHeader {
    BlobHeader {
        kind: "chunk".into(),
        len: BODY.len() as u64,
    }
}

fn stowed() -> Stowed {
    Stowed {
        kind: "chunk".into(),
        len: BODY.len() as u64,
        since: 4,
        holding: HeldAs::Unread,
    }
}

fn readers() -> Readers {
    Readers {
        programs: vec!["files".into()],
    }
}

fn answered(op: HostOp) -> HostReply {
    deterministic::Runner::default().start(|_| async move {
        let reply = served(&Source, op, &mut None).await;
        reply.expect("the source answers")
    })
}

fn refused(op: HostOp) -> Refusal {
    match answered(op) {
        HostReply::Refused(refusal) => refusal,
        other => panic!("answered {other:?}"),
    }
}

#[test]
fn a_query_reads_rows_and_blobs_from_the_source_that_runs_it() {
    let id = BlobId::Sha256([7; 32]);
    let entries = |value: &[u8]| {
        HostReply::Entries(vec![Entry {
            key: b"row".to_vec(),
            value: value.to_vec(),
        }])
    };
    let everything = || Scan::prefix(b"");
    for (op, reply) in [
        (
            HostOp::Get(b"row".to_vec()),
            HostReply::Value(Some(NEWEST.to_vec())),
        ),
        (
            HostOp::CommittedGet(b"row".to_vec()),
            HostReply::Value(Some(COMMITTED.to_vec())),
        ),
        (HostOp::Scan(everything()), entries(NEWEST)),
        (HostOp::CommittedScan(everything()), entries(COMMITTED)),
        (HostOp::BlobStat(id), HostReply::BlobHeader(Some(header()))),
        (
            HostOp::BlobRead {
                id,
                offset: 8,
                len: 64,
            },
            HostReply::Value(Some(b"89".to_vec())),
        ),
        (
            HostOp::Query {
                program: "files".into(),
                request: b"/a".to_vec(),
            },
            HostReply::Query(Ok(b"files/a".to_vec())),
        ),
        (
            HostOp::Resource {
                program: "files".into(),
                key: "/b".into(),
            },
            HostReply::Query(Ok(b"files/b".to_vec())),
        ),
        (
            HostOp::BlobStowed(id),
            HostReply::Value(Some(abi::encode(&Open::of(&stowed())))),
        ),
        (
            HostOp::BlobReaders,
            HostReply::Value(Some(abi::encode(&Open::of(&readers())))),
        ),
        (HostOp::Client, HostReply::Client(None)),
    ] {
        assert_eq!(answered(op), reply);
    }
}

#[test]
fn a_query_neither_writes_nor_awaits_whoever_runs_it() {
    let set = HostOp::Set {
        key: b"row".to_vec(),
        value: b"value".to_vec(),
    };
    let put = HostOp::BlobPutAlone {
        hash: HashKind::Sha256,
        kind: "chunk".into(),
        body: BODY.to_vec(),
    };
    for op in [set, put, HostOp::Event(Vec::new()), HostOp::Defer] {
        assert_eq!(refused(op).reason, reason::UNSUPPORTED);
    }
}

#[test]
fn a_source_that_cannot_read_ends_the_query_and_tells_the_program_nothing_of_why() {
    deterministic::Runner::default().start(|_| async move {
        let mut answering = Answering {
            reads: &Source,
            response: Vec::new(),
            fault: None,
        };
        let asked = HostOp::Root("files".into());
        let HostReply::Refused(told) = answering.call(asked, &mut None).await else {
            panic!("a root the source could not read was answered");
        };
        assert_eq!(told.reason, reason::UNSUPPORTED);
        assert!(!told.sentence.contains("store"));
        assert_eq!(answering.fault, Some("the store does not read"));
    });
}

#[test]
fn a_query_acts_as_no_one_and_never_answers_twice_on_one_stack() {
    let roles = Roles::default();
    let at = At {
        network: b"network",
        height: 9,
        time: 90,
        roles: &roles,
    };
    let origin = || Origin::Program("chat".into());
    let (stack, env) = begun(at, &["chat".into()], origin(), "files".into()).unwrap();
    assert_eq!(stack, ["chat", "files"]);
    assert_eq!((env.me.as_str(), env.height, env.time), ("files", 9, 90));
    assert_eq!((env.origin, env.sender), (origin(), None));
    assert_eq!(env.cause, Cause::Direct);
    let again = begun(at, &stack, origin(), "chat".into()).unwrap_err();
    assert_eq!(again.reason, reason::PROTOCOL);
}

fn put_alone(steps: &[Step]) -> std::result::Result<Vec<Reply>, Refusal> {
    let roles = Roles::default();
    let at = At {
        network: b"network",
        height: 9,
        time: 90,
        roles: &roles,
    };
    let (_, env) = begun(at, &[], Origin::Program("chat".into()), "files".into()).unwrap();
    let runtime = Runtime::new(Limits::default());
    let code = runtime.load(fixture_wasm::PROBE).unwrap();
    deterministic::Runner::default().start(|_| async move {
        let answer = alone(&runtime, &code, env, abi::encode(&steps)).await?;
        Ok(abi::decode(&answer).unwrap())
    })
}

#[test]
fn code_asked_alone_knows_whose_it_is_and_who_asks_and_has_nothing_to_read() {
    let asked = HostOp::Query {
        program: "files".into(),
        request: b"/a".to_vec(),
    };
    let reads = [
        HostOp::Get(b"row".to_vec()),
        HostOp::Scan(Scan::prefix(b"")),
        HostOp::BlobGet(BlobId::Sha256([7; 32])),
        asked,
    ];
    let steps: Vec<Step> = [Step::Env].into_iter().chain(reads.map(Step::Op)).collect();
    let replies = put_alone(&steps).unwrap();
    let [Reply::Env(env), unread @ ..] = replies.as_slice() else {
        panic!("{replies:?}");
    };
    assert_eq!((env.me.as_str(), env.height, env.time), ("files", 9, 90));
    assert_eq!(env.origin, Origin::Program("chat".into()));
    assert_eq!(unread.len(), 4);
    for reply in unread {
        let (Reply::Host(HostReply::Refused(refusal))
        | Reply::Host(HostReply::Query(Err(refusal)))) = reply
        else {
            panic!("code asked alone read something: {reply:?}");
        };
        assert_eq!(refusal.reason, reason::UNSUPPORTED);
    }
}

#[test]
fn code_asked_alone_that_refuses_is_refused_in_its_own_words() {
    let refused = put_alone(&[Step::Fail("no such model".into())]).unwrap_err();
    assert_eq!(refused.sentence, "no such model");
}
