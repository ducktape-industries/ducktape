//! What the halo's node says of the chain at `/v1/health`, for a program placed here: the node
//! answers it to its network's own computers also where it answers nobody else.
use abi::role::halo::HealthAsk;
use abi::role::halo::http::Response;
use abi::{Refusal, reason};
use node_client::wire::route;

use super::Served;

pub(super) async fn asked(
    served: &Served,
    node: &node_client::Client,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let HealthAsk { since } = abi::decode(payload)?;
    let (status, body) = served
        .asked(route::HEALTH, || node.health(since))
        .await
        .map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?;
    Ok(abi::encode(&Response {
        status: status.as_u16(),
        headers: vec![("content-type".into(), "application/json".into())],
        body,
    }))
}
