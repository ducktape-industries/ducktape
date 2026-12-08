//! target-used against cargo itself: a swept target dir keeps every unit its build used, so the same
//! build again is all fresh, and loses the units only an earlier run's build used.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use serde_json::Value;

fn put(root: &Path, path: &str, text: &str) {
    let at = root.join(path);
    fs::create_dir_all(at.parent().unwrap()).unwrap();
    fs::write(at, text).unwrap();
}

fn workspace() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let at = root.path();
    put(
        at,
        "ws/Cargo.toml",
        "[workspace]\nmembers = [\"a\", \"b\", \"c-dy\"]\nresolver = \"2\"\n",
    );
    put(
        at,
        "ws/a/Cargo.toml",
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nx = []\n",
    );
    put(
        at,
        "ws/a/build.rs",
        "fn main() {\n    println!(\"cargo:rustc-env=A=1\");\n}\n",
    );
    put(
        at,
        "ws/a/src/lib.rs",
        "pub fn a() -> usize {\n    env!(\"A\").len()\n}\n",
    );
    put(
        at,
        "ws/b/Cargo.toml",
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\ny = []\n\n[dependencies]\na = { path = \"../a\" }\n",
    );
    put(
        at,
        "ws/a/examples/ex.rs",
        "fn main() {\n    println!(\"{}\", a::a());\n}\n",
    );
    put(
        at,
        "ws/b/src/main.rs",
        "fn main() {\n    println!(\"b says {}\", a::a());\n}\n",
    );
    put(
        at,
        "ws/c-dy/Cargo.toml",
        "[package]\nname = \"c-dy\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\ncrate-type = [\"cdylib\"]\n\n[dependencies]\na = { path = \"../a\" }\n",
    );
    put(
        at,
        "ws/c-dy/src/lib.rs",
        "#[no_mangle]\npub extern \"C\" fn c() -> usize {\n    a::a()\n}\n",
    );
    root
}

fn record(root: &Path) -> PathBuf {
    root.join("used")
}

fn target(root: &Path) -> PathBuf {
    root.join("target")
}

fn target_used(root: &Path, args: &[&str]) -> Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_target-used"))
        .args(args)
        .current_dir(root.join("ws"))
        .env("CARGO_TARGET_DIR", target(root))
        .env("TARGET_USED", record(root))
        .env_remove("RUSTFLAGS")
        .output()
        .unwrap()
}

fn ran(root: &Path, args: &[&str]) {
    let output = target_used(root, args);
    assert!(output.status.success(), "{args:?}: {output:?}");
}

fn kept(root: &Path) -> Vec<Value> {
    let mut messages = Vec::new();
    for file in fs::read_dir(record(root)).unwrap() {
        let text = fs::read_to_string(file.unwrap().path()).unwrap();
        messages.extend(
            text.lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap()),
        );
    }
    messages
}

fn hashes_of_files(messages: &[Value], target: &str) -> Vec<String> {
    let artifacts = messages
        .iter()
        .filter(|message| message["target"]["name"] == target);
    let files = artifacts.flat_map(|message| message["filenames"].as_array().unwrap().clone());
    files
        .filter_map(|file| {
            let name = Path::new(file.as_str()?).file_name()?.to_str()?.to_owned();
            let stem = name.split_once('.').map_or(name.as_str(), |(stem, _)| stem);
            stem.rsplit_once('-').map(|(_, hash)| hash.to_owned())
        })
        .collect()
}

fn names_under(folder: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let Ok(listed) = fs::read_dir(folder) else {
        return names;
    };
    for entry in listed {
        let entry = entry.unwrap();
        names.push(entry.file_name().to_string_lossy().into_owned());
        if entry.file_type().unwrap().is_dir() {
            names.extend(names_under(&entry.path()));
        }
    }
    names
}

#[test]
fn a_swept_target_keeps_what_its_build_used_so_the_same_build_again_is_all_fresh() {
    let root = workspace();
    ran(root.path(), &["cargo", "build"]);
    ran(root.path(), &["cargo", "test", "--no-run"]);
    ran(root.path(), &["sweep"]);
    ran(root.path(), &["cargo", "build"]);
    ran(root.path(), &["cargo", "test", "--no-run"]);
    let artifacts: Vec<Value> = (kept(root.path()).into_iter())
        .filter(|message| message["reason"] == "compiler-artifact")
        .collect();
    assert!(!artifacts.is_empty());
    let unfresh: Vec<&Value> = (artifacts.iter())
        .filter(|message| message["fresh"] != true)
        .collect();
    assert!(unfresh.is_empty(), "built again after a sweep: {unfresh:?}");
}

#[test]
fn a_sweep_removes_the_units_only_an_earlier_runs_build_used() {
    let root = workspace();
    ran(
        root.path(),
        &["cargo", "build", "-p", "a", "--features", "x"],
    );
    let earlier = hashes_of_files(&kept(root.path()), "a");
    assert!(!earlier.is_empty());
    ran(root.path(), &["sweep"]);
    ran(root.path(), &["cargo", "build"]);
    ran(root.path(), &["sweep"]);
    let left = names_under(&target(root.path()));
    let still_there: Vec<&String> = (left.iter())
        .filter(|name| earlier.iter().any(|hash| name.contains(hash.as_str())))
        .collect();
    assert!(
        still_there.is_empty(),
        "left after the sweep: {still_there:?}"
    );
    ran(root.path(), &["cargo", "build"]);
    let rebuilt = (kept(root.path()).into_iter())
        .filter(|message| message["reason"] == "compiler-artifact")
        .any(|message| message["fresh"] != true);
    assert!(!rebuilt, "the second run's units left with the first's");
}

fn built_again(root: &Path) -> Vec<Value> {
    (kept(root).into_iter())
        .filter(|message| message["reason"] == "compiler-artifact")
        .filter(|message| message["fresh"] != true)
        .collect()
}

#[test]
fn a_swept_target_keeps_the_examples_its_build_used() {
    let root = workspace();
    ran(root.path(), &["cargo", "build", "--examples"]);
    ran(root.path(), &["sweep"]);
    ran(root.path(), &["cargo", "build", "--examples"]);
    let unfresh = built_again(root.path());
    assert!(unfresh.is_empty(), "built again after a sweep: {unfresh:?}");
}

#[test]
fn a_bin_built_in_two_configurations_in_one_run_keeps_both_after_a_sweep() {
    let root = workspace();
    ran(root.path(), &["cargo", "build", "-p", "b"]);
    ran(
        root.path(),
        &["cargo", "build", "-p", "b", "--features", "y"],
    );
    ran(root.path(), &["sweep"]);
    ran(root.path(), &["cargo", "build", "-p", "b"]);
    ran(
        root.path(),
        &["cargo", "build", "-p", "b", "--features", "y"],
    );
    let unfresh = built_again(root.path());
    assert!(unfresh.is_empty(), "built again after a sweep: {unfresh:?}");
}

#[test]
fn a_recorded_call_passes_the_builds_own_output_through_without_cargos_messages() {
    let root = workspace();
    let output = target_used(root.path(), &["cargo", "run", "-q", "-p", "b"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "b says 1\n");
    assert!(!kept(root.path()).is_empty());
}

#[test]
fn a_call_that_names_its_own_message_format_is_refused_before_cargo_runs() {
    let root = workspace();
    let output = target_used(root.path(), &["cargo", "build", "--message-format=short"]);
    assert!(!output.status.success());
    assert!(!target(root.path()).exists());
}

#[test]
fn a_sweep_with_no_call_kept_is_refused_and_removes_nothing() {
    let root = workspace();
    ran(root.path(), &["cargo", "build"]);
    fs::remove_dir_all(record(root.path())).unwrap();
    let before = names_under(&target(root.path()));
    let output = target_used(root.path(), &["sweep"]);
    assert!(!output.status.success());
    assert_eq!(names_under(&target(root.path())), before);
}

#[test]
fn a_failed_call_passes_cargos_exit_code_on() {
    let root = workspace();
    let output = target_used(root.path(), &["cargo", "build", "-p", "no-such-package"]);
    assert_eq!(output.status.code(), Some(101));
}
