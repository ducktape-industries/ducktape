//! The contract stamp's guard: a node runs only on state applied under its own contract, and `roll`
//! carries a stopped workspace across a bump that changes how blocks decode, never by replaying one.
use std::cmp::Ordering;
use std::path::PathBuf;
use std::time::Duration;

use halo_node::Kept;
use node::Node;

use crate::wire::NODE_CONTRACT;
use crate::{Context, Error, Result};
use crate::{Descriptor, Stamp, Workspace};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rolled {
    Already(Stamp),
    Stamped(Stamp),
    Synced { stamp: Stamp, aside: PathBuf },
}

pub(crate) fn admits(stamp: Stamp, tip: u64) -> Result<()> {
    if stamp.contract != NODE_CONTRACT {
        return Err(Error::Unrolled(format!(
            "this workspace's state was applied under contract {} and this binary speaks \
             {NODE_CONTRACT}: with the node stopped, run `ducktape roll <R>` at the announced \
             roll height R (its tip is {tip})",
            stamp.contract
        )));
    }
    let before_its_state = tip + 1 < stamp.from;
    if before_its_state {
        return Err(Error::Unrolled(format!(
            "this workspace's tip {tip} is below height {}, where its contract {} state starts, \
             so it holds state from before the roll: run `ducktape roll {}`",
            stamp.from,
            stamp.contract,
            stamp.from - 1
        )));
    }
    Ok(())
}

pub async fn roll<E: Context>(
    context: E,
    workspace: &Workspace,
    height: u64,
    publisher: &str,
) -> Result<Rolled> {
    let descriptor = workspace.descriptor()?;
    let Some(stamp) = workspace.stamp()? else {
        let Some(kept) = crate::run::kept_source(workspace)? else {
            return Err(node_home::Error::Unfinished(workspace.dir().to_owned()).into());
        };
        return synced(
            context,
            workspace,
            &descriptor,
            height,
            kept,
            "pre-roll-cut",
        )
        .await;
    };
    let tip = Node::open(context.child("node"), &descriptor.network, workspace.dir())
        .await?
        .tip()?
        .height;
    let current = stamp.contract == NODE_CONTRACT && tip + 1 >= stamp.from;
    if current {
        return Ok(Rolled::Already(stamp));
    }
    match tip.cmp(&height) {
        Ordering::Equal => {
            crate::published::require(publisher, NODE_CONTRACT).await?;
            let stamp = Stamp {
                contract: NODE_CONTRACT,
                from: height + 1,
            };
            workspace.write_stamp(&stamp)?;
            Ok(Rolled::Stamped(stamp))
        }
        Ordering::Greater => Err(Error::Unrolled(format!(
            "this workspace's tip {tip} is past the roll height {height}: a binary before \
             contract {NODE_CONTRACT} applied blocks after the roll, so its state is not the \
             network's; move every file but identity.key and runtime/{network}-simplex-* aside, \
             then `ducktape run --join <source>` again",
            network = descriptor.network
        ))),
        Ordering::Less => {
            let Some(kept) = crate::run::kept_source(workspace)? else {
                return Err(Error::Unrolled(format!(
                    "this workspace's tip {tip} is behind the roll height {height} and it names \
                     no source to sync from"
                )));
            };
            let aside = format!("pre-roll-{tip}");
            synced(context, workspace, &descriptor, height, kept, &aside).await
        }
    }
}

pub(crate) async fn resynced<E: Context>(
    context: &E,
    workspace: &Workspace,
    descriptor: &Descriptor,
) -> Result<()> {
    let stamp = workspace.stamp()?;
    let older = stamp.is_none_or(|stamp| stamp.contract < NODE_CONTRACT);
    if !older {
        return Ok(());
    }
    let Some(source) = crate::run::kept_source(workspace)? else {
        return Ok(());
    };
    let network = &descriptor.network;
    let reached = crate::run::sourced_again(context, workspace, network, &source).await?;
    let name = untaken(workspace, &format!("pre-contract-{NODE_CONTRACT}"));
    let aside = crate::home::set_aside(workspace, &name)?;
    let joined = statesync::join(
        context.child("resync"),
        &descriptor.network,
        workspace.dir(),
        descriptor.id(),
        Duration::from_millis(descriptor.block_time_ms),
        crate::exchange::Synced(reached.client.clone()),
    )
    .await?;
    let head = joined.node.tip()?.height;
    workspace.write_anchor(&joined.anchor)?;
    workspace.write_stamp(&Stamp {
        contract: NODE_CONTRACT,
        from: head + 1,
    })?;
    tracing::warn!(
        target: "ducktape::node",
        event = "state_resynced",
        stamped = ?stamp.map(|stamp| stamp.contract),
        contract = NODE_CONTRACT,
        height = head,
        aside = %aside.display(),
        "this workspace's state was applied under an older contract, or a resync of it was cut off; the node set it aside and synced again from its source"
    );
    Ok(())
}

async fn synced<E: Context>(
    context: E,
    workspace: &Workspace,
    descriptor: &Descriptor,
    height: u64,
    kept: Kept,
    aside: &str,
) -> Result<Rolled> {
    let base = kept.to_string();
    let network = &descriptor.network;
    let reached = crate::run::sourced_again(&context, workspace, network, &kept).await?;
    let source = reached.client.clone();
    let status = source.status().await?;
    let serves = status.contract >= NODE_CONTRACT && status.height >= height;
    if !serves {
        return Err(unserved(&base, status.contract, status.height, height));
    }
    let aside = crate::home::set_aside(workspace, &untaken(workspace, aside))?;
    let joined = Box::pin(statesync::join(
        context.child("join"),
        &descriptor.network,
        workspace.dir(),
        descriptor.id(),
        Duration::from_millis(descriptor.block_time_ms),
        crate::exchange::Synced(source),
    ))
    .await?;
    let head = joined.node.tip()?.height;
    if head < height {
        return Err(unserved(&base, status.contract, head, height));
    }
    workspace.write_anchor(&joined.anchor)?;
    let stamp = Stamp {
        contract: NODE_CONTRACT,
        from: head + 1,
    };
    workspace.write_stamp(&stamp)?;
    Ok(Rolled::Synced { stamp, aside })
}

fn untaken(workspace: &Workspace, name: &str) -> String {
    (0..)
        .map(|n| format!("{name}-{n}"))
        .find(|name| !workspace.dir().join(name).exists())
        .unwrap_or_default()
}

fn unserved(base: &str, contract: u32, head: u64, height: u64) -> Error {
    Error::Unrolled(format!(
        "the source {base} is on contract {contract} at head {head}: a node behind the roll \
         height {height} syncs only from a source on contract {NODE_CONTRACT} or later whose \
         head is at {height} or past"
    ))
}

#[cfg(test)]
mod tests {
    use commonware_runtime::Runner as _;
    use commonware_runtime::tokio::Runner;

    use super::roll;
    use crate::{Descriptor, Error, Stamp, Workspace};

    #[test]
    fn a_roll_that_was_cut_off_asks_its_source_again_and_without_one_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let descriptor = Descriptor {
            network: "pond".to_owned(),
            time: 1,
            block_time_ms: 1000,
        };
        let stamp = Stamp {
            contract: 9,
            from: 1,
        };
        workspace
            .mark_founded(&descriptor, &stamp, None::<&statesync::Anchor>)
            .unwrap();
        std::fs::remove_file(dir.path().join("contract")).unwrap();
        let rolled = |workspace: Workspace| {
            Runner::default().start(|context| async move {
                let mut context = node::Steady::new(context);
                workspace.identity_or_create(&mut context).unwrap();
                roll(context, &workspace, 7, "https://publisher.invalid").await
            })
        };
        let unsourced = rolled(workspace.clone());
        assert!(matches!(
            unsourced,
            Err(Error::Home(node_home::Error::Unfinished(at))) if at == dir.path()
        ));
        workspace.write_source("http://127.0.0.1:1").unwrap();
        assert!(matches!(rolled(workspace), Err(Error::Client(_))));
    }
}
