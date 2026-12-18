//! The access info this node hands an app: its key, the chain its halo links under and the
//! network's coordinators with their sequence, signed by the node, answered at once or, asked
//! `?after=<sequence>`, once the list it holds is newer than that.
use abi::role::halo::Coordinators;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use node_seal::reach::{Access, Coordinator, Pass};
use tokio::sync::watch;

pub(crate) async fn answered(
    node: &PrivateKey,
    chain: &str,
    mut held: watch::Receiver<Coordinators>,
    after: Option<u64>,
) -> String {
    if let Some(after) = after {
        let _ = held.wait_for(|listed| listed.sequence > after).await;
    }
    let listed = held.borrow().clone();
    written(node, chain, &listed)
}

pub(crate) fn after(query: Option<&str>) -> Option<u64> {
    query?
        .split('&')
        .find_map(|pair| pair.strip_prefix("after="))
        .and_then(|sequence| sequence.parse().ok())
}

fn written(node: &PrivateKey, chain: &str, listed: &Coordinators) -> String {
    let coordinators = listed
        .list
        .iter()
        .filter_map(|coordinator| {
            Some(Coordinator {
                key: coordinator.key.as_slice().try_into().ok()?,
                at: coordinator.at.clone(),
            })
        })
        .collect();
    let access = Access {
        node: node
            .public_key()
            .as_ref()
            .try_into()
            .expect("an ed25519 key is 32 bytes"),
        chain: chain.to_owned(),
        coordinators,
        sequence: listed.sequence,
    };
    Pass {
        signed: access.sign(node),
        invite: None,
    }
    .write()
}

#[cfg(test)]
mod tests;
