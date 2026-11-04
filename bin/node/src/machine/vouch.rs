//! Light mode: a machine that trusts a validator set rather than its node checks egress's sender
//! and placement rows of each request it is asked to run, under a finalized epoch close after the
//! call, and refuses the run when the chain does not hold what the node said.
use halo_node::{LightNode, Seek, Sought};

use super::EGRESS;

pub struct Claim {
    pub egress: u64,
    pub requester: u64,
    pub placement: (u64, u32),
}

struct Row {
    name: &'static str,
    key: Vec<u8>,
    value: Vec<u8>,
}

impl Claim {
    fn rows(&self) -> [Row; 2] {
        [
            Row {
                name: "sender",
                key: keyed(b"sender/", self.egress),
                value: abi::encode(&self.requester),
            },
            Row {
                name: "placement",
                key: keyed(b"picked/", self.egress),
                value: abi::encode(&self.placement),
            },
        ]
    }
}

fn keyed(table: &[u8], id: u64) -> Vec<u8> {
    [table, id.to_be_bytes().as_slice()].concat()
}

fn held(sought: &Sought, value: &[u8]) -> bool {
    matches!(sought, Sought::Written(held) if held == value)
}

fn answered(sought: &Sought) -> String {
    match sought {
        Sought::Written(value) => format!("the value {}", hex::encode(value)),
        Sought::Missing => "no such write".to_owned(),
    }
}

pub async fn vouch(light: &LightNode, claim: &Claim, made: u64) -> Result<(), String> {
    let rows = claim.rows();
    let asked: Vec<Seek> = rows
        .iter()
        .map(|row| Seek {
            key: row.key.clone(),
            value: Some(row.value.clone()),
        })
        .collect();
    let sought = light.seek(EGRESS, &asked, made).await?;
    for (row, sought) in rows.iter().zip(&sought) {
        if held(sought, &row.value) {
            continue;
        }
        let answered = answered(sought);
        tracing::warn!(
            target: "ducktape::machine",
            event = "machine_vouch_refused",
            request = claim.egress,
            row = row.name,
            expected = %hex::encode(&row.value),
            %answered,
            made,
            "the chain's close after the call holds no such row: the run is refused as forged"
        );
        return Err(format!(
            "the chain's close after height {made} holds no {} of request {} as the node named \
             it (it answered {answered}): the run is refused as forged",
            row.name, claim.egress
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
