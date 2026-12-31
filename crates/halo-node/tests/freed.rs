//! What the threads of a process that ran a halo free goes back to the system, by what glibc says
//! it holds. One test alone in its program, since every other thread's allocations count too.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::hint::black_box;
use std::sync::{Arc, RwLock, mpsc};
use std::thread;

use futures::channel::oneshot;
use halo_node::process::{self, Bootstrap, Ended, RunBy};
use node_home::{Holder, Settings, Workspace};

const THREADS_A_CORE: usize = 8;
const BLOCKS: usize = 8;
const BLOCK: usize = 64 << 10;
const KEPT_A_CORE: usize = 512 << 10;

fn run_that_stays_out_of_its_network() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    workspace.mark_unlisted("taken off").unwrap();
    let hold = workspace.hold(Holder::Run).unwrap();
    let (_stop, stopping) = oneshot::channel();
    let runner = RunBy::Host {
        its_person_asks: false,
        stop: stopping,
        vouch: Arc::new(|_, _| panic!("nothing asked for the account's word")),
        holds: Arc::new(|_| panic!("nothing asked the account to hold a key")),
        serving: Box::new(|_, _| panic!("nothing serves")),
        reach: Arc::new(|_| panic!("nothing is reached")),
        asked_at: None,
    };
    let (flags, bootstrap) = (Settings::default(), Bootstrap::default());
    let ran = process::run(
        &workspace, None, &flags, &bootstrap, None, None, runner, &hold,
    );
    assert_eq!(ran, Err(Ended::Unlisted("taken off".to_owned())));
}

fn held() -> usize {
    unsafe { libc::mallinfo2() }.arena
}

#[test]
fn what_a_halos_threads_free_goes_back_to_the_system() {
    run_that_stays_out_of_its_network();
    drop(black_box(vec![1u8; 16 << 20]));
    let cores = thread::available_parallelism().unwrap().get();
    let before = held();
    let gate = RwLock::new(());
    let (starting, started) = mpsc::channel::<()>();
    thread::scope(|scope| {
        let shut = gate.write().unwrap();
        for _ in 0..THREADS_A_CORE * cores {
            let (starting, gate) = (starting.clone(), &gate);
            scope.spawn(move || {
                drop(black_box(Box::new(0u64)));
                drop(starting);
                let _open = gate.read();
                drop(black_box([(); BLOCKS].map(|()| vec![1u8; BLOCK])));
            });
        }
        drop(starting);
        started.recv().unwrap_err();
        drop(shut);
    });
    let kept = held().saturating_sub(before);
    assert!(kept < KEPT_A_CORE * cores, "{kept} bytes, {cores} cores");
}
