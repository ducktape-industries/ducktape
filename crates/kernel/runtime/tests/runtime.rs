use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;

use abi::{
    Cause, CryptoOp, CryptoReply, Entry, Env, HostOp, HostReply, Invocation, ItemRef, Message,
    Origin, Principal, ProgramCall, Refusal, Roles, Scan, reason, role,
};
use fixture_probe::{Reply, Step};
use fixture_wasm::PROBE;
use futures::FutureExt as _;
use runtime::{Fault, Host, Limits, Runtime, Side};
use sha2::{Digest as _, Sha256};

#[derive(Default)]
struct Bench {
    seen: Vec<HostOp>,
    state: BTreeMap<Vec<u8>, Vec<u8>>,
    fuel: Vec<Option<u64>>,
}

fn env() -> Env {
    Env {
        network: b"net".to_vec(),
        height: 12,
        time: 34,
        me: "probe".into(),
        origin: Origin::External(vec![7; 32]),
        sender: Some(Principal::Account(1)),
        roles: Roles::from_iter([
            (role::PROGRAMS, "programs"),
            (role::VALIDATORS, "validators"),
            (role::IDENTITY, "identity"),
            (role::BLOBS, "blobs"),
            (role::AWAITS, "awaits"),
            (role::HALO, "halo"),
        ]),
        cause: Cause::Direct,
    }
}

#[async_trait::async_trait]
impl Host for Bench {
    fn version(&self) -> u64 {
        abi::version::Version::NEWEST as u64
    }

    async fn call(&mut self, op: HostOp, fuel: &mut Option<u64>) -> HostReply {
        self.fuel.push(*fuel);
        let reply = match &op {
            HostOp::Get(key) | HostOp::CommittedGet(key) => {
                HostReply::Value(self.state.get(key).cloned())
            }
            HostOp::Set { key, value } => {
                self.state.insert(key.clone(), value.clone());
                HostReply::Done
            }
            HostOp::Delete(key) => {
                self.state.remove(key);
                HostReply::Done
            }
            HostOp::Scan(scan) | HostOp::CommittedScan(scan) => HostReply::Entries(
                self.state
                    .iter()
                    .filter(|(key, _)| scan.admits(key))
                    .map(|(key, value)| Entry {
                        key: key.clone(),
                        value: value.clone(),
                    })
                    .collect(),
            ),
            HostOp::Query { program, request } => HostReply::Query(answer(program, request)),
            HostOp::Crypto(CryptoOp::Sha256(bytes)) => {
                HostReply::Crypto(CryptoReply::Digest(Sha256::digest(bytes).into()))
            }
            HostOp::Emit(_) => HostReply::Item(ItemRef {
                source: "probe".into(),
                item: 1,
            }),
            HostOp::Event(_) | HostOp::Output(_) | HostOp::Respond(_) => HostReply::Done,
            other => HostReply::Refused(Refusal::new(
                reason::UNSUPPORTED,
                format!("the bench does not serve {other:?}"),
            )),
        };
        self.seen.push(op);
        reply
    }
}

fn answer(program: &str, request: &[u8]) -> Result<Vec<u8>, Refusal> {
    let program_is_the_oracle = program == "oracle";
    if program_is_the_oracle {
        return Ok(request.iter().rev().copied().collect());
    }
    Err(Refusal::new(reason::UNKNOWN_PROGRAM, program.to_owned()))
}

fn script(steps: Vec<Step>) -> Vec<u8> {
    abi::encode(&steps)
}

fn invocation(call: ProgramCall) -> Invocation {
    Invocation { env: env(), call }
}

fn replies(bench: &Bench) -> Vec<Reply> {
    let Some(HostOp::Output(bytes)) = bench.seen.last() else {
        panic!("the probe ends an execute with its replies as output");
    };
    abi::decode(bytes).unwrap()
}

async fn execute(limits: Limits, steps: Vec<Step>) -> (Bench, Result<abi::ProgramReply, Fault>) {
    let runtime = Runtime::new(limits);
    let code = runtime.load(PROBE).unwrap();
    let mut bench = Bench::default();
    let verdict = runtime
        .run(
            &code,
            invocation(ProgramCall::Execute(script(steps))),
            &mut bench,
            &mut limits.fuel.clone(),
        )
        .await;
    (bench, verdict)
}

#[tokio::test]
async fn every_host_op_crosses_the_boundary_and_back() {
    let steps = vec![
        Step::Env,
        Step::Op(HostOp::Set {
            key: b"k/1".to_vec(),
            value: b"one".to_vec(),
        }),
        Step::Op(HostOp::Set {
            key: b"k/2".to_vec(),
            value: b"two".to_vec(),
        }),
        Step::Op(HostOp::Get(b"k/1".to_vec())),
        Step::Op(HostOp::Delete(b"k/1".to_vec())),
        Step::Op(HostOp::Get(b"k/1".to_vec())),
        Step::Op(HostOp::Scan(Scan::prefix(b"k/"))),
        Step::Op(HostOp::Query {
            program: "oracle".into(),
            request: vec![1, 2, 3],
        }),
        Step::Op(HostOp::Query {
            program: "nobody".into(),
            request: vec![],
        }),
        Step::Op(HostOp::Emit(Message {
            target: "oracle".into(),
            payload: vec![9],
            reply: true,
            acting: None,
        })),
        Step::Op(HostOp::Event(b"happened".to_vec())),
        Step::Op(HostOp::Crypto(CryptoOp::Sha256(b"abc".to_vec()))),
        Step::Op(HostOp::BlobStat(abi::BlobId::Sha1([0; 20]))),
    ];
    let (bench, verdict) = execute(Limits::default(), steps).await;
    assert_eq!(verdict, Ok(Ok(())));
    assert_eq!(bench.seen.len(), 13);
    let hosted: Vec<HostReply> = vec![
        HostReply::Done,
        HostReply::Done,
        HostReply::Value(Some(b"one".to_vec())),
        HostReply::Done,
        HostReply::Value(None),
        HostReply::Entries(vec![Entry {
            key: b"k/2".to_vec(),
            value: b"two".to_vec(),
        }]),
        HostReply::Query(Ok(vec![3, 2, 1])),
        HostReply::Query(Err(Refusal::new(reason::UNKNOWN_PROGRAM, "nobody"))),
        HostReply::Item(ItemRef {
            source: "probe".into(),
            item: 1,
        }),
        HostReply::Done,
        HostReply::Crypto(CryptoReply::Digest(Sha256::digest(b"abc").into())),
        HostReply::Refused(Refusal::new(
            reason::UNSUPPORTED,
            "the bench does not serve BlobStat(BlobId(Sha1:0000000000000000000000000000000000000000))",
        )),
    ];
    let mut expected = vec![Reply::Env(env())];
    expected.extend(hosted.into_iter().map(Reply::Host));
    assert_eq!(replies(&bench), expected);
}

#[tokio::test]
async fn a_query_responds_with_bytes_and_sets_no_output() {
    let runtime = Runtime::new(Limits::default());
    let code = runtime.load(PROBE).unwrap();
    let mut bench = Bench::default();
    bench.state.insert(b"a".to_vec(), b"1".to_vec());
    let steps = script(vec![Step::Op(HostOp::Get(b"a".to_vec()))]);
    let verdict = runtime
        .run(
            &code,
            invocation(ProgramCall::Query(steps)),
            &mut bench,
            &mut None,
        )
        .await;
    assert_eq!(verdict, Ok(Ok(())));
    assert_eq!(
        bench.seen,
        vec![
            HostOp::Get(b"a".to_vec()),
            HostOp::Respond(abi::encode(&vec![Reply::Host(HostReply::Value(Some(
                b"1".to_vec()
            )))])),
        ]
    );
}

#[tokio::test]
async fn init_runs_the_program_once_with_its_parameters() {
    let runtime = Runtime::new(Limits::default());
    let code = runtime.load(PROBE).unwrap();
    let mut bench = Bench::default();
    let steps = script(vec![Step::Op(HostOp::Set {
        key: b"born".to_vec(),
        value: b"yes".to_vec(),
    })]);
    let verdict = runtime
        .run(
            &code,
            invocation(ProgramCall::Init(steps)),
            &mut bench,
            &mut None,
        )
        .await;
    assert_eq!(verdict, Ok(Ok(())));
    assert_eq!(bench.state.get(b"born".as_slice()), Some(&b"yes".to_vec()));
}

#[tokio::test]
async fn a_refusal_is_the_programs_own_verdict() {
    let (bench, verdict) = execute(
        Limits::default(),
        vec![
            Step::Op(HostOp::Set {
                key: b"before".to_vec(),
                value: vec![],
            }),
            Step::Fail("no thanks".into()),
        ],
    )
    .await;
    assert_eq!(verdict, Ok(Err(Refusal::new("probe", "no thanks"))));
    assert_eq!(bench.seen.len(), 1);
}

#[tokio::test]
async fn an_undecodable_payload_is_refused_not_faulted() {
    let runtime = Runtime::new(Limits::default());
    let code = runtime.load(PROBE).unwrap();
    let mut bench = Bench::default();
    let verdict = runtime
        .run(
            &code,
            invocation(ProgramCall::Execute(vec![0xff; 3])),
            &mut bench,
            &mut None,
        )
        .await
        .unwrap();
    assert_eq!(verdict.unwrap_err().reason, reason::PROTOCOL);
    assert!(bench.seen.is_empty());
}

#[tokio::test]
async fn fuel_runs_out_as_a_trap() {
    let limits = Limits {
        fuel: Some(1_000_000),
        memory_bytes: None,
    };
    let (_, verdict) = execute(limits, vec![Step::Spin]).await;
    assert!(matches!(verdict, Err(Fault::Trap(_))), "{verdict:?}");
}

#[tokio::test]
async fn fuel_is_only_metered_when_a_limit_is_set() {
    let limits = Limits {
        fuel: Some(10),
        memory_bytes: None,
    };
    let (_, metered) = execute(limits, vec![Step::Env]).await;
    assert!(matches!(metered, Err(Fault::Trap(_))), "{metered:?}");
    let (_, unmetered) = execute(Limits::default(), vec![Step::Env]).await;
    assert_eq!(unmetered, Ok(Ok(())));
}

#[tokio::test]
async fn memory_past_the_limit_is_a_trap() {
    let limits = Limits {
        fuel: None,
        memory_bytes: Some(4 << 20),
    };
    let (_, verdict) = execute(limits, vec![Step::Grow(96)]).await;
    assert_eq!(
        verdict,
        Err(Fault::Trap("the run trapped: unreachable".into()))
    );
    let (_, within) = execute(limits, vec![Step::Grow(16)]).await;
    assert_eq!(within, Ok(Ok(())));
}

#[tokio::test]
async fn bytes_that_are_not_a_program_do_not_load() {
    let runtime = Runtime::new(Limits::default());
    assert!(matches!(runtime.load(b"not wasm"), Err(Fault::Load(_))));
    let no_exports = wat::parse_str("(module)").unwrap();
    let code = runtime.load(&no_exports).unwrap();
    let mut bench = Bench::default();
    let verdict = runtime
        .run(
            &code,
            invocation(ProgramCall::Execute(vec![])),
            &mut bench,
            &mut None,
        )
        .await;
    assert!(matches!(verdict, Err(Fault::Load(_))), "{verdict:?}");
}

const CHAIN_ONLY: &str = r#"
(module
  (memory (export "memory") 1)
  (func (export "alloc") (param i32) (result i32) i32.const 0)
  (func (export "call") (param i32 i32) (result i64) unreachable))
"#;

#[tokio::test]
async fn the_kernel_calls_call_and_a_node_calls_halo_call_of_the_same_code() {
    let runtime = Runtime::new(Limits::default());
    let module = wat::parse_str(CHAIN_ONLY).unwrap();
    let mut bench = Bench::default();
    let chain = runtime.load(&module).unwrap();
    let called = runtime
        .run(
            &chain,
            invocation(ProgramCall::Execute(vec![])),
            &mut bench,
            &mut None,
        )
        .await;
    assert!(matches!(called, Err(Fault::Trap(_))), "{called:?}");
    let placed = runtime.load_as(&module, Side::Placed).unwrap();
    assert!(!placed.exports(Side::Placed.export()));
    let unentered = runtime
        .run(
            &placed,
            invocation(ProgramCall::Execute(vec![])),
            &mut bench,
            &mut None,
        )
        .await;
    let missing = Fault::Load("program exports no halo_call(ptr, len) -> reply".into());
    assert!(
        matches!(&unentered, Err(fault) if fault.to_string().starts_with(&missing.to_string())),
        "{unentered:?}"
    );
}

const RECURSES: &str = r#"
(module
  (memory (export "memory") 1)
  (func (export "alloc") (param i32) (result i32) i32.const 0)
  (func $deeper (param i32) (result i64) (call $deeper (local.get 0)))
  (func (export "call") (param i32 i32) (result i64) (call $deeper (local.get 0))))
"#;

#[tokio::test]
async fn a_run_on_a_reused_stack_overflows_as_one_on_a_fresh_stack_does() {
    let runtime = Runtime::new(Limits::default());
    let code = runtime.load(&wat::parse_str(RECURSES).unwrap()).unwrap();
    for _ in 0..2 {
        let verdict = runtime
            .run(
                &code,
                invocation(ProgramCall::Execute(Vec::new())),
                &mut Bench::default(),
                &mut None,
            )
            .await;
        let Err(Fault::Trap(sentence)) = verdict else {
            panic!("the recursing run did not trap");
        };
        assert_eq!(sentence, "the run trapped: call stack exhausted");
    }
}

const LOADS_PAST_ITS_MEMORY: &str = r#"
(module
  (memory (export "memory") 1)
  (func (export "alloc") (param i32) (result i32) i32.const 0)
  (func $past (result i64) (i64.load (i32.const 65536)))
  (func (export "call") (param i32 i32) (result i64) (call $past)))
"#;

#[tokio::test]
async fn an_interruptible_runtime_names_the_functions_a_run_trapped_in() {
    let wasm = wat::parse_str(LOADS_PAST_ITS_MEMORY).unwrap();
    let mut sentences = Vec::new();
    for runtime in [
        Runtime::interruptible(Limits::default()),
        Runtime::new(Limits::default()),
    ] {
        let code = runtime.load(&wasm).unwrap();
        let verdict = runtime
            .run(
                &code,
                invocation(ProgramCall::Execute(Vec::new())),
                &mut Bench::default(),
                &mut None,
            )
            .await;
        let Err(Fault::Trap(sentence)) = verdict else {
            panic!("the run past its memory did not trap: {verdict:?}");
        };
        sentences.push(sentence);
    }
    let [kept, dropped] = &sentences[..] else {
        panic!("two runs, two sentences");
    };
    assert_eq!(dropped, "the run trapped: out of bounds memory access");
    let innermost = "the run trapped: out of bounds memory access in wasm function 1 past at 0x";
    assert!(kept.starts_with(innermost), "{kept}");
    assert!(kept.contains(" < wasm function 2 "), "{kept}");
}

fn asks_once_and_loops() -> Vec<u8> {
    let ask = abi::encode(&HostOp::Get(b"asked".to_vec()));
    let bytes: String = ask.iter().map(|byte| format!("\\{byte:02x}")).collect();
    let text = format!(
        r#"(module
  (import "ducktape" "host_call" (func $ask (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 1024) "{bytes}")
  (func (export "alloc") (param i32) (result i32) i32.const 0)
  (func (export "call") (param i32 i32) (result i64)
    (drop (call $ask (i32.const 1024) (i32.const {len})))
    (loop $on (br $on))
    unreachable))"#,
        len = ask.len(),
    );
    wat::parse_str(text).unwrap()
}

struct Interrupts(Runtime);

#[async_trait::async_trait]
impl Host for Interrupts {
    fn version(&self) -> u64 {
        abi::version::Version::NEWEST as u64
    }

    async fn call(&mut self, _: HostOp, _: &mut Option<u64>) -> HostReply {
        self.0.interrupt();
        HostReply::Value(None)
    }
}

#[tokio::test]
async fn an_interrupted_runtime_ends_a_run_that_loops_and_starts_none_after() {
    let runtime = Runtime::interruptible(Limits::default());
    let code = runtime.load(&asks_once_and_loops()).unwrap();
    for _ in 0..2 {
        let mut host = Interrupts(runtime.clone());
        let asked = invocation(ProgramCall::Execute(Vec::new()));
        let verdict = runtime.run(&code, asked, &mut host, &mut None).await;
        let Err(Fault::Trap(sentence)) = verdict else {
            panic!("the interrupted run did not trap: {verdict:?}");
        };
        assert!(sentence.starts_with(runtime::INTERRUPTED), "{sentence}");
    }
}

#[test]
fn a_refused_load_says_the_kernels_words_never_wasmtimes() {
    let runtime = Runtime::new(Limits::default());
    let refused = Some(Fault::Load(
        "the code is not a wasm module this network runs".into(),
    ));
    let exceptions = wat::parse_str("(module (tag $e) (func (throw $e)))").unwrap();
    assert_eq!(runtime.load(&exceptions).err(), refused);
    assert_eq!(runtime.load(b"not wasm").err(), refused);
}

#[test]
fn a_code_answers_whether_it_exports_a_name() {
    let runtime = Runtime::new(Limits::default());
    let plain = runtime.load(&wat::parse_str(RECURSES).unwrap()).unwrap();
    assert!(plain.exports("call"));
    assert!(!plain.exports(abi::hook::BATCH_EXPORT));
    assert!(
        !runtime
            .load(PROBE)
            .unwrap()
            .exports(abi::hook::BATCH_EXPORT)
    );
    let batch = runtime.load(fixture_wasm::PROBE_BATCH).unwrap();
    assert!(batch.exports(abi::hook::BATCH_EXPORT));
}

const LEDGER_FUEL: u64 = 500_000_000;

const PROPOSALS: &[(&str, &str)] = &[
    ("mvp", r#"(func (result i32) i32.const 1)"#),
    (
        "mutable-global",
        r#"(global (export "g") (mut i32) (i32.const 0))"#,
    ),
    (
        "sign-extension",
        r#"(func (result i32) i32.const 1 i32.extend8_s)"#,
    ),
    (
        "saturating-float-to-int",
        r#"(func (result i32) f32.const 1 i32.trunc_sat_f32_s)"#,
    ),
    (
        "multi-value",
        r#"(func (result i32 i32) i32.const 1 i32.const 2)"#,
    ),
    (
        "bulk-memory",
        r#"(memory 1) (func (memory.fill (i32.const 0) (i32.const 0) (i32.const 0)))"#,
    ),
    (
        "reference-types",
        r#"(table 1 externref) (func (result externref) ref.null extern)"#,
    ),
    (
        "extended-const",
        r#"(global i32 (i32.add (i32.const 1) (i32.const 2)))"#,
    ),
    ("simd", r#"(func (result v128) v128.const i32x4 0 0 0 0)"#),
    (
        "relaxed-simd",
        r#"(func (param v128 v128 v128) (result v128) local.get 0 local.get 1 local.get 2 f32x4.relaxed_madd)"#,
    ),
    ("threads", r#"(memory 1 1 shared)"#),
    ("tail-call", r#"(func $f return_call $f)"#),
    ("multi-memory", r#"(memory 1) (memory 1)"#),
    ("memory64", r#"(memory i64 1)"#),
    (
        "function-references",
        r#"(type $t (func)) (func (param (ref $t)))"#,
    ),
    ("gc", r#"(type (struct (field i32)))"#),
    ("exceptions", r#"(tag $e) (func (throw $e))"#),
    (
        "wide-arithmetic",
        r#"(func (param i64 i64 i64 i64) (result i64 i64) local.get 0 local.get 1 local.get 2 local.get 3 i64.add128)"#,
    ),
    ("custom-page-sizes", r#"(memory 1 (pagesize 1))"#),
    ("stack-switching", r#"(type $f (func)) (type $c (cont $f))"#),
    (
        "shared-everything-threads",
        r#"(global (shared i32) (i32.const 0))"#,
    ),
];

const DESCENDS: &str = r#"
(module
  (memory (export "memory") 64)
  (func (export "alloc") (param i32) (result i32) i32.const 0)
  (func $down (param i32) (result i64)
    (if (result i64) (i32.eqz (local.get 0))
      (then (i64.const 0))
      (else (i64.add (i64.const 1) (call $down (i32.sub (local.get 0) (i32.const 1)))))))
  (func (export "call") (param i32 i32) (result i64)
    (drop (call $down (local.get 1)))
    (i64.const 0)))
"#;

fn spent(limit: u64, left: Option<u64>) -> u64 {
    limit - left.unwrap_or(limit)
}

async fn ledger_run(
    runtime: &Runtime,
    code: &runtime::Code,
    call: ProgramCall,
    limit: u64,
) -> (u64, String) {
    let mut bench = Bench::default();
    let mut left = Some(limit);
    let verdict = runtime
        .run(code, invocation(call), &mut bench, &mut left)
        .await;
    let burned = spent(limit, left);
    let crossings: Vec<u64> = bench.fuel.iter().map(|at| spent(limit, *at)).collect();
    (
        burned,
        format!("spent {burned} crossings {crossings:?} verdict {verdict:?}"),
    )
}

fn ledger_state() -> Vec<Step> {
    vec![
        Step::Op(HostOp::Set {
            key: b"k/1".to_vec(),
            value: b"one".to_vec(),
        }),
        Step::Op(HostOp::Set {
            key: b"k/2".to_vec(),
            value: vec![9; 2048],
        }),
        Step::Op(HostOp::Get(b"k/2".to_vec())),
        Step::Op(HostOp::Delete(b"k/1".to_vec())),
        Step::Op(HostOp::Get(b"k/1".to_vec())),
    ]
}

fn ledger_query() -> Step {
    Step::Op(HostOp::Query {
        program: "oracle".into(),
        request: b"a request".to_vec(),
    })
}

fn ledger_crypto() -> Step {
    Step::Op(HostOp::Crypto(CryptoOp::Sha256(vec![7; 4096])))
}

fn ledger_scripts() -> Vec<(&'static str, Vec<Step>)> {
    let mut mixed = vec![Step::Env];
    mixed.extend(ledger_state());
    mixed.extend([ledger_query(), ledger_crypto(), Step::Grow(8)]);
    mixed.push(Step::Fail("the ledger's refusal".into()));
    vec![
        ("env", vec![Step::Env]),
        ("state", ledger_state()),
        ("query", vec![ledger_query()]),
        ("crypto", vec![ledger_crypto()]),
        ("grow", vec![Step::Grow(16)]),
        ("fail", vec![Step::Fail("no".into())]),
        ("mixed", mixed),
    ]
}

async fn deepest_descent(runtime: &Runtime, code: &runtime::Code, fuel: Option<u64>) -> usize {
    let overflows = |verdict: &Result<abi::ProgramReply, Fault>| matches!(verdict, Err(Fault::Trap(sentence)) if sentence.contains("call stack exhausted"));
    let (mut low, mut high) = (0usize, 4_000_000usize);
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        let mut left = fuel;
        let verdict = runtime
            .run(
                code,
                invocation(ProgramCall::Execute(vec![0; middle])),
                &mut Bench::default(),
                &mut left,
            )
            .await;
        match overflows(&verdict) {
            true => high = middle,
            false => low = middle,
        }
    }
    low
}

const MOVES: [(&str, &str); 9] = [
    ("nothing", ""),
    (
        "a fill of 256 bytes",
        "(memory.fill (i32.const 65536) (i32.const 1) (i32.const 256))",
    ),
    (
        "a fill of 1 MiB",
        "(memory.fill (i32.const 65536) (i32.const 1) (i32.const 1048576))",
    ),
    (
        "a copy of 1 MiB",
        "(memory.copy (i32.const 65536) (i32.const 65537) (i32.const 1048576))",
    ),
    (
        "an init of 1024 bytes",
        "(memory.init $passive (i32.const 65536) (i32.const 0) (i32.const 1024))",
    ),
    ("a grown page", "(drop (memory.grow (i32.const 1)))"),
    (
        "a table grown by 65536",
        "(drop (table.grow $refs (ref.null func) (i32.const 65536)))",
    ),
    (
        "a table filled by 1024",
        "(table.fill $refs (i32.const 0) (ref.null func) (i32.const 1024))",
    ),
    (
        "a table copied by 1024",
        "(table.copy $refs $refs (i32.const 0) (i32.const 1) (i32.const 1023))",
    ),
];

fn does(body: &str) -> Vec<u8> {
    let passive = "x".repeat(1024);
    wat::parse_str(format!(
        r#"
(module
  (memory (export "memory") 32)
  (table $refs 1024 funcref)
  (data (i32.const 32768) "\01")
  (data $passive "{passive}")
  (func (export "alloc") (param i32) (result i32) i32.const 0)
  (func (export "call") (param i32 i32) (result i64)
    {body}
    (i64.const 140737488355329)))
"#
    ))
    .unwrap()
}

async fn ledger() -> String {
    let limits = Limits {
        fuel: Some(LEDGER_FUEL),
        memory_bytes: None,
    };
    let runtime = Runtime::new(limits);
    let mut lines = Vec::new();
    let probe = runtime.load(PROBE).unwrap();
    for (name, steps) in ledger_scripts() {
        let bytes = script(steps);
        let call = || ProgramCall::Execute(bytes.clone());
        let (burned, line) = ledger_run(&runtime, &probe, call(), LEDGER_FUEL).await;
        lines.push(format!("probe {name}: {line}"));
        let (mut short, mut enough) = (0u64, burned);
        while enough - short > 1 {
            let middle = short + (enough - short) / 2;
            let (_, line) = ledger_run(&runtime, &probe, call(), middle).await;
            match line.ends_with("Err(Trap(\"the run spent its fuel\"))") {
                true => short = middle,
                false => enough = middle,
            }
        }
        for limit in [enough, short] {
            let (_, line) = ledger_run(&runtime, &probe, call(), limit).await;
            lines.push(format!("probe {name} on {limit}: {line}"));
        }
    }
    let spin = ProgramCall::Execute(script(vec![Step::Spin]));
    let (_, line) = ledger_run(&runtime, &probe, spin, 1_000_000).await;
    lines.push(format!("probe spin on 1000000: {line}"));
    for (name, wasm) in fixture_wasm::ALL {
        let code = runtime.load(wasm).unwrap();
        let calls = [
            ("init", ProgramCall::Init(Vec::new())),
            ("execute", ProgramCall::Execute(Vec::new())),
            ("query", ProgramCall::Query(Vec::new())),
        ];
        for (kind, call) in calls {
            let (_, line) = ledger_run(&runtime, &code, call, LEDGER_FUEL).await;
            lines.push(format!("{name} {kind}: {line}"));
        }
    }
    let mut modules = Vec::new();
    let mut unwritable = Vec::new();
    for (name, fields) in PROPOSALS {
        match wat::parse_str(format!("(module {fields})")) {
            Ok(bytes) => modules.push((*name, bytes)),
            Err(_) => unwritable.push(*name),
        }
    }
    assert!(unwritable.is_empty(), "wat writes none of {unwritable:?}");
    let mut every_proposal = wasmtime::Config::new();
    every_proposal
        .wasm_reference_types(true)
        .wasm_bulk_memory(true)
        .wasm_multi_value(true)
        .wasm_extended_const(true)
        .wasm_simd(true)
        .wasm_relaxed_simd(true)
        .wasm_threads(true)
        .wasm_tail_call(true)
        .wasm_multi_memory(true)
        .wasm_memory64(true)
        .wasm_function_references(true)
        .wasm_gc(true)
        .wasm_exceptions(true)
        .wasm_wide_arithmetic(true)
        .wasm_custom_page_sizes(true)
        .wasm_stack_switching(true)
        .wasm_shared_everything_threads(true);
    let every_proposal =
        wasmtime::Engine::new(&every_proposal).expect("an engine with every proposal on");
    let invalid: Vec<&str> = modules
        .iter()
        .filter(|(_, bytes)| wasmtime::Module::new(&every_proposal, bytes).is_err())
        .map(|(name, _)| *name)
        .collect();
    assert!(
        invalid.is_empty(),
        "not valid even with every proposal on: {invalid:?}"
    );
    for (name, bytes) in modules {
        let admitted = match runtime.load(&bytes) {
            Ok(_) => "loads",
            Err(_) => "refused",
        };
        lines.push(format!("proposal {name}: {admitted}"));
    }
    let counted = Runtime::counted(limits);
    for (name, wasm) in fixture_wasm::ALL {
        let code = counted.load(wasm).unwrap();
        let calls = [
            ("init", ProgramCall::Init(Vec::new())),
            ("execute", ProgramCall::Execute(Vec::new())),
            ("query", ProgramCall::Query(Vec::new())),
        ];
        for (kind, call) in calls {
            let (_, line) = ledger_run(&counted, &code, call, LEDGER_FUEL).await;
            lines.push(format!("counted {name} {kind}: {line}"));
        }
    }
    let bounded = Runtime::bounded(LEDGER_FUEL, 64 << 20);
    let probe = bounded.load(PROBE).unwrap();
    for (name, steps) in ledger_scripts() {
        let call = ProgramCall::Execute(script(steps));
        let (_, line) = ledger_run(&bounded, &probe, call, LEDGER_FUEL).await;
        lines.push(format!("bounded probe {name}: {line}"));
    }
    for (name, moves) in MOVES {
        let code = bounded.load(&does(moves)).unwrap();
        let call = ProgramCall::Execute(Vec::new());
        let (_, line) = ledger_run(&bounded, &code, call, LEDGER_FUEL).await;
        lines.push(format!("bounded {name}: {line}"));
    }
    let descends = wat::parse_str(DESCENDS).unwrap();
    let native_descends = runtime.load(&descends).unwrap();
    let counted_descends = counted.load(&descends).unwrap();
    let deepest = deepest_descent(&counted, &counted_descends, Some(LEDGER_FUEL)).await;
    lines.push(format!(
        "descent: the longest input the depth count admits is {deepest} bytes"
    ));
    for input in [1_000, 10_000] {
        let call = || ProgramCall::Execute(vec![0; input]);
        let (native, _) = ledger_run(&runtime, &native_descends, call(), LEDGER_FUEL).await;
        let (counted_spent, _) = ledger_run(&counted, &counted_descends, call(), LEDGER_FUEL).await;
        lines.push(format!(
            "descent {input}: spends {native} native, {counted_spent} counted"
        ));
    }
    lines.join("\n") + "\n"
}

#[tokio::test]
async fn fuel_crossings_verdicts_and_stack_depth_match_the_golden_ledger() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/ledger.golden");
    let ledger = ledger().await;
    if std::env::var_os("LEDGER_GOLDEN_WRITE").is_some() {
        std::fs::write(path, &ledger).unwrap();
    }
    let golden = std::fs::read_to_string(path).unwrap();
    assert_eq!(ledger, golden);
}

fn descends_wide() -> String {
    format!(
        r#"
(module
  (memory (export "memory") 64)
  (func (export "alloc") (param i32) (result i32) i32.const 0)
  (func $down (param i32) (result i64) (local {})
    (if (result i64) (i32.eqz (local.get 0))
      (then (i64.const 0))
      (else (i64.add (i64.const 1) (call $down (i32.sub (local.get 0) (i32.const 1)))))))
  (func (export "call") (param i32 i32) (result i64)
    (drop (call $down (local.get 1)))
    (i64.const 0)))
"#,
        "i64 ".repeat(64)
    )
}

#[tokio::test]
async fn the_count_not_the_native_stack_decides_how_deep_a_run_descends() {
    let runtime = Runtime::counted(Limits {
        fuel: Some(LEDGER_FUEL),
        memory_bytes: None,
    });
    let narrow = runtime.load(&wat::parse_str(DESCENDS).unwrap()).unwrap();
    let wide = runtime
        .load(&wat::parse_str(descends_wide()).unwrap())
        .unwrap();
    let entry_cost = 4;
    let request_beyond_the_input = abi::encode(&invocation(ProgramCall::Execute(Vec::new()))).len();
    let longest_input_admitted = |frame_cost: usize| {
        (runtime::DEPTH_UNITS as usize - entry_cost) / frame_cost - 1 - request_beyond_the_input
    };
    let descents = (
        deepest_descent(&runtime, &narrow, Some(LEDGER_FUEL)).await,
        deepest_descent(&runtime, &wide, Some(LEDGER_FUEL)).await,
    );
    assert_eq!(
        descents,
        (longest_input_admitted(5), longest_input_admitted(69))
    );
}

fn hoisting_descent(invariants: u64) -> String {
    let divisions: String = (3..3 + invariants)
        .map(|by| {
            format!(
                "(local.set $sum (i64.add (local.get $sum) (i64.div_u (local.get $seed) (i64.const {by}))))\n"
            )
        })
        .collect();
    format!(
        r#"
(module
  (memory (export "memory") 1)
  (data (i32.const 32768) "\01")
  (func (export "alloc") (param i32) (result i32) i32.const 0)
  (func $down (param $n i32) (param $seed i64) (result i64)
    (local $i i32) (local $sum i64)
    (if (result i64) (i32.eqz (local.get $n))
      (then i64.const 0)
      (else
        (loop $again
          (if (i32.eqz (local.get $i))
            (then (local.set $sum (call $down (i32.sub (local.get $n) (i32.const 1)) (local.get $seed)))))
          {divisions}
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br_if $again (i32.lt_u (local.get $i) (i32.const 2))))
        (local.get $sum))))
  (func (export "call") (param $ptr i32) (param $len i32) (result i64)
    (drop (call $down (local.get $len) (i64.load (local.get $ptr))))
    i64.const 140737488355329))
"#
    )
}

#[tokio::test]
async fn values_the_compiler_hoists_out_of_a_loop_do_not_let_the_native_stack_decide() {
    let runtime = Runtime::counted(Limits::default());
    let code = runtime
        .load(&wat::parse_str(hoisting_descent(12_000)).unwrap())
        .unwrap();
    let entry_cost = 4;
    let frame_cost = 8;
    let request_beyond_the_input = abi::encode(&invocation(ProgramCall::Execute(Vec::new()))).len();
    let longest_input_admitted =
        (runtime::DEPTH_UNITS as usize - entry_cost) / frame_cost - 1 - request_beyond_the_input;
    let mut verdicts = Vec::new();
    for input in [longest_input_admitted, longest_input_admitted + 1] {
        let verdict = runtime
            .run(
                &code,
                invocation(ProgramCall::Execute(vec![0; input])),
                &mut Bench::default(),
                &mut None,
            )
            .await;
        verdicts.push(verdict);
    }
    assert_eq!(
        verdicts,
        [
            Ok(Ok(())),
            Err(Fault::Trap("the run trapped: call stack exhausted".into()))
        ]
    );
}

#[test]
fn the_counted_runtime_loads_what_the_native_one_loads() {
    let native = Runtime::new(Limits::default());
    let counted = Runtime::counted(Limits::default());
    let mut modules: Vec<(&str, Vec<u8>)> = PROPOSALS
        .iter()
        .map(|(name, fields)| (*name, wat::parse_str(format!("(module {fields})")).unwrap()))
        .collect();
    modules.extend(
        fixture_wasm::ALL
            .iter()
            .map(|(name, wasm)| (*name, wasm.to_vec())),
    );
    let differ: Vec<&str> = modules
        .iter()
        .filter(|(_, bytes)| native.load(bytes).is_ok() != counted.load(bytes).is_ok())
        .map(|(name, _)| *name)
        .collect();
    assert!(differ.is_empty(), "loaded by one runtime only: {differ:?}");
}

fn only_entry(folder: &std::path::Path) -> std::path::PathBuf {
    let entries = std::fs::read_dir(folder).unwrap();
    let mut entries = entries.map(|entry| entry.unwrap().path()).filter(|path| {
        let beside_an_image = path
            .extension()
            .is_some_and(|kind| kind == "sum" || kind == "rewritten");
        !beside_an_image
    });
    let entry = entries.next().unwrap();
    assert!(entries.next().is_none());
    entry
}

#[test]
fn no_runtime_compiles_a_module_whose_functions_enter_the_process_wide_unwind_table() {
    const REGISTERED_SECTION: &[u8] = b".eh_frame";
    let runtimes = [
        ("native", Runtime::new(Limits::default())),
        ("counted", Runtime::counted(Limits::default())),
        ("bounded", Runtime::bounded(u64::MAX, u64::MAX)),
        ("interruptible", Runtime::interruptible(Limits::default())),
    ];
    for (name, runtime) in runtimes {
        let images = tempfile::tempdir().unwrap();
        runtime
            .load_kept(PROBE, Side::Chain, images.path(), "probe")
            .unwrap();
        let image = std::fs::read(only_entry(&only_entry(images.path()))).unwrap();
        let registers = image
            .windows(REGISTERED_SECTION.len())
            .any(|bytes| bytes == REGISTERED_SECTION);
        assert!(!registers, "the {name} runtime");
    }
}

#[test]
fn a_code_whose_module_is_kept_is_neither_read_nor_rewritten_to_load_it() {
    const NOT_WASM: &[u8] = b"not a module";
    let runtimes = [
        ("native", Runtime::new(Limits::default())),
        ("counted", Runtime::counted(Limits::default())),
        ("bounded", Runtime::bounded(u64::MAX, u64::MAX)),
    ];
    for (name, runtime) in runtimes {
        let images = tempfile::tempdir().unwrap();
        let load = |bytes: &[u8], code: &str| {
            runtime
                .load_kept(bytes, Side::Chain, images.path(), code)
                .is_ok()
        };
        let kept = |code: &str| {
            runtime
                .kept(Side::Chain, images.path(), code)
                .map(|kept| kept.is_ok())
        };
        assert_eq!(kept("probe"), None, "{name}");
        assert!(load(PROBE, "probe"), "{name}");
        assert_eq!(kept("probe"), Some(true), "{name}");
        assert!(load(NOT_WASM, "probe"), "{name}");
        assert!(!load(NOT_WASM, "refused"), "{name}");
        assert_eq!(kept("refused"), Some(false), "{name}");
    }
}

const RETURNS_EARLY: &str = r#"
(module
  (memory (export "memory") 1)
  (func (export "alloc") (param i32) (result i32) i32.const 0)
  (func $early (param i32) (result i32)
    (if (local.get 0) (then (return (i32.const 1))))
    (br 0 (i32.const 2)))
  (func (export "call") (param i32 i32) (result i64)
    (local $calls i32)
    (loop $again
      (drop (call $early (i32.and (local.get $calls) (i32.const 1))))
      (local.set $calls (i32.add (local.get $calls) (i32.const 1)))
      (br_if $again (i32.lt_u (local.get $calls) (i32.const 100000))))
    (i64.const 0)))
"#;

#[tokio::test]
async fn a_function_that_returns_or_branches_out_refunds_its_frame() {
    let runtime = Runtime::counted(Limits::default());
    let code = runtime
        .load(&wat::parse_str(RETURNS_EARLY).unwrap())
        .unwrap();
    let verdict = runtime
        .run(
            &code,
            invocation(ProgramCall::Execute(Vec::new())),
            &mut Bench::default(),
            &mut None,
        )
        .await;
    let trapped = matches!(verdict, Err(Fault::Trap(_)));
    assert!(!trapped, "{verdict:?}");
}

async fn bounded_run(
    wasm: &[u8],
    call: ProgramCall,
) -> (Option<u64>, Bench, Result<abi::ProgramReply, Fault>) {
    let runtime = Runtime::bounded(LEDGER_FUEL, 64 << 20);
    let code = runtime.load(wasm).unwrap();
    let mut bench = Bench::default();
    let mut left = Some(LEDGER_FUEL);
    let verdict = runtime
        .run(&code, invocation(call), &mut bench, &mut left)
        .await;
    (left, bench, verdict)
}

fn spent_out() -> Result<abi::ProgramReply, Fault> {
    Err(Fault::Trap(runtime::OUT_OF_FUEL.into()))
}

#[tokio::test]
async fn a_bounded_run_that_would_not_end_ends_as_spent() {
    let endless = [
        ("instructions", does("(loop $again (br $again))")),
        (
            "fills",
            does(
                "(loop $again (memory.fill (i32.const 65536) (i32.const 1) (i32.const 1966080)) (br $again))",
            ),
        ),
        (
            "copies",
            does(
                "(loop $again (memory.copy (i32.const 65536) (i32.const 65537) (i32.const 1966079)) (br $again))",
            ),
        ),
        (
            "table fills",
            does(
                "(loop $again (table.fill $refs (i32.const 0) (ref.null func) (i32.const 1024)) (br $again))",
            ),
        ),
        (
            "refused grows",
            does("(loop $again (drop (memory.grow (i32.const 65535))) (br $again))"),
        ),
    ];
    for (name, wasm) in endless {
        let (left, _, verdict) = bounded_run(&wasm, ProgramCall::Init(Vec::new())).await;
        assert_eq!((verdict, left), (spent_out(), Some(0)), "endless {name}");
    }
    let (left, _, verdict) =
        bounded_run(PROBE, ProgramCall::Execute(script(vec![Step::Spin]))).await;
    assert_eq!((verdict, left), (spent_out(), Some(0)));
}

#[tokio::test]
async fn a_bounded_run_pays_for_a_length_it_moves_before_it_is_moved() {
    let short = Runtime::bounded(LEDGER_FUEL, 64 << 20);
    let code = short
        .load(&does(
            "(memory.fill (i32.const 65536) (i32.const 1) (i32.const 1966080)) (unreachable)",
        ))
        .unwrap();
    let nothing = short.load(&does("(unreachable)")).unwrap();
    let mut outcomes = Vec::new();
    for (code, budget) in [(&nothing, 400_000), (&code, 400_000)] {
        let verdict = short
            .run(
                code,
                invocation(ProgramCall::Execute(Vec::new())),
                &mut Bench::default(),
                &mut Some(budget),
            )
            .await;
        outcomes.push(verdict);
    }
    let reached_its_end = Err(Fault::Trap("the run trapped: unreachable".into()));
    assert_eq!(outcomes, [reached_its_end, spent_out()]);
}

#[tokio::test]
async fn the_tables_of_a_bounded_run_count_against_its_memory() {
    let grows = |elements: u32| {
        does(&format!(
            "(if (i32.eq (table.grow $refs (ref.null func) (i32.const {elements})) (i32.const -1)) (then (unreachable)))"
        ))
    };
    let held = (64 << 20) / 8;
    let (_, _, within) = bounded_run(&grows(held - 1024), ProgramCall::Init(Vec::new())).await;
    let (_, _, past) = bounded_run(&grows(held - 1023), ProgramCall::Init(Vec::new())).await;
    assert_eq!(
        (within, past),
        (
            Ok(Ok(())),
            Err(Fault::Trap("the run trapped: unreachable".into()))
        )
    );
}

const PAST_ANY_COMPUTER: u64 = 1 << 56;

fn asks_for_more_than_any_computer_has() -> [(&'static str, Vec<u8>); 3] {
    let asks = |first_pages: u64, body: &str| {
        wat::parse_str(format!(
            r#"
(module
  (memory (export "memory") i64 {first_pages})
  (table $refs i64 1 funcref)
  (func (export "alloc") (param i32) (result i32) i32.const 0)
  (func (export "call") (param i32 i32) (result i64)
    {body}
    (unreachable)))
"#
        ))
        .unwrap()
    };
    let pages = PAST_ANY_COMPUTER / 65536;
    let elements = PAST_ANY_COMPUTER / 8;
    let grows = format!("(drop (memory.grow (i64.const {pages})))");
    let fills = format!("(drop (table.grow $refs (ref.null func) (i64.const {elements})))");
    [
        ("a memory it grows", asks(1, &grows)),
        ("a table it grows", asks(1, &fills)),
        ("the memory it starts with", asks(pages, "")),
    ]
}

const LIMIT_PAST_ANY_COMPUTER: u64 = 2 * PAST_ANY_COMPUTER;

async fn run_once(runtime: &Runtime, wasm: &[u8]) -> Result<abi::ProgramReply, Fault> {
    let code = runtime.load(wasm).unwrap();
    let call = invocation(ProgramCall::Execute(Vec::new()));
    let mut fuel = runtime.limits().fuel;
    runtime
        .run(&code, call, &mut Bench::default(), &mut fuel)
        .await
}

#[tokio::test]
async fn a_computer_that_refuses_a_run_memory_its_networks_limit_allows_ends_the_node() {
    let runtime = Runtime::bounded(u64::MAX, LIMIT_PAST_ANY_COMPUTER);
    for (what, wasm) in asks_for_more_than_any_computer_has() {
        let run = AssertUnwindSafe(run_once(&runtime, &wasm)).catch_unwind();
        let ended = run.await.expect_err(what);
        let said = ended.downcast_ref::<String>().expect(what);
        assert!(
            said.starts_with("this computer refused a run memory that its network's limit allows"),
            "{what}: {said}"
        );
    }
}

#[tokio::test]
async fn where_no_limit_covers_all_a_run_holds_it_is_told_what_its_computer_refused() {
    let limits = Limits {
        fuel: None,
        memory_bytes: Some(LIMIT_PAST_ANY_COMPUTER),
    };
    let without_a_limit = Runtime::bounded(u64::MAX, u64::MAX);
    let from_before_tables_counted = Runtime::counted(limits);
    let on_a_halo = Runtime::new(limits);
    for runtime in [without_a_limit, from_before_tables_counted, on_a_halo] {
        for (what, wasm) in asks_for_more_than_any_computer_has() {
            let verdict = run_once(&runtime, &wasm).await;
            assert!(verdict.is_err(), "{what}: {verdict:?}");
        }
    }
}

#[tokio::test]
async fn a_growth_past_what_the_memorys_type_holds_is_refused_and_ends_no_node() {
    let runtime = Runtime::bounded(u64::MAX, LIMIT_PAST_ANY_COMPUTER);
    let grows =
        does("(if (i32.ne (memory.grow (i32.const 65535)) (i32.const -1)) (then (unreachable)))");
    assert_eq!(run_once(&runtime, &grows).await, Ok(Ok(())));
}

#[tokio::test]
async fn a_program_asks_the_kernel_only_inside_a_run() {
    let wasm = wat::parse_str(
        r#"
(module
  (import "ducktape" "host_call" (func $host_call (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (func $start (drop (call $host_call (i32.const 0) (i32.const 1))))
  (start $start)
  (func (export "alloc") (param i32) (result i32) i32.const 0)
  (func (export "call") (param i32 i32) (result i64) i64.const 0))
"#,
    )
    .unwrap();
    let (_, bench, verdict) = bounded_run(&wasm, ProgramCall::Init(Vec::new())).await;
    assert!(matches!(verdict, Err(Fault::Load(_))), "{verdict:?}");
    assert!(bench.seen.is_empty());
}

#[tokio::test]
async fn a_length_no_memory_holds_is_refused_before_it_is_read() {
    let asks = |bytes: i64| {
        wat::parse_str(format!(
            r#"
(module
  (import "ducktape" "host_call" (func $host_call (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (func (export "alloc") (param i32) (result i32) i32.const 0)
  (func (export "call") (param i32 i32) (result i64)
    (drop (call $host_call (i32.const 0) (i32.const {bytes})))
    (i64.const 0)))
"#
        ))
        .unwrap()
    };
    let runtime = Runtime::new(Limits::default());
    let code = runtime.load(&asks(-1)).unwrap();
    let mut bench = Bench::default();
    let verdict = runtime
        .run(
            &code,
            invocation(ProgramCall::Init(Vec::new())),
            &mut bench,
            &mut None,
        )
        .await;
    assert_eq!(verdict, Err(Fault::Trap("the run trapped".into())));
    assert!(bench.seen.is_empty());
    let (left, _, verdict) = bounded_run(&asks(-1), ProgramCall::Init(Vec::new())).await;
    assert_eq!((verdict, left), (spent_out(), Some(0)));
}

#[tokio::test]
async fn another_budget_runs_the_code_compiled_before_it() {
    let wide = Runtime::bounded(LEDGER_FUEL, 64 << 20);
    let code = wide.load(PROBE).unwrap();
    let narrow = wide.rebounded(LEDGER_FUEL, 2 << 20);
    let grows = || invocation(ProgramCall::Execute(script(vec![Step::Grow(64)])));
    let mut fits = Vec::new();
    for runtime in [&wide, &narrow] {
        let verdict = runtime
            .run(
                &code,
                grows(),
                &mut Bench::default(),
                &mut Some(LEDGER_FUEL),
            )
            .await;
        fits.push(verdict.is_ok());
    }
    assert_eq!(fits, [true, false]);
}

/// Descends as `DESCENDS` does, and moves bytes at each step.
const DESCENDS_MOVING: &str = r#"
(module
  (memory (export "memory") 80)
  (func (export "alloc") (param i32) (result i32) i32.const 65536)
  (func $down (param i32) (result i64)
    (memory.fill (i32.const 0) (i32.const 1) (i32.const 64))
    (if (result i64) (i32.eqz (local.get 0))
      (then (i64.const 0))
      (else (i64.add (i64.const 1) (call $down (i32.sub (local.get 0) (i32.const 1)))))))
  (func (export "call") (param i32 i32) (result i64)
    (drop (call $down (local.get 1)))
    (i64.const 0)))
"#;

#[tokio::test]
async fn a_run_without_limits_ends_the_same_on_what_was_compiled_for_limits() {
    let free = Runtime::counted(Limits::default());
    let limited = Runtime::bounded(1, 1);
    let run = async |code: &runtime::Code, call: ProgramCall| {
        let mut bench = Bench::default();
        let mut unmetered = None;
        let verdict = free
            .run(code, invocation(call), &mut bench, &mut unmetered)
            .await;
        format!("{verdict:?} {:?} {unmetered:?}", bench.fuel)
    };
    let made = |wasm: &[u8]| (free.load(wasm).unwrap(), limited.load(wasm).unwrap());
    let (own, other) = made(PROBE);
    for (name, steps) in ledger_scripts() {
        let bytes = script(steps);
        let call = || ProgramCall::Execute(bytes.clone());
        assert_eq!(
            run(&own, call()).await,
            run(&other, call()).await,
            "probe {name}"
        );
    }
    for (name, moves) in MOVES {
        let (own, other) = made(&does(moves));
        let call = || ProgramCall::Execute(Vec::new());
        assert_eq!(run(&own, call()).await, run(&other, call()).await, "{name}");
    }
    for (name, wasm) in [("plain", DESCENDS), ("moving", DESCENDS_MOVING)] {
        let (own, other) = made(&wat::parse_str(wasm).unwrap());
        let deepest = deepest_descent(&free, &own, None).await;
        assert_eq!(
            deepest_descent(&free, &other, None).await,
            deepest,
            "{name}"
        );
    }
}
