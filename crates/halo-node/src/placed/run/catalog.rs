//! The node's release offers as a read-only page, without the install payload.
#[cfg(test)]
mod tests;

use abi::role::halo::{CatalogAsk, CatalogEntry, CatalogPage, MAX_PAGE};
use abi::{Refusal, reason};
use node_client::wire::{self, route};

use super::Served;

pub(super) async fn asked(
    served: &Served,
    node: &node_client::Client,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    read(payload, async |ask| {
        let fetch = || node.post(route::CATALOG, &ask);
        served.asked(route::CATALOG, fetch).await
    })
    .await
}

async fn read(
    payload: &[u8],
    fetch: impl AsyncFnOnce(CatalogAsk) -> node_client::Result<wire::CatalogPage>,
) -> Result<Vec<u8>, Refusal> {
    let mut ask: CatalogAsk = abi::decode(payload)?;
    if ask.limit == 0 {
        return Err(Refusal::new(reason::INVALID_INPUT, "empty catalog page"));
    }
    ask.limit = ask.limit.min(MAX_PAGE);
    let page = fetch(ask).await.map_err(|error| match error {
        node_client::Error::Refused(refusal) => refusal,
        other => Refusal::new(reason::WRONG_STATE, other.to_string()),
    })?;
    let offered = page
        .offered
        .into_iter()
        .map(|entry| CatalogEntry {
            id: entry.id,
            title: entry.title,
            summary: entry.summary,
            needs: entry.needs,
        })
        .collect();
    Ok(abi::encode(&CatalogPage {
        offered,
        next: page.next,
    }))
}
