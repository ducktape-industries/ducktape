//! What the halo's node says of the chain at `/v1/health`, for a program placed here: the node
//! answers it to its network's own computers also where it answers nobody else.
use abi::role::halo::http::Response;
use abi::role::halo::{HealthAsk, HealthCounted};
use abi::{Refusal, reason};
use node_client::wire::route;

use super::Served;

pub(super) async fn asked(
    served: &Served,
    node: &node_client::Client,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let HealthAsk { since } = abi::decode(payload)?;
    answered(served, node, since, &[]).await
}

pub(super) async fn counted(
    served: &Served,
    node: &node_client::Client,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let HealthCounted { since, counted } = abi::decode(payload)?;
    answered(served, node, since, &counted).await
}

async fn answered(
    served: &Served,
    node: &node_client::Client,
    since: Option<u64>,
    counted: &[String],
) -> Result<Vec<u8>, Refusal> {
    let (status, body) = served
        .asked(route::HEALTH, || node.health(since, counted))
        .await
        .map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?;
    Ok(abi::encode(&Response {
        status: status.as_u16(),
        headers: vec![("content-type".into(), "application/json".into())],
        body,
    }))
}
