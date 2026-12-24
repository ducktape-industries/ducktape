//! What a node's own finalized blocks let it do with a state that is behind them: open the one its
//! disk took back, or take an older one a member gives, since the blocks after it are applied again.
use std::path::Path;

use chain_frame::finalized::{OwnBlocks, Vouched};
use clock::Context;
use node::Node;
use state::Behind;

use crate::{Error, Result};

pub async fn taken_back<E: Context>(
    context: E,
    name: &str,
    dir: &Path,
    time: u64,
    behind: &Behind,
    own: &dyn OwnBlocks,
) -> Result<Node<E>> {
    let unhealed = || Error::State(behind.clone().into());
    let holds_what_it_lost = own.holds(behind.at + 1, behind.reached);
    if !holds_what_it_lost {
        return Err(unhealed());
    }
    let storage = state::Storage::open(&dir.join(host::STATE_DIR))?;
    state::cut_back(&context, name, &storage, behind).await?;
    drop(storage);
    let node = Node::open(context.child("node"), name, dir, time).await?;
    match vouched(&node, own).await? {
        true => Ok(node),
        false => Err(unhealed()),
    }
}

pub(crate) async fn vouched<E: Context>(node: &Node<E>, own: &dyn OwnBlocks) -> Result<bool> {
    let actual = node.host().root()?;
    match own.vouched(node.tip()?, actual).await {
        Vouched::Held => Ok(true),
        Vouched::Unheld => Ok(false),
        Vouched::Apart { expected } => Err(Error::Root { expected, actual }),
    }
}
