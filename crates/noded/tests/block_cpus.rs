//! Start the runtime's first storage job from the same dedicated, off-block thread as the open.

#![cfg(target_os = "linux")]

use commonware_runtime::{Runner as _, Spawner as _, Supervisor as _};
use node_home::CpuList;
use node_home::cpus::{pin, usable};

#[test]
fn the_block_pool_takes_its_cpus_from_the_node_not_from_the_opener() {
    let all = usable().unwrap();
    let block = CpuList::of(vec![all[0]]);
    let other_cores = block.on_other_cores().unwrap();
    let rpc = noded::pin_block_threads(&block).unwrap();
    assert_eq!(rpc, other_cores);
    let inherited = std::thread::spawn(|| usable().unwrap()).join().unwrap();
    assert_eq!(inherited, block.cpus());
    let dir = tempfile::tempdir().unwrap();
    let config = noded::runtime_config(&noded::Workspace::at(dir.path()));
    commonware_runtime::tokio::Runner::new(config).start(|context| async move {
        context
            .child("opening")
            .dedicated()
            .spawn(move |_| async move {
                pin(&rpc).unwrap();
                let original = usable().unwrap();
                let (before, during, after) = tokio::task::spawn_blocking(|| {
                    let before = usable().unwrap();
                    let during = disk::cpus::computing(|| usable().unwrap());
                    (before, during, usable().unwrap())
                })
                .await
                .unwrap();
                assert_eq!(before, block.cpus());
                assert_eq!(after, block.cpus());
                assert_eq!(during, rpc);
                let background = disk::cpus::spawn_computing(|| usable().unwrap())
                    .await
                    .unwrap();
                assert_eq!(background, rpc);
                assert_eq!(original, rpc);
                assert_eq!(usable().unwrap(), rpc);
            })
            .await
            .unwrap();
    });
}
