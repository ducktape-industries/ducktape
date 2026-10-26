#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::process::Command;

#[test]
fn the_linux_gnu_binary_uses_jemalloc_without_a_preload() {
    let output = Command::new(env!("CARGO_BIN_EXE_ducktape"))
        .arg("version")
        .env_remove("LD_PRELOAD")
        .env("MALLOC_CONF", "stats_print:true")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    let statistics = String::from_utf8(output.stderr).unwrap();
    assert!(
        statistics.contains("___ Begin jemalloc statistics ___"),
        "{statistics}"
    );
}
