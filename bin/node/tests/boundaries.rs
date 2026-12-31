//! What each crate may not come to link, however many crates lie between (docs/reference.md, How it is built):
//! cargo's own tree of what a build of it takes in, read against the list below.
use std::collections::BTreeSet;
use std::process::Command;

const KEPT_APART: [(&str, &[&str]); 5] = [
    ("node-client", &["halo", "seating", "quinn"]),
    ("git-remote-duck", &["halo", "seating", "quinn"]),
    ("consensus", &["host", "node", "runtime", "wasmtime"]),
    ("statesync", &["consensus"]),
    (
        "stated-delivery",
        &["commonware-p2p", "commonware-resolver"],
    ),
];

fn linked(package: &str) -> BTreeSet<String> {
    let tree = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["tree", "--locked", "--offline", "--edges", "normal"])
        .args(["--prefix", "none", "--format", "{p}", "--package", package])
        .output()
        .unwrap();
    let said = String::from_utf8(tree.stderr).unwrap();
    assert!(tree.status.success(), "cargo tree of {package}: {said}");
    let lines = String::from_utf8(tree.stdout).unwrap();
    let names = lines
        .lines()
        .filter_map(|line| line.split_whitespace().next());
    names.map(str::to_owned).collect()
}

#[test]
fn no_crate_links_what_it_is_kept_apart_from() {
    for (package, apart) in KEPT_APART {
        let linked = linked(package);
        assert!(linked.contains(package), "the tree of {package} is empty");
        let reached: Vec<&&str> = apart
            .iter()
            .filter(|name| linked.contains(**name))
            .collect();
        assert!(reached.is_empty(), "{package} links {reached:?}");
    }
}
