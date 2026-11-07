//! What a halo node serves through the egress role: the desk that decides each step, the calls it
//! makes from its operator's egress.toml, and the lane to the member that relays it.
pub(crate) mod accounts;
mod call;
mod calls;
pub(crate) use node_home::egress as config;
mod desk;
mod gateway;
pub mod lane;
pub(crate) mod local;
pub(crate) mod read;
mod secrets;
mod station;
mod stream;
mod traffic;
mod wasm;

use std::future::Future;

use crate::Result;
use abi::ProgramId;
use abi::role::egress::{Op, RequestRow};

pub use config::{Config, Refused, Withheld, withheld};
pub use station::{Planned, Station, Tally};
pub use traffic::{TrafficCounts, TrafficPage, TrafficRow};

use crate::egress::calls::{Call, Calls};
use crate::egress::desk::{Desk, Purpose, Sent, Step};

pub(crate) const TARGET: &str = "ducktape::egress";

trait Window {
    type Call: Call;
    fn call(&self, row: RequestRow) -> Self::Call;
    fn sign(&self, op: &Op, role: &ProgramId) -> Result<Vec<u8>>;
    fn submit(&self, frame: Vec<u8>) -> impl Future<Output = Sent> + Send;
}

async fn execute<W: Window>(
    window: &W,
    desk: &mut Desk,
    calls: &mut Calls<W::Call>,
    step: Step,
    role: &ProgramId,
) {
    let mut next = Some(step);
    while let Some(step) = next {
        next = match step {
            Step::Call(row) => {
                let id = row.id;
                calls.started(id, window.call(row));
                None
            }
            Step::Abandon(id) => {
                if calls.abandon(id) {
                    tracing::debug!(target: TARGET, event = "egress_abandoned", id);
                }
                None
            }
            Step::Send(purpose) => send(window, desk, purpose, role).await,
        };
    }
}

async fn send(
    window: &impl Window,
    desk: &mut Desk,
    purpose: Purpose,
    role: &ProgramId,
) -> Option<Step> {
    let frame = match desk.frame(&purpose) {
        Some(frame) => frame.to_vec(),
        None => match window.sign(&desk.op(&purpose)?, role) {
            Ok(frame) => frame,
            Err(error) => {
                tracing::debug!(
                    target: TARGET,
                    event = "egress_unsigned",
                    ?purpose,
                    reason = "node_stopped",
                    %error,
                    "the egress worker could not anchor a frame"
                );
                return None;
            }
        },
    };
    let sent = window.submit(frame).await;
    tracing::trace!(
        target: TARGET,
        event = "egress_submitted",
        ?purpose,
        sent = sent.kind(),
    );
    if let Sent::Refused(refusal) = &sent {
        tracing::warn!(
            target: TARGET,
            event = "egress_refused",
            ?purpose,
            reason = %refusal.reason,
            sentence = %refusal.sentence,
            "the node refused an egress frame of its own"
        );
    }
    desk.sent(&purpose, sent)
}
