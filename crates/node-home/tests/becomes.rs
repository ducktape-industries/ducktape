// A node that turns into the core its network voted for, as a process of its own: this test, started again by itself.
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;

use abi::BlobId;
use node_home::adopted::moves::{self, Step};
use node_home::adopted::{Role, become_in_place, take};
use node_home::{Holder, Workspace};

const BECOMES_IN: &str = "BECOMES_IN";
const TEST: &str =
    "the_next_core_is_named_as_begun_by_itself_and_an_earlier_one_by_the_core_before_it";

fn becomes(dir: &Path) {
    let workspace = Workspace::at(dir);
    let hold = workspace.hold(Holder::Run).unwrap();
    let http = TcpListener::bind("127.0.0.1:0").unwrap();
    let stayed = become_in_place(&workspace, Role::Node, Some((&http, &hold)), || false);
    panic!("{stayed:?}");
}

#[test]
fn the_next_core_is_named_as_begun_by_itself_and_an_earlier_one_by_the_core_before_it() {
    if let Some(dir) = std::env::var_os(BECOMES_IN) {
        return becomes(dir.as_ref());
    }
    for (answers, step) in [(0, Step::Next), (2, Step::Started)] {
        let dir = tempfile::tempdir().unwrap();
        let core = BlobId::Sha256([1; 32]);
        let finds = format!(
            "#!/bin/sh\n[ \"$1\" != takes-over ] || exit {answers}\ncd \"${BECOMES_IN}\"\ncp core/node.moves core/halo.moves\n"
        );
        take(dir.path(), Role::Node, 3, &core, finds.as_bytes()).unwrap();
        moves::choose(dir.path(), Role::Node, core, Some(4), 3).unwrap();
        let mut node = Command::new(std::env::current_exe().unwrap());
        node.args(["--exact", TEST]).env(BECOMES_IN, dir.path());
        let ended = node.output().unwrap();
        let said = String::from_utf8_lossy(&ended.stdout);
        assert!(ended.status.success(), "{said}");
        let found = moves::read(dir.path(), Role::Halo).unwrap().unwrap();
        assert_eq!(found.tries.unwrap().step, step, "{said}");
    }
}
