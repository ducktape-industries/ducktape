//! A throwaway fork of a stopped network's state under a network id of its own, and the driver
//! that makes its blocks from the pool alone, on its parent's block time or by hand.
use std::sync::Arc;
use std::time::Duration;

use commonware_runtime::Runner as _;
use commonware_runtime::tokio::Runner;
use commonware_utils::Acknowledgement as _;
use commonware_utils::acknowledgement::Exact;
use host::protocol::Recovery;
use host::{ForkParent, Host, Tip};
use node::{Block, Steady};
use state::Storage;
use tokio::sync::{mpsc, oneshot};

use crate::home::runtime_config;
use crate::pool::Pooling;
use crate::run::Delivery;
use crate::wire::NODE_CONTRACT;
use crate::{Context, Error, Result};
use crate::{Descriptor, Stamp, Workspace};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Forked {
    pub network: String,
    pub height: u64,
}

pub fn fork(from: &Workspace, to: &Workspace) -> Result<Forked> {
    to.own_keys_only()?;
    let descriptor = from.descriptor()?;
    let record = Recovery::read(from.dir())?;
    let locked = Storage::open(&from.dir().join(host::STATE_DIR)).map_err(host::Error::from)?;
    let parent = Runner::new(runtime_config(from)).start(|context| {
        let context = Steady::new(context);
        stopped(context, from, &descriptor.network, locked, record)
    })?;
    Runner::new(runtime_config(to))
        .start(|context| branched(Steady::new(context), parent, descriptor, to))
}

async fn stopped<E: Context>(
    context: E,
    from: &Workspace,
    network: &str,
    locked: Storage,
    record: Recovery,
) -> host::Result<ForkParent> {
    let proof = record.verify()?;
    let now = context.date_ms();
    let host = Host::recover_over(context, network, from.dir(), locked, Some(proof), now).await?;
    host.fork_parent(record)
}

async fn branched<E: Context>(
    mut context: E,
    parent: ForkParent,
    descriptor: Descriptor,
    to: &Workspace,
) -> Result<Forked> {
    let height = parent.tip().height;
    let nonce = rand_core::Rng::next_u64(&mut context);
    let network = format!("{}-fork-{height}-{nonce:016x}", descriptor.network);
    std::fs::create_dir_all(to.dir())?;
    crate::home::clear_unfounded(to, &[node_home::RUNTIME])?;
    parent
        .branch(context.child("host"), to.dir(), &network, context.date_ms())
        .await?;
    to.identity_or_create(&mut context)?;
    let forked = Descriptor {
        network: network.clone(),
        time: descriptor.time,
        block_time_ms: descriptor.block_time_ms,
    };
    let stamp = Stamp {
        contract: NODE_CONTRACT,
        from: height + 1,
    };
    to.mark_founded(&forked, &stamp, None::<&statesync::Anchor>)?;
    Ok(Forked { network, height })
}

pub(crate) struct Advance {
    height: u64,
    reply: oneshot::Sender<u64>,
}

#[derive(Clone)]
pub(crate) struct Solo {
    advances: mpsc::UnboundedSender<Advance>,
}

impl Solo {
    pub(crate) async fn advance(&self, height: u64) -> Result<u64> {
        let (reply, reached) = oneshot::channel();
        self.advances
            .send(Advance { height, reply })
            .map_err(|_| Error::Stopped)?;
        reached.await.map_err(|_| Error::Stopped)
    }
}

pub(crate) struct Driving<E: Context> {
    pool: Pooling<E>,
    inbox: futures::channel::mpsc::UnboundedSender<Delivery>,
    parent: Tip,
    last: Option<Arc<Block>>,
    block_time: Duration,
    advances: mpsc::UnboundedReceiver<Advance>,
}

pub(crate) fn solo<E: Context>(
    pool: Pooling<E>,
    inbox: futures::channel::mpsc::UnboundedSender<Delivery>,
    parent: Tip,
    block_time: Duration,
) -> (Solo, Driving<E>) {
    let (advances, asked) = mpsc::unbounded_channel();
    let driving = Driving {
        pool,
        inbox,
        parent,
        last: None,
        block_time,
        advances: asked,
    };
    (Solo { advances }, driving)
}

enum Heard {
    Due,
    Asked(Advance),
    Unasked,
}

enum Flow {
    Driving,
    Stopped,
}

pub(crate) async fn drive<E: Context>(context: E, mut driving: Driving<E>) {
    loop {
        let heard = next(&context, &mut driving.advances, driving.block_time).await;
        let flow = match heard {
            Heard::Due => due(&context, &mut driving).await,
            Heard::Asked(advance) => advanced(&context, &mut driving, advance).await,
            Heard::Unasked => Flow::Stopped,
        };
        if let Flow::Stopped = flow {
            return;
        }
    }
}

async fn next<E: Context>(
    context: &E,
    advances: &mut mpsc::UnboundedReceiver<Advance>,
    block_time: Duration,
) -> Heard {
    tokio::select! {
        biased;
        asked = advances.recv() => asked.map_or(Heard::Unasked, Heard::Asked),
        () = context.sleep(block_time) => Heard::Due,
    }
}

async fn due<E: Context>(context: &E, driving: &mut Driving<E>) -> Flow {
    match built(context, driving).await {
        true => Flow::Driving,
        false => Flow::Stopped,
    }
}

async fn advanced<E: Context>(context: &E, driving: &mut Driving<E>, advance: Advance) -> Flow {
    while driving.parent.height < advance.height {
        let applied = built(context, driving).await;
        if !applied {
            return Flow::Stopped;
        }
    }
    let _ = advance.reply.send(driving.parent.height);
    Flow::Driving
}

async fn built<E: Context>(context: &E, driving: &mut Driving<E>) -> bool {
    let after = driving.last.as_ref().map_or(0, |last| last.time);
    let time = context.date_ms().max(after);
    let unapplied: Vec<Arc<Block>> = driving.last.iter().cloned().collect();
    let Some(block) = driving.pool.build(driving.parent, unapplied, time).await else {
        return false;
    };
    let block = Arc::new(block);
    let (ack, applied) = Exact::handle();
    let sent = driving.inbox.unbounded_send((block.clone(), ack));
    if sent.is_err() {
        return false;
    }
    if applied.await.is_err() {
        return false;
    }
    driving.parent = block.tip();
    driving.last = Some(block);
    true
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_runtime::Runner as _;
    use commonware_runtime::tokio::Runner;
    use host::Tip;
    use host::protocol::Recovery;
    use node::{Node, Steady};
    use state::{Rows, commitment_name};

    use super::fork;
    use crate::founding::tests::pack;
    use crate::home::runtime_config;
    use crate::{Error, Workspace};

    const NETWORK: &str = "pond";

    fn founded(workspace: &Workspace) {
        let packed = tempfile::tempdir().unwrap();
        Runner::new(runtime_config(workspace)).start(|mut context| async move {
            let key = workspace.identity_or_create(&mut context).unwrap();
            let founding = pack(packed.path(), NETWORK, key.public_key().as_ref());
            crate::run::founded(
                Steady::new(context),
                workspace,
                founding,
                packed.path(),
                None,
            )
            .await
            .unwrap();
        });
    }

    fn standing(workspace: &Workspace) -> (Tip, [u8; 32]) {
        Runner::new(runtime_config(workspace)).start(|context| async move {
            let network = workspace.descriptor().unwrap().network;
            let node = Node::open(Steady::new(context), &network, workspace.dir()).await;
            let node = node.unwrap();
            (node.tip().unwrap(), node.host().root().unwrap().0)
        })
    }

    fn unindexed(workspace: &Workspace) {
        Runner::new(runtime_config(workspace)).start(|context| async move {
            let node = Node::open(Steady::new(context), NETWORK, workspace.dir());
            let node = node.await.unwrap();
            let store = node.host().store();
            for program in store.programs() {
                let name = commitment_name(store.name(), program);
                Rows::of(store.storage(), &name).clear().unwrap();
            }
        });
    }

    #[test]
    fn a_fork_binds_the_root_its_parent_stands_at_in_a_workspace_of_its_own() {
        let home = tempfile::tempdir().unwrap();
        let parent = Workspace::at(home.path().join("parent"));
        founded(&parent);
        let (tip, root) = standing(&parent);
        let forked_into = |name: &str| {
            let child = Workspace::at(home.path().join(name));
            let forked = fork(&parent, &child).unwrap();
            assert_eq!(forked.height, tip.height);
            assert_eq!(child.descriptor().unwrap().network, forked.network);
            let record = Recovery::read(child.dir()).unwrap().fork.unwrap();
            assert_eq!((record.tip, record.root), (tip, root), "{name}");
            assert_eq!(standing(&child).0, tip, "{name}");
            assert_eq!(standing(&parent), (tip, root), "{name}");
        };
        forked_into("indexed");
        unindexed(&parent);
        forked_into("unindexed");
    }

    #[test]
    fn a_fork_of_a_network_whose_node_runs_is_refused_before_it_makes_anything() {
        let home = tempfile::tempdir().unwrap();
        let parent = &Workspace::at(home.path().join("parent"));
        let child = &Workspace::at(home.path().join("child"));
        founded(parent);
        Runner::new(runtime_config(parent)).start(|context| async move {
            let running = Node::open(Steady::new(context), NETWORK, parent.dir());
            let running = running.await.unwrap();
            let refused = fork(parent, child);
            let locked = matches!(
                refused,
                Err(Error::Host(host::Error::State(state::Error::Storage(_))))
            );
            assert!(locked, "{refused:?}");
            assert!(!child.dir().exists());
            drop(running);
        });
    }
}
