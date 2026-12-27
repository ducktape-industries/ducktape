//! What a function's opening says of its frame on each processor, that every fixture opens so, and
//! that a run descends as deep as its count lets it however short the stack its engine starts with.
use abi::{Cause, Env, HostOp, HostReply, Invocation, Origin, ProgramCall, Roles};
use wasmtime::{Engine, Module};

use super::{WAY_INTO_THE_PROGRAM, aarch64, needed, x86_64};
use crate::{COUNTED_NATIVE_STACK, Code, DEPTH_UNITS, Fault, Host, Limits, Runtime, Side, reserve};

const SHORT: usize = 128 << 10;

#[test]
fn an_x86_64_function_says_its_frame_as_it_opens() {
    const SET_UP: &str = "55 4889e5 4c8b5708 4d8b5218";
    let opens = |rest: &str| {
        let hex: String = format!("{SET_UP} {rest}").split_whitespace().collect();
        let byte = |at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap();
        x86_64::checked(&(0..hex.len()).step_by(2).map(byte).collect::<Vec<u8>>())
    };
    assert_eq!(opens("4983c220 4c3bd4 0f8775000000"), Some(0x20));
    assert_eq!(opens("4981c2a0000000 4c3bd4 0f8775000000"), Some(0xa0));
    let big = "4c3bd4 0f87bde00200 4981c220800000 4c3bd4 0f87afe00200";
    assert_eq!(opens(big), Some(0x8020));
    for unread in ["", "c3", "4983c220 c3", "4983c2e0 4c3bd4 0f8775000000"] {
        assert_eq!(opens(unread), None, "{unread}");
    }
}

#[test]
fn an_aarch64_function_says_its_frame_as_it_opens() {
    const SET_UP: [u32; 4] = [0xa9bf_7bfd, 0x9100_03fd, 0xf840_8050, 0xf841_8210];
    const CHECK: [u32; 2] = [0xeb30_63ff, 0x5400_03e3];
    let read = |words: &[&[u32]]| {
        let words = words.concat();
        let code: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        aarch64::checked(&code)
    };
    let adds: [(&[u32], u64); 6] = [
        (&[0x9100_8210], 0x20),
        (&[0x9140_0610], 0x1000),
        (&[0xd282_0c11, 0x8b31_6210], 0x1060),
        (&[0x5284_6a11, 0x72a0_0031, 0x8b31_6210], 0x12350),
        (&[0xb271_07f1, 0x8b31_6210], 0x18000),
        (&[0xd2a0_2011, 0x8b31_6210], 0x100_0000),
    ];
    for (add, frame) in adds {
        assert_eq!(read(&[&SET_UP, add, &CHECK]), Some(frame));
        assert_eq!(read(&[&SET_UP, &CHECK, add, &CHECK]), Some(frame));
        for signs in [0xd503_231f, 0xd503_233f, 0xd503_235f, 0xd503_237f] {
            assert_eq!(read(&[&[signs], &SET_UP, add, &CHECK]), Some(frame));
        }
        assert_eq!(read(&[&SET_UP, add]), None);
        assert_eq!(read(&[add, &CHECK]), None);
    }
}

#[test]
fn a_run_needs_all_its_units_pay_for_and_the_frame_that_is_refused() {
    let units = u64::from(DEPTH_UNITS);
    let need = |functions: &[(u64, u32)]| needed(functions.iter().copied()) as u64;
    assert_eq!(need(&[]), WAY_INTO_THE_PROGRAM);
    assert_eq!(need(&[(48, 4)]), 12 * units + 48 + WAY_INTO_THE_PROGRAM);
    let one_is_never_paid_for = need(&[(48, 4), (9_000, DEPTH_UNITS + 1)]);
    assert_eq!(
        one_is_never_paid_for,
        12 * units + 9_000 + WAY_INTO_THE_PROGRAM
    );
}

#[test]
fn every_fixture_is_measured_and_fits_the_stack_each_counted_run_has() {
    for runtime in [Runtime::counted(Limits::default()), Runtime::bounded(1, 1)] {
        for (name, wasm) in fixture_wasm::ALL {
            let source = runtime.source(wasm).unwrap();
            let module = Module::new(&runtime.engine, &source.wasm).unwrap();
            let stack = source.measured(module).stack;
            assert!(stack > WAY_INTO_THE_PROGRAM as usize, "{name}: {stack}");
            assert!(stack <= COUNTED_NATIVE_STACK, "{name}: {stack}");
        }
    }
}

struct Unasked;

#[async_trait::async_trait]
impl Host for Unasked {
    fn version(&self) -> u64 {
        abi::version::Version::NEWEST as u64
    }

    async fn call(&mut self, op: HostOp, _: &mut Option<u64>) -> HostReply {
        panic!("a program that only descends asked {op:?}")
    }
}

fn descends(kept: u32, times: u32) -> Vec<u8> {
    let kept = kept as usize;
    let load = "(i64.load (i32.const 0))\n".repeat(kept);
    let add = "i64.add\n".repeat(kept);
    let text = format!(
        r#"
(module
  (memory (export "memory") 1)
  (data (i32.const 32768) "\01")
  (func (export "alloc") (param i32) (result i32) i32.const 0)
  (func $down (param i32) (result i64)
    (if (result i64) (i32.eqz (local.get 0))
      (then i64.const 0)
      (else {load} (call $down (i32.sub (local.get 0) (i32.const 1))) {add})))
  (func (export "call") (param i32 i32) (result i64)
    (drop (call $down (i32.const {times})))
    i64.const 140737488355329))
"#
    );
    wat::parse_str(text).unwrap()
}

async fn runs_out(runtime: &Runtime, code: &Code) -> bool {
    let env = Env {
        network: Vec::new(),
        height: 1,
        time: 1,
        me: "descends".into(),
        origin: Origin::External(Vec::new()),
        sender: None,
        roles: Roles::default(),
        cause: Cause::Direct,
    };
    let call = ProgramCall::Execute(Vec::new());
    let asked = Invocation { env, call };
    let verdict = runtime.run(code, asked, &mut Unasked, &mut None).await;
    match verdict {
        Ok(Ok(())) => false,
        Err(Fault::Trap(said)) if said == "the run trapped: call stack exhausted" => true,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_run_descends_as_deep_as_its_count_lets_it_from_an_engine_of_a_short_stack() {
    let mut runtime = Runtime::counted(Limits::default());
    let mut config = runtime.engine.config().clone();
    reserve(&mut config, SHORT);
    runtime.engine = Engine::new(&config).unwrap();
    for kept in [1, 300, 4_200] {
        let (entry_charge, charge) = (4, kept + 4);
        let deepest = (DEPTH_UNITS - entry_charge) / charge - 1;
        let (reaches, goes_past) = (descends(kept, deepest), descends(kept, deepest + 1));
        let code = runtime.load(&reaches).unwrap();
        assert!(!runs_out(&runtime, &code).await, "{kept} kept");
        let code = runtime.load(&goes_past).unwrap();
        assert!(runs_out(&runtime, &code).await, "{kept} kept");

        let wasm = runtime.source(&reaches).unwrap().wasm;
        let on_the_short_stack = Module::new(&runtime.engine, &wasm).unwrap();
        let code = runtime.code(on_the_short_stack, Side::Chain);
        assert!(runs_out(&runtime, &code).await, "{kept} kept");
    }
}
