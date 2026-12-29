//! An op that goes on past its block: it waits for another program, or for a file's bytes, and can
//! still be refused. Whoever sent it is told so at once, never that it was done, and asks how it ended
//! by its id when they like. The node keeps that end, since the state tells only programs.
use abi::{Outcome, Receipt};
use host::SubmissionId;
use noded::Client;
use noded::wire::{HISTORY_WINDOW, TxEnd, TxFind};
use serde_json::{Value, json};

use crate::Sentence as _;
use crate::told::{Codes, one};

/// What stands in the answer in place of what the op returned; `asking` is how its end is asked for.
pub(crate) fn said(asking: &str) -> String {
    format!("the op goes on past its block and can still be refused; {asking} says how it stands")
}

pub(crate) fn by_command(id: &str) -> String {
    said(&format!("`ducktape ended {id}`"))
}

/// What became of an op that landed at `height` past the run that block gave it: none where that run
/// was all of it.
pub(crate) async fn end(
    client: &Client,
    id: SubmissionId,
    height: u64,
    receipt: &Receipt,
) -> Result<Option<TxEnd>, String> {
    if let Outcome::Rejected(_) = receipt.outcome {
        return Ok(None);
    }
    let unheard = |error: node_client::Error| {
        format!("landed {height}, and whether it goes on is unheard: {error}")
    };
    client.tx_end(id).await.map_err(unheard)
}

/// How the op of this id stands, asked once.
pub(crate) async fn ended(
    client: &Client,
    codes: &impl Codes,
    id: &str,
    said: String,
) -> Result<Value, String> {
    let hash = abi::unhex(id)
        .and_then(|bytes| SubmissionId::try_from(bytes).ok())
        .ok_or("an op's id is 64 hex digits, as it was answered when the op was sent")?;
    let end = client.tx_end(hash).await.sentence()?;
    let Some((height, output)) = over(id, end)? else {
        return Ok(json!({ "id": id, "under_way": said }));
    };
    let ask = TxFind {
        hash,
        most: u32::MAX,
    };
    let carried = client.tx_find(ask).await.sentence()?.located;
    let op = carried.and_then(|carried| Some((carried.tx.target, carried.tx.payload?)));
    let mut answer = match op {
        Some((program, payload)) => {
            let interface = one(codes, &program).await?.interface?;
            interface.returned(&program, &payload, &output)
        }
        None => borsh_json::unread(
            &output,
            "the node no longer keeps the block that carried the op, so it does not know what the op returns",
        ),
    };
    answer["ended"] = json!(height);
    Ok(answer)
}

/// The block an op ended in and what it returned, or none while it goes on.
fn over(id: &str, end: Option<TxEnd>) -> Result<Option<(u64, Vec<u8>)>, String> {
    match end {
        None => Err(format!(
            "the node knows of no op {id} that goes on past its block: one that was over with its block said how it ended as it landed, and the node lets an end go {HISTORY_WINDOW} blocks after it"
        )),
        Some(TxEnd::Waits) => Ok(None),
        Some(TxEnd::Ended { height, outcome }) => match outcome {
            Outcome::Applied { output } => Ok(Some((height, output))),
            Outcome::Rejected(refusal) => Err(format!(
                "ended {height} rejected {}: {}",
                refusal.reason, refusal.sentence
            )),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_op_that_goes_on_is_done_or_refused_only_once_it_ended() {
        assert_eq!(over("0a", Some(TxEnd::Waits)), Ok(None));
        let ended = |outcome| {
            let height = 12;
            over("0a", Some(TxEnd::Ended { height, outcome }))
        };
        let output = vec![5];
        assert_eq!(ended(Outcome::Applied { output }), Ok(Some((12, vec![5]))));
        let refusal = abi::Refusal::new("trap", "the run spent its fuel");
        assert_eq!(
            ended(Outcome::Rejected(refusal)).unwrap_err(),
            "ended 12 rejected trap: the run spent its fuel"
        );
        let unknown = over("0a", None).unwrap_err();
        assert!(unknown.contains("knows of no op 0a"), "{unknown}");
    }
}
