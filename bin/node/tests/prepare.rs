//! `ducktape prepare` as the node starts it: one code on its stdin, what each engine made of it kept
//! in the folder it is given, and an end of its own past the memory it may hold.
use std::io::Write as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use runtime::prepare::Job;
use runtime::{Runtime, heap};

fn job(functions: usize, memory_bytes: u64) -> Job {
    let one = "(func (param i32) (local i64) (local.set 1 (i64.const 1)))";
    let engines = [
        Runtime::counted(runtime::Limits::default()),
        Runtime::bounded(1, 1 << 20),
    ];
    Job {
        code: format!("of-{functions}-functions"),
        engines: engines.iter().map(Runtime::recipe).collect(),
        memory_bytes,
        wasm: wat::parse_str(format!("(module {})", one.repeat(functions))).unwrap(),
    }
}

fn started(images: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_ducktape"))
        .arg("prepare")
        .arg(images)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap()
}

fn code_of(job: &Job, images: &Path) -> Option<i32> {
    let mut child = started(images);
    let mut asked = child.stdin.take().unwrap();
    asked.write_all(&abi::encode(job)).unwrap();
    let ended = child.wait().unwrap();
    drop(asked);
    ended.code()
}

#[test]
fn a_code_is_kept_for_every_engine_and_one_past_its_memory_ends_saying_so() {
    let dir = tempfile::tempdir().unwrap();
    let enough = job(100, 1 << 30);
    assert!(!enough.is_kept(dir.path()));
    assert_eq!(code_of(&enough, dir.path()), Some(0));
    assert!(enough.is_kept(dir.path()));
    let short = job(1_000, 1 << 20);
    assert_eq!(code_of(&short, dir.path()), Some(heap::PAST));
    assert!(!short.is_kept(dir.path()));
}

#[test]
fn a_preparation_ends_with_the_node_that_asked_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let endless = Job {
        wasm: fixture_wasm::endless(),
        ..job(1, u64::MAX)
    };
    let mut child = started(dir.path());
    let mut asked = child.stdin.take().unwrap();
    asked.write_all(&abi::encode(&endless)).unwrap();
    drop(asked);
    assert!(!child.wait().unwrap().success());
}
