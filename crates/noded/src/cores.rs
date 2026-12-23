//! The CPUs the node's threads run on: `pin_block_threads` pins the starting thread to the
//! `block_cpus` setting before the block runtime starts, so every thread that orders, applies and
//! stores blocks runs there, and the node's open and the RPC runtime take every other CPU.

use node_home::CpuList;

#[cfg(target_os = "linux")]
pub fn pin_block_threads(block: &CpuList) -> std::io::Result<Vec<usize>> {
    let usable = usable()?;
    let unusable = block.cpus().iter().find(|cpu| !usable.contains(cpu));
    if let Some(cpu) = unusable {
        let sentence = format!("block_cpus names CPU {cpu}, which this process may not run on");
        return Err(std::io::Error::other(sentence));
    }
    pin(block.cpus())?;
    let rpc: Vec<usize> = usable
        .iter()
        .copied()
        .filter(|cpu| !block.cpus().contains(cpu))
        .collect();
    match rpc.is_empty() {
        true => Ok(usable),
        false => Ok(rpc),
    }
}

pub(crate) fn beside_blocks<T: Send + 'static>(
    rpc: Vec<usize>,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<T> {
    let opening = std::thread::Builder::new()
        .name("rpc-opening".into())
        .spawn(move || {
            crate::server::lowest_priority();
            pin(&rpc).map(|()| work())
        })?;
    opening.join().map_err(|_| {
        std::io::Error::other("the thread opening beside the block threads panicked")
    })?
}

pub(crate) async fn open_beside_blocks<E, F, Fut, T>(
    context: E,
    rpc: Vec<usize>,
    open: F,
) -> crate::Result<T>
where
    E: crate::Context,
    F: FnOnce(E) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let opening = context
        .child("beside")
        .dedicated()
        .spawn(move |_| async move {
            pin(&rpc)?;
            Ok::<_, crate::Error>(open(context).await)
        });
    opening.await.map_err(crate::Error::Unopened)?
}

pub(crate) fn onto_the_rpc_cpus(rpc: Vec<usize>) -> impl FnOnce() + Send + 'static {
    move || {
        if let Err(error) = pin(&rpc) {
            tracing::warn!(
                target: "ducktape::blobs",
                event = "blob_tidy_unplaced",
                %error,
                "the blob store's tidy thread stays on the CPUs it started with"
            );
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn usable() -> std::io::Result<Vec<usize>> {
    use rustix::thread::{CpuSet, sched_getaffinity};
    let allowed = sched_getaffinity(None)?;
    Ok((0..CpuSet::MAX_CPU)
        .filter(|cpu| allowed.is_set(*cpu))
        .collect())
}

#[cfg(target_os = "linux")]
pub(crate) fn pin(cpus: &[usize]) -> std::io::Result<()> {
    use rustix::thread::{CpuSet, sched_setaffinity};
    let mut set = CpuSet::new();
    for cpu in cpus {
        set.set(*cpu);
    }
    Ok(sched_setaffinity(None, &set)?)
}

#[cfg(not(target_os = "linux"))]
pub fn pin_block_threads(_: &CpuList) -> std::io::Result<Vec<usize>> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "block_cpus pins threads to CPUs, which only Linux lets a process do",
    ))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn usable() -> std::io::Result<Vec<usize>> {
    Ok((0..std::thread::available_parallelism()?.get()).collect())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn pin(_: &[usize]) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn threads_opened_beside_the_blocks_run_on_the_rpc_cpus_at_the_lowest_priority() {
        let all = usable().unwrap();
        if all.len() < 2 {
            return;
        }
        let rest: Vec<usize> = all[1..].to_vec();
        let block = CpuList::of(vec![all[0]]);
        let (cpus, priority) = std::thread::spawn(move || {
            pin_block_threads(&block).unwrap();
            beside_blocks(rest, || {
                std::thread::spawn(|| {
                    let thread = rustix::thread::gettid();
                    let priority = rustix::process::getpriority_process(Some(thread)).unwrap();
                    (usable().unwrap(), priority)
                })
                .join()
                .unwrap()
            })
            .unwrap()
        })
        .join()
        .unwrap();
        assert_eq!(cpus, all[1..].to_vec());
        assert_eq!(priority, 19);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_open_and_every_thread_it_starts_run_beside_the_block_threads() {
        use commonware_runtime::{Runner as _, Spawner as _, Supervisor as _};
        use node::Steady;
        let all = usable().unwrap();
        if all.len() < 2 {
            return;
        }
        let rest: Vec<usize> = all[1..].to_vec();
        let block = CpuList::of(vec![all[0]]);
        let (polled, opened, started, later) = std::thread::spawn(move || {
            pin_block_threads(&block).unwrap();
            commonware_runtime::tokio::Runner::default().start(|context| async move {
                let polled = usable().unwrap();
                let (opened, started, kept) = open_beside_blocks(
                    Steady::new(context.child("open")),
                    rest,
                    |context| async move {
                        let opened = usable().unwrap();
                        let started = context
                            .child("commitment")
                            .dedicated()
                            .spawn(|_| async { usable().unwrap() })
                            .await
                            .unwrap();
                        (opened, started, context)
                    },
                )
                .await
                .unwrap();
                let later = kept.child("later").spawn(|_| async { 1 }).await;
                (polled, opened, started, later)
            })
        })
        .join()
        .unwrap();
        assert_eq!(
            polled,
            vec![all[0]],
            "the runtime's threads stay on the block cpus"
        );
        assert_eq!(opened, all[1..].to_vec());
        assert_eq!(started, all[1..].to_vec());
        assert_eq!(
            later.unwrap(),
            1,
            "the context the open keeps still spawns once the open has returned"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_tidy_round_runs_on_the_rpc_cpus_at_its_own_priority_once_placed() {
        let all = usable().unwrap();
        if all.len() < 2 {
            return;
        }
        let rest: Vec<usize> = all[1..].to_vec();
        let block = CpuList::of(vec![all[0]]);
        let dir = tempfile::tempdir().unwrap();
        let blobs = blob::Blobs::open(dir.path()).unwrap();
        let (said, heard) = std::sync::mpsc::channel();
        let tidier = std::thread::spawn(move || {
            pin_block_threads(&block).unwrap();
            blob::Tidier::spawn(blobs, move |_, _| {
                let thread = rustix::thread::gettid();
                let priority = rustix::process::getpriority_process(Some(thread)).unwrap();
                let _ = said.send((usable().unwrap(), priority));
            })
            .unwrap()
        })
        .join()
        .unwrap();
        tidier.wake();
        let (cpus, started_at) = heard.recv().unwrap();
        assert_eq!(
            cpus,
            vec![all[0]],
            "a tidy thread opened on the block cpus starts there"
        );
        tidier.place(onto_the_rpc_cpus(rest.clone()));
        tidier.wake();
        let (cpus, priority) = heard.recv().unwrap();
        assert_eq!(cpus, rest);
        assert_eq!(
            priority, started_at,
            "a tidy thread holds the lock commits take, so it keeps its priority"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_thread_started_after_pinning_runs_on_the_block_cpus_and_rpc_takes_the_rest() {
        let all = usable().unwrap();
        let block = CpuList::of(vec![all[0]]);
        let (rpc, inherited) = std::thread::spawn(move || {
            let rpc = pin_block_threads(&block).unwrap();
            let inherited = std::thread::spawn(|| usable().unwrap()).join().unwrap();
            (rpc, inherited)
        })
        .join()
        .unwrap();
        assert_eq!(inherited, vec![all[0]]);
        let rest: Vec<usize> = all[1..].to_vec();
        let expected = if rest.is_empty() { all.clone() } else { rest };
        assert_eq!(rpc, expected);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_block_cpu_the_process_may_not_use_is_refused() {
        let past = usable().unwrap().last().unwrap() + 1;
        let refused = std::thread::spawn(move || pin_block_threads(&CpuList::of(vec![past])))
            .join()
            .unwrap()
            .unwrap_err();
        assert!(refused.to_string().contains(&format!("CPU {past}")));
    }
}
