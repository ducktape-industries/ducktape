//! The validator-set changes the node keeps, a page in epoch order, for a placed relay to carry to
//! a reader that checks them against its own trust; the halo passes them on unchecked.
use abi::prove::{Changes, ProveChanges};
use abi::{Refusal, reason};
use node_client::wire::route;

use super::Served;

pub(super) async fn asked(
    served: &Served,
    node: &node_client::Client,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let ask: ProveChanges = abi::decode(payload)?;
    let fetch = || node.prove_changes(&ask);
    let page: Changes = served
        .asked(route::PROVE_CHANGES, fetch)
        .await
        .map_err(refused)?;
    Ok(abi::encode(&page))
}

fn refused(error: node_client::Error) -> Refusal {
    match error {
        node_client::Error::Refused(refusal) => refusal,
        other => Refusal::new(reason::WRONG_STATE, other.to_string()),
    }
}
