#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::process::Command;

fn statistics(options: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_ducktape"))
        .arg("version")
        .env_remove("LD_PRELOAD")
        .env("MALLOC_CONF", format!("stats_print:true{options}"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    String::from_utf8(output.stderr).unwrap()
}

fn arenas(options: &str) -> String {
    let statistics = statistics(options);
    let told = statistics
        .lines()
        .find(|line| line.contains("opt.narenas:"));
    told.expect(&statistics).to_owned()
}

#[test]
fn the_linux_gnu_binary_uses_jemalloc_without_a_preload() {
    let statistics = statistics("");
    assert!(
        statistics.contains("___ Begin jemalloc statistics ___"),
        "{statistics}"
    );
}

#[test]
fn a_node_keeps_one_arena_a_core() {
    assert_eq!(arenas(""), arenas(",narenas_ratio:1"));
}
