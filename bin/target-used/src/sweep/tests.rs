use super::*;

const LIB_USED: &str = "0123456789abcdef";
const LIB_STALE: &str = "fedcba9876543210";
const BIN_USED: &str = "1111111111111111";
const BIN_STALE: &str = "2222222222222222";
const SCRIPT_USED: &str = "3333333333333333";
const RUN_USED: &str = "4444444444444444";
const CHECK_STALE: &str = "5555555555555555";
const CDYLIB_PACKAGE: &str = "6666666666666666";
const BIN_OTHER_CONFIG: &str = "7777777777777777";
const EXAMPLE_USED: &str = "8888888888888888";
const EXAMPLE_STALE: &str = "9999999999999999";

fn profile() -> PathBuf {
    PathBuf::from("/cache/target/debug")
}

fn entry(place: Place, name: &str, inode: u64) -> Entry {
    Entry {
        place,
        name: name.to_owned(),
        inode: (1, inode),
        holds: Vec::new(),
    }
}

fn fingerprint(name: &str, inode: u64, holds: &[&str]) -> Entry {
    Entry {
        holds: holds.iter().map(|held| (*held).to_owned()).collect(),
        ..entry(Place::Fingerprint, name, inode)
    }
}

fn sessions(name: &str, inode: u64, holds: &[&str]) -> Entry {
    Entry {
        place: Place::Incremental,
        ..fingerprint(name, inode, holds)
    }
}

fn artifact(target: &str, files: &[(&str, u64)]) -> Kept {
    Kept::CompilerArtifact {
        filenames: files.iter().map(|(file, _)| profile().join(file)).collect(),
        executable: None,
        target: Target {
            name: target.to_owned(),
        },
        inodes: files.iter().map(|(_, inode)| (1, *inode)).collect(),
        manifest_path: PathBuf::from("/ws/Cargo.toml"),
    }
}

fn leaving(dir: &ProfileDir, kept: &[Kept]) -> BTreeSet<PathBuf> {
    removed(dir, kept).into_iter().collect()
}

fn at(path: &str) -> PathBuf {
    profile().join(path)
}

fn paths(paths: &[String]) -> BTreeSet<PathBuf> {
    paths.iter().map(|path| at(path)).collect()
}

#[test]
fn a_unit_no_kept_call_names_leaves_with_its_fingerprint_and_a_used_one_stays() {
    let dir = ProfileDir {
        at: profile(),
        entries: vec![
            entry(Place::Deps, &format!("liba-{LIB_USED}.rmeta"), 1),
            entry(Place::Deps, &format!("liba-{LIB_USED}.rlib"), 2),
            entry(Place::Deps, &format!("a-{LIB_USED}.d"), 3),
            entry(Place::Deps, &format!("liba-{LIB_STALE}.rmeta"), 4),
            entry(Place::Deps, &format!("liba-{LIB_STALE}.rlib"), 5),
            entry(Place::Deps, &format!("a-{LIB_STALE}.d"), 6),
            entry(Place::Deps, &format!("a-{LIB_USED}.passed"), 9),
            entry(Place::Deps, &format!("a-{LIB_STALE}.passed"), 10),
            fingerprint(
                &format!("a-{LIB_USED}"),
                7,
                &["lib-a", "lib-a.json", "dep-lib-a"],
            ),
            fingerprint(
                &format!("a-{LIB_STALE}"),
                8,
                &["lib-a", "lib-a.json", "dep-lib-a"],
            ),
        ],
    };
    let kept = [artifact(
        "a",
        &[(&format!("deps/liba-{LIB_USED}.rmeta"), 1)],
    )];
    let expected = paths(&[
        format!("deps/liba-{LIB_STALE}.rmeta"),
        format!("deps/liba-{LIB_STALE}.rlib"),
        format!("deps/a-{LIB_STALE}.d"),
        format!("deps/a-{LIB_STALE}.passed"),
        format!(".fingerprint/a-{LIB_STALE}"),
    ]);
    assert_eq!(leaving(&dir, &kept), expected);
}

#[test]
fn an_uplifted_file_stays_with_the_used_unit_it_links_and_leaves_with_a_stale_one() {
    let dir = ProfileDir {
        at: profile(),
        entries: vec![
            entry(Place::Root, "b", 10),
            entry(Place::Deps, &format!("b-{BIN_USED}"), 10),
            entry(Place::Root, "old", 11),
            entry(Place::Deps, &format!("old-{BIN_STALE}"), 11),
            entry(Place::Root, "b.d", 12),
            entry(Place::Root, ".cargo-lock", 13),
            fingerprint(&format!("b-{BIN_USED}"), 14, &["bin-b"]),
            fingerprint(&format!("old-{BIN_STALE}"), 15, &["bin-old"]),
        ],
    };
    let kept = [artifact("b", &[("b", 10)])];
    let expected = paths(&[
        format!("deps/old-{BIN_STALE}"),
        format!(".fingerprint/old-{BIN_STALE}"),
        "old".to_owned(),
    ]);
    assert_eq!(leaving(&dir, &kept), expected);
}

#[test]
fn a_bin_built_in_two_configurations_in_one_run_keeps_both() {
    let dir = ProfileDir {
        at: profile(),
        entries: vec![
            entry(Place::Root, "f", 61),
            entry(Place::Deps, &format!("f-{BIN_USED}"), 60),
            entry(Place::Deps, &format!("f-{BIN_OTHER_CONFIG}"), 61),
            fingerprint(&format!("f-{BIN_USED}"), 62, &["bin-f"]),
            fingerprint(&format!("f-{BIN_OTHER_CONFIG}"), 63, &["bin-f"]),
        ],
    };
    let kept = [artifact("f", &[("f", 60)]), artifact("f", &[("f", 61)])];
    assert_eq!(leaving(&dir, &kept), BTreeSet::new());
}

#[test]
fn an_example_cargo_names_by_its_hard_link_keeps_its_unit_and_a_stale_one_leaves() {
    let dir = ProfileDir {
        at: profile(),
        entries: vec![
            entry(Place::Examples, "ex", 50),
            entry(Place::Examples, &format!("ex-{EXAMPLE_USED}"), 50),
            entry(Place::Examples, &format!("ex-{EXAMPLE_USED}.d"), 51),
            entry(Place::Examples, "ex.d", 52),
            entry(Place::Examples, &format!("ex-{EXAMPLE_STALE}"), 53),
            entry(Place::Examples, &format!("ex-{EXAMPLE_STALE}.d"), 54),
            fingerprint(&format!("a-{EXAMPLE_USED}"), 55, &["example-ex"]),
            fingerprint(&format!("a-{EXAMPLE_STALE}"), 56, &["example-ex"]),
        ],
    };
    let kept = [artifact("ex", &[("examples/ex", 50)])];
    let expected = paths(&[
        format!("examples/ex-{EXAMPLE_STALE}"),
        format!("examples/ex-{EXAMPLE_STALE}.d"),
        format!(".fingerprint/a-{EXAMPLE_STALE}"),
    ]);
    assert_eq!(leaving(&dir, &kept), expected);
}

#[test]
fn a_build_script_and_its_run_stay_by_the_folders_cargo_named() {
    let dir = ProfileDir {
        at: profile(),
        entries: vec![
            entry(Place::Build, &format!("a-{SCRIPT_USED}"), 20),
            entry(Place::Build, &format!("a-{RUN_USED}"), 21),
            entry(Place::Build, &format!("a-{LIB_STALE}"), 22),
            fingerprint(
                &format!("a-{SCRIPT_USED}"),
                23,
                &["build-script-build-script-build"],
            ),
            fingerprint(
                &format!("a-{RUN_USED}"),
                24,
                &["run-build-script-build-script-build"],
            ),
            fingerprint(
                &format!("a-{LIB_STALE}"),
                25,
                &["run-build-script-build-script-build"],
            ),
        ],
    };
    let kept = [
        artifact(
            "build-script-build",
            &[(&format!("build/a-{SCRIPT_USED}/build-script-build"), 99)],
        ),
        Kept::BuildScriptExecuted {
            out_dir: at(&format!("build/a-{RUN_USED}/out")),
        },
    ];
    let expected = paths(&[
        format!("build/a-{LIB_STALE}"),
        format!(".fingerprint/a-{LIB_STALE}"),
    ]);
    assert_eq!(leaving(&dir, &kept), expected);
}

#[test]
fn a_cdylib_named_by_its_package_alone_stays_while_an_unused_check_of_it_leaves() {
    let dir = ProfileDir {
        at: profile(),
        entries: vec![
            entry(Place::Root, "c_dy.wasm", 30),
            entry(Place::Deps, "c_dy.wasm", 30),
            entry(Place::Deps, "c_dy.d", 31),
            entry(Place::Deps, "gone.wasm", 32),
            entry(Place::Deps, &format!("libc_dy-{CHECK_STALE}.rmeta"), 33),
            fingerprint(
                &format!("c-dy-{CDYLIB_PACKAGE}"),
                34,
                &["lib-c_dy", "lib-c_dy.json"],
            ),
            fingerprint(
                &format!("c-dy-{CHECK_STALE}"),
                35,
                &["lib-c_dy", "lib-c_dy.json"],
            ),
        ],
    };
    let kept = [artifact("c_dy", &[("c_dy.wasm", 30)])];
    let expected = paths(&[
        "deps/gone.wasm".to_owned(),
        format!("deps/libc_dy-{CHECK_STALE}.rmeta"),
        format!(".fingerprint/c-dy-{CHECK_STALE}"),
    ]);
    assert_eq!(leaving(&dir, &kept), expected);
}

#[test]
fn a_used_units_last_session_stays_with_its_lock_and_an_unused_units_folder_leaves() {
    let used = format!("a-{LIB_USED}");
    let stale = format!("a-{LIB_STALE}");
    let dir = ProfileDir {
        at: profile(),
        entries: vec![
            entry(Place::Deps, &format!("liba-{LIB_USED}.rmeta"), 70),
            sessions(
                &used,
                71,
                &[
                    "a-1x/s-hpha2-0m-7f",
                    "a-1x/s-hpha2-0m.lock",
                    "a-1x/s-hpha1-9z-6e",
                    "a-1x/s-hpha1-9z.lock",
                ],
            ),
            sessions(&stale, 72, &["a-2y/s-hpha3-1a-5d"]),
        ],
    };
    let kept = [artifact(
        "a",
        &[(&format!("deps/liba-{LIB_USED}.rmeta"), 70)],
    )];
    let expected = paths(&[
        format!("incremental/{used}/a-1x/s-hpha1-9z-6e"),
        format!("incremental/{used}/a-1x/s-hpha1-9z.lock"),
        format!("incremental/{stale}"),
    ]);
    assert_eq!(leaving(&dir, &kept), expected);
}

#[test]
fn a_cdylib_keeps_the_session_of_its_last_build_alone_and_leaves_when_nothing_uses_it() {
    let dir = ProfileDir {
        at: profile(),
        entries: vec![
            entry(Place::Deps, "libc_dy.so", 80),
            sessions(
                "c_dy",
                81,
                &["c_dy-3z/s-hpha1-0m-7f", "c_dy-4w/s-hpha2-0m-8g"],
            ),
            sessions("gone", 82, &["gone-5v/s-hpha3-0m-9h"]),
        ],
    };
    let kept = [artifact("c-dy", &[("deps/libc_dy.so", 80)])];
    let expected = paths(&[
        "incremental/c_dy/c_dy-3z".to_owned(),
        "incremental/gone".to_owned(),
    ]);
    assert_eq!(leaving(&dir, &kept), expected);
}

#[test]
fn a_message_about_another_target_dir_names_nothing_here() {
    let dir = ProfileDir {
        at: profile(),
        entries: vec![
            entry(Place::Deps, &format!("liba-{LIB_USED}.rmeta"), 40),
            fingerprint(&format!("a-{LIB_USED}"), 41, &["lib-a"]),
        ],
    };
    let kept = [Kept::CompilerArtifact {
        filenames: vec![PathBuf::from(format!(
            "/elsewhere/target/debug/deps/liba-{LIB_USED}.rmeta"
        ))],
        executable: None,
        target: Target {
            name: "a".to_owned(),
        },
        inodes: vec![(2, 40)],
        manifest_path: PathBuf::from("/ws/Cargo.toml"),
    }];
    let expected = paths(&[
        format!("deps/liba-{LIB_USED}.rmeta"),
        format!(".fingerprint/a-{LIB_USED}"),
    ]);
    assert_eq!(leaving(&dir, &kept), expected);
}
