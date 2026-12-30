//! target-used against cargo itself: a swept target dir keeps every unit its build used, so the same
//! build again is all fresh, and loses the units only an earlier run's build used. Each unit of the
//! workspace keeps one incremental session, which its next build takes up, and rustdoc is asked for the
//! documentation tests of a library whose docs hold code, and of no other. Of a git dependency's checkouts
//! a sweep leaves the one its build used. A crate of a registry is built where the toolchain holds it, or else
//! where cargo unpacked it, and is there whenever what was built from it runs.
//! Each test has a cargo home of its own.
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt as _;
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

fn cargo_home(root: &Path) -> PathBuf {
    root.join("home")
}

fn moved(root: &Path) -> PathBuf {
    root.join("moved")
}

/// What the toolchain holds unpacked, in the folder it was made in or the one it has moved to.
fn crates(root: &Path) -> PathBuf {
    match moved(root).is_dir() {
        true => moved(root),
        false => root.join("crates"),
    }
}

fn target_used(root: &Path, args: &[&str]) -> Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_target-used"))
        .args(args)
        .current_dir(root.join("ws"))
        .env("CARGO_TARGET_DIR", target(root))
        .env("CARGO_HOME", cargo_home(root))
        .env("TARGET_USED", record(root))
        .env("CRATES", crates(root))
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

fn sessions(root: &Path) -> PathBuf {
    target(root).join("debug/incremental")
}

fn folders_in(folder: &Path) -> Vec<PathBuf> {
    let listed = fs::read_dir(folder).unwrap();
    (listed.map(|entry| entry.unwrap().path()))
        .filter(|path| path.is_dir())
        .collect()
}

fn session_of(unit: &Path) -> PathBuf {
    let sessions: Vec<PathBuf> = (folders_in(unit).iter())
        .flat_map(|folder| folders_in(folder))
        .collect();
    let [only] = sessions.as_slice() else {
        panic!("{} holds {sessions:?}", unit.display());
    };
    only.clone()
}

fn code_of(unit: &Path) -> BTreeSet<u64> {
    let files = fs::read_dir(session_of(unit)).unwrap();
    (files.map(|file| file.unwrap()))
        .filter(|file| file.path().extension().is_some_and(|kind| kind == "o"))
        .map(|file| file.metadata().unwrap().ino())
        .collect()
}

#[test]
fn a_units_next_build_takes_up_the_one_session_a_sweep_leaves_it() {
    let root = workspace();
    let lib = "pub mod kept {\n    pub fn a() -> usize {\n        env!(\"A\").len()\n    }\n}\npub use kept::a;\n";
    put(root.path(), "ws/a/src/lib.rs", lib);
    ran(root.path(), &["cargo", "build"]);
    ran(root.path(), &["cargo", "test", "--no-run"]);
    ran(root.path(), &["sweep"]);
    let before: Vec<(PathBuf, BTreeSet<u64>)> = (folders_in(&sessions(root.path())).into_iter())
        .map(|unit| (unit.clone(), code_of(&unit)))
        .collect();
    let named = |unit: &Path| unit.file_name().unwrap().to_str().unwrap().to_owned();
    assert!(before.iter().any(|(unit, _)| named(unit) == "c_dy"));
    let edited =
        format!("{lib}pub mod more {{\n    pub fn more() -> usize {{\n        2\n    }}\n}}\n");
    put(root.path(), "ws/a/src/lib.rs", &edited);
    ran(root.path(), &["cargo", "build"]);
    ran(root.path(), &["cargo", "test", "--no-run"]);
    ran(root.path(), &["sweep"]);
    let units: BTreeSet<PathBuf> = folders_in(&sessions(root.path())).into_iter().collect();
    let expected: BTreeSet<PathBuf> = before.iter().map(|(unit, _)| unit.clone()).collect();
    assert_eq!(units, expected);
    let of_a = |unit: &Path| named(unit).starts_with("a-");
    for (unit, code) in before.iter().filter(|(unit, _)| of_a(unit)) {
        let again = code_of(unit).intersection(code).count();
        assert!(again > 0, "{} was built from nothing", unit.display());
    }
}

#[test]
fn a_release_build_keeps_no_session() {
    let root = workspace();
    ran(root.path(), &["cargo", "build", "--release"]);
    let kept = target(root.path()).join("release/incremental");
    assert_eq!(names_under(&kept), Vec::<String>::new());
}

#[test]
fn documentation_tests_run_where_the_docs_hold_code_and_rustdoc_is_asked_nowhere_else() {
    let root = workspace();
    let asked = ["cargo", "test", "--doc"];
    let said = |output: &Output| String::from_utf8_lossy(&output.stdout).into_owned();
    let none = target_used(root.path(), &asked);
    assert!(none.status.success(), "{none:?}");
    assert!(!said(&none).contains("running"), "{none:?}");
    let tested = "/// ```\n/// assert_eq!(a::a(), 1);\n/// ```\npub fn a() -> usize {\n    env!(\"A\").len()\n}\n";
    put(root.path(), "ws/a/src/lib.rs", tested);
    let one = target_used(root.path(), &asked);
    assert!(one.status.success(), "{one:?}");
    assert!(said(&one).contains("running 1 test"), "{one:?}");
    put(root.path(), "ws/a/src/lib.rs", &tested.replace("1)", "2)"));
    assert!(!target_used(root.path(), &asked).status.success());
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

fn git(at: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(at)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn dependency(root: &Path) -> PathBuf {
    let at = root.join("dep");
    put(
        &at,
        "Cargo.toml",
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    git(&at, &["init", "-q"]);
    at
}

fn committed(dependency: &Path, lib: &str) -> String {
    put(dependency, "src/lib.rs", lib);
    git(dependency, &["add", "-A"]);
    git(dependency, &["commit", "-q", "-m", "one more"]);
    git(dependency, &["rev-parse", "HEAD"])
}

fn pinned(root: &Path, dependency: &Path, commit: &str) {
    let manifest = format!(
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\na = {{ path = \"../a\" }}\ndep = {{ git = \"file://{}\", rev = \"{commit}\" }}\n",
        dependency.display()
    );
    put(root, "ws/b/Cargo.toml", &manifest);
}

fn commits_checked_out(root: &Path) -> Vec<String> {
    let repositories = folders_in(&cargo_home(root).join("git/checkouts"));
    (repositories.iter())
        .flat_map(|repository| folders_in(repository))
        .map(|checkout| checkout.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn a_sweep_leaves_the_checkout_its_build_used_and_none_of_an_earlier_pin() {
    let root = workspace();
    let dep = dependency(root.path());
    let earlier = committed(&dep, "pub fn dep() {}\n");
    pinned(root.path(), &dep, &earlier);
    ran(root.path(), &["cargo", "build"]);
    ran(root.path(), &["sweep"]);
    assert_eq!(commits_checked_out(root.path()).len(), 1);
    let now = committed(&dep, "pub fn dep() -> u8 {\n    1\n}\n");
    pinned(root.path(), &dep, &now);
    ran(root.path(), &["cargo", "build"]);
    assert_eq!(commits_checked_out(root.path()).len(), 2);
    ran(root.path(), &["sweep"]);
    let left = commits_checked_out(root.path());
    assert!(
        left.len() == 1 && now.starts_with(&left[0]),
        "{now} built, {left:?} left"
    );
    ran(root.path(), &["cargo", "build"]);
    let unfresh = built_again(root.path());
    assert!(unfresh.is_empty(), "built again after a sweep: {unfresh:?}");
    pinned(root.path(), &dep, &earlier);
    ran(root.path(), &["cargo", "build", "--offline"]);
}

fn ran_in(at: &Path, program: &str, args: &[&str]) -> String {
    let output = (std::process::Command::new(program).args(args))
        .current_dir(at)
        .output()
        .unwrap();
    assert!(output.status.success(), "{program} {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

const REMEMBERS_ITS_FOLDER: &str = r#"fn main() {
    let real = std::fs::canonicalize(std::env::var("CARGO_MANIFEST_DIR").unwrap()).unwrap();
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=WAS_IN={}", real.display());
}
"#;

fn registry_with(root: &Path, crates: &[&str]) {
    let registry = root.join("registry");
    for name in crates {
        let folder = format!("{name}-0.1.0");
        let archive = format!("{folder}.crate");
        let manifest =
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
        put(&registry, &format!("{folder}/Cargo.toml"), &manifest);
        put(
            &registry,
            &format!("{folder}/build.rs"),
            REMEMBERS_ITS_FOLDER,
        );
        put(
            &registry,
            &format!("{folder}/src/lib.rs"),
            "pub const WAS_IN: &str = env!(\"WAS_IN\");\n",
        );
        ran_in(&registry, "tar", &["czf", &archive, &folder]);
        fs::remove_dir_all(registry.join(&folder)).unwrap();
        let said = ran_in(&registry, "sha256sum", &[&archive]);
        let sum = said.split_whitespace().next().unwrap();
        let line = format!(
            "{{\"name\":\"{name}\",\"vers\":\"0.1.0\",\"deps\":[],\"cksum\":\"{sum}\",\"features\":{{}},\"yanked\":false}}\n"
        );
        let index = format!("index/{}/{}/{name}", &name[..2], &name[2..4]);
        put(&registry, &index, &line);
    }
    let config = format!(
        "[source.crates-io]\nreplace-with = \"here\"\n\n[source.here]\nlocal-registry = \"{}\"\n",
        registry.display()
    );
    put(root, "ws/.cargo/config.toml", &config);
    let needs: String = (crates.iter())
        .map(|name| format!("{name} = \"0.1\"\n"))
        .collect();
    let manifest = format!(
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\na = {{ path = \"../a\" }}\n{needs}"
    );
    put(root, "ws/b/Cargo.toml", &manifest);
}

fn unpacked(root: &Path) -> PathBuf {
    let registries = folders_in(&cargo_home(root).join("registry/src"));
    let [only] = registries.as_slice() else {
        panic!("one registry, not {registries:?}");
    };
    only.clone()
}

/// The toolchain gets a crate as this cargo home unpacked it.
fn held_by_the_toolchain(root: &Path, folder: &str) -> PathBuf {
    let own = unpacked(root);
    let held = crates(root).join(own.file_name().unwrap());
    fs::create_dir_all(&held).unwrap();
    ran_in(&own, "cp", &["-a", folder, held.to_str().unwrap()]);
    held.join(folder)
}

fn with_a_program_that_says_where_its_crates_were() -> tempfile::TempDir {
    let root = workspace();
    registry_with(root.path(), &["held", "lacked"]);
    let says = "fn main() {\n    println!(\"{}\\n{}\", held::WAS_IN, lacked::WAS_IN);\n}\n";
    put(root.path(), "ws/b/src/main.rs", says);
    ran(root.path(), &["cargo", "build"]);
    root
}

/// The folders the program's crates were in when they were compiled, as it says once it is built again in this
/// target dir.
fn remembered(root: &Path, target: &Path) -> Vec<PathBuf> {
    let into = target.to_str().unwrap();
    ran(root, &["cargo", "build", "--offline", "--target-dir", into]);
    let program = target.join("debug/b");
    let said = ran_in(root, program.to_str().unwrap(), &[]);
    said.lines().map(PathBuf::from).collect()
}

fn real(folders: [&Path; 2]) -> Vec<PathBuf> {
    folders
        .map(|folder| fs::canonicalize(folder).unwrap())
        .into()
}

#[test]
fn a_crate_is_built_where_the_toolchain_holds_it_and_unpacked_where_it_lacks_it() {
    let root = with_a_program_that_says_where_its_crates_were();
    let own = unpacked(root.path());
    let held = held_by_the_toolchain(root.path(), "held-0.1.0");
    let [here, lacked] = ["held-0.1.0", "lacked-0.1.0"].map(|folder| own.join(folder));
    fs::remove_dir_all(target(root.path())).unwrap();

    let said = remembered(root.path(), &target(root.path()));
    assert_eq!(said, real([&held, &lacked]));
    assert_eq!(fs::read_link(&here).unwrap(), held);
    assert!(fs::read_link(&lacked).is_err());

    ran(root.path(), &["sweep"]);
    ran(root.path(), &["cargo", "build"]);
    let unfresh = built_again(root.path());
    assert!(unfresh.is_empty(), "built again after a sweep: {unfresh:?}");
}

#[test]
fn a_crate_stays_where_it_was_unpacked_and_built_when_the_toolchain_gets_it_too() {
    let root = with_a_program_that_says_where_its_crates_were();
    let own = unpacked(root.path());
    held_by_the_toolchain(root.path(), "held-0.1.0");
    ran(root.path(), &["sweep"]);

    let there = ["held-0.1.0", "lacked-0.1.0"].map(|folder| own.join(folder));
    for target in ["target", "another-target"] {
        let said = remembered(root.path(), &root.path().join(target));
        assert_eq!(said, real([&there[0], &there[1]]), "{target}");
    }
    assert!(fs::read_link(&there[0]).is_err());
}

#[test]
fn a_crate_the_toolchain_moved_or_lacks_now_is_built_again_where_it_is_in_every_target_dir() {
    let root = with_a_program_that_says_where_its_crates_were();
    let own = unpacked(root.path());
    let held = held_by_the_toolchain(root.path(), "held-0.1.0");
    let [here, lacked] = ["held-0.1.0", "lacked-0.1.0"].map(|folder| own.join(folder));
    fs::remove_dir_all(target(root.path())).unwrap();
    fs::remove_dir_all(&own).unwrap();
    let everywhere = |held: &Path| {
        let targets = ["target", "another-target"].map(|target| root.path().join(target));
        let said = std::thread::scope(|calls| {
            let beside = targets
                .each_ref()
                .map(|target| calls.spawn(|| remembered(root.path(), target)));
            beside.map(|call| call.join().unwrap())
        });
        assert_eq!(said, [real([held, &lacked]), real([held, &lacked])]);
    };
    everywhere(&held);

    fs::rename(crates(root.path()), moved(root.path())).unwrap();
    let held = moved(root.path())
        .join(own.file_name().unwrap())
        .join("held-0.1.0");
    everywhere(&held);

    fs::remove_dir_all(&held).unwrap();
    everywhere(&here);
    assert!(fs::read_link(&here).is_err());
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
