// The core a workspace tries, as a process that runs this test alone: each signal and the environment are the process's.
use abi::BlobId;
use node_home::adopted::moves::{self, Step};
use node_home::adopted::{Role, become_at_start, through_another};
use node_home::{Workspace, signalled};

#[tokio::test]
async fn a_core_that_began_is_the_next_to_run_under_another_program_and_from_a_stop_on() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let core = BlobId::Sha256([1; 32]);
    moves::choose(dir.path(), Role::Node, core, Some(4), 1).unwrap();
    let is_that_core = format!("{}:{}", std::process::id(), hex::encode(abi::encode(&core)));
    // SAFETY: no other thread of this process reads the environment
    unsafe { std::env::set_var("DUCKTAPE_CORE", is_that_core) };
    let tried = || moves::read(dir.path(), Role::Node).unwrap().unwrap().tries;
    let step = || tried().unwrap().step;
    become_at_start(&workspace, Role::Node, 1).unwrap();
    assert_eq!(step(), Step::Started);
    let meanwhile = through_another(&workspace, Role::Node, step).unwrap();
    assert_eq!(meanwhile, Some(Step::Next));
    assert_eq!(step(), Step::Started, "the other program did not start");
    let stopped = signalled().unwrap();
    // SAFETY: the handlers above take the signal
    assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
    while step() != Step::Next {
        std::thread::yield_now();
    }
    stopped.await;
    let turned = through_another(&workspace, Role::Node, || "turned").unwrap();
    assert_eq!(turned, None, "a stop was asked");
    let later = BlobId::Sha256([2; 32]);
    moves::choose(dir.path(), Role::Node, later, Some(5), 2).unwrap();
    let left = moves::read(dir.path(), Role::Node).unwrap().unwrap();
    assert_eq!(left.worked, None, "the core that stops has not worked");
    let tried = left.tries.unwrap();
    assert_eq!((tried.core, tried.executes_before), (later, 1));
}
