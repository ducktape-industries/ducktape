//! Light mode: a machine that trusts a validator set rather than its node checks egress's sender
//! and placement rows of each request it is asked to run, under a finalized epoch close after the
//! call, and refuses the run when the chain does not hold what the node said.
use std::path::PathBuf;
use std::sync::Mutex;

use futures::StreamExt as _;
use light::{Asked, Found, Prove, Refused, Trust};
use noded::{Client, LightSettings};

use super::EGRESS;

pub struct Vouching {
    trust: Mutex<Trust>,
    kept: PathBuf,
}

pub struct Claim {
    pub egress: u64,
    pub requester: u64,
    pub placement: (u64, u32),
}

enum Read {
    Held,
    Moved,
    Before(u64, u64),
    Early(u64),
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Held,
    Before(u64),
    Early,
    Forged,
}

fn judged(found: Option<&Found>, value: &[u8], closed_after_the_call: bool) -> Verdict {
    match found {
        Some(Found::Written { value: held, .. }) if held == value => Verdict::Held,
        Some(Found::Before(end)) => Verdict::Before(*end),
        Some(Found::Unheld) => Verdict::Early,
        _ if closed_after_the_call => Verdict::Forged,
        _ => Verdict::Early,
    }
}

fn answered(found: Option<&Found>) -> String {
    match found {
        None => "no row".to_owned(),
        Some(Found::Written { value, .. }) => format!("the value {}", hex::encode(value)),
        Some(Found::Absent) => "absent".to_owned(),
        Some(Found::Before(end)) => format!("before {end}"),
        Some(Found::Unheld) => "unheld".to_owned(),
    }
}

fn goes_back(before: Option<u64>, end: u64) -> bool {
    before.is_none_or(|before| end < before)
}

fn paged_on(paging: Option<(u64, u64)>, close: u64) -> bool {
    paging.is_none_or(|(paged, _)| paged == close)
}

fn holds_the_call(close: u64, made: u64) -> bool {
    close >= made
}

fn kept_trust(configured: Trust, kept: Option<Trust>) -> Trust {
    let later = kept.filter(|kept| {
        let same_network = kept.network == configured.network;
        let same_epochs = kept.epoch_length == configured.epoch_length;
        same_network && same_epochs && kept.epoch > configured.epoch
    });
    later.unwrap_or(configured)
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

impl Vouching {
    pub fn of(settings: &LightSettings, kept: PathBuf) -> Result<Vouching, String> {
        let validators = settings
            .validators
            .iter()
            .map(|key| {
                hex::decode(key)
                    .map_err(|error| format!("[machine.light] validator {key} is no hex: {error}"))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let configured = Trust {
            network: settings.network.clone(),
            epoch_length: settings.epoch_length,
            epoch: settings.epoch,
            validators,
        };
        let read = std::fs::read(&kept)
            .ok()
            .and_then(|bytes| abi::decode::<Trust>(&bytes).ok());
        Ok(Vouching {
            trust: Mutex::new(kept_trust(configured, read)),
            kept,
        })
    }

    pub async fn vouch(&self, client: &Client, claim: &Claim, made: u64) -> Result<(), String> {
        let mut heads = client
            .heads()
            .await
            .map_err(|error| format!("the node's heads are not heard: {error}"))?;
        for row in claim.rows() {
            let mut paging = None;
            loop {
                let before = paging.map(|(_, end)| end);
                match self.read(client, &row, paging, made, claim.egress).await? {
                    Read::Held => break,
                    Read::Moved => paging = None,
                    Read::Before(close, end) if goes_back(before, end) => {
                        paging = Some((close, end));
                    }
                    Read::Before(_, end) => {
                        return Err(format!(
                            "the node sent the read of request {}'s {} back to {end}, no earlier \
                             than it was asked: the run is refused",
                            claim.egress, row.name
                        ));
                    }
                    Read::Early(opens) => {
                        paging = None;
                        loop {
                            let head = match heads.next().await {
                                Some(Ok(head)) => head,
                                Some(Err(error)) if !super::decide::unreached(&error) => {
                                    return Err(format!("the node's heads are not read: {error}"));
                                }
                                _ => {
                                    heads = client.heads().await.map_err(|error| {
                                        format!("the node's heads are not heard again: {error}")
                                    })?;
                                    continue;
                                }
                            };
                            if head.height > opens {
                                break;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    async fn read(
        &self,
        client: &Client,
        row: &Row,
        paging: Option<(u64, u64)>,
        made: u64,
        egress: u64,
    ) -> Result<Read, String> {
        let asked = Prove {
            program: EGRESS.into(),
            rows: vec![Asked {
                key: row.key.clone(),
                value: Some(row.value.clone()),
                before: paging.map(|(_, end)| end),
            }],
        };
        let proved = client
            .prove(&asked)
            .await
            .map_err(|error| format!("the node proved no {} row: {error}", row.name))?;
        let trust = self.trusted()?;
        let opening = |epoch: u64| (epoch + 1) * trust.epoch_length;
        let (moved, accepted) = match trust.read(EGRESS, &proved) {
            Ok(read) => read,
            Err(Refused::Earlier { .. }) => return Ok(Read::Early(opening(trust.epoch))),
            Err(refused) => {
                return Err(format!(
                    "the node's proof of request {egress}'s {} is refused: {refused}",
                    row.name
                ));
            }
        };
        self.moved(moved)?;
        if !paged_on(paging, accepted.height) {
            return Ok(Read::Moved);
        }
        let found = proved
            .rows
            .iter()
            .find(|proven| proven.key == row.key)
            .map(|proven| &proven.found);
        let closed_after_the_call = holds_the_call(accepted.height, made);
        match judged(found, &row.value, closed_after_the_call) {
            Verdict::Held => Ok(Read::Held),
            Verdict::Before(end) => Ok(Read::Before(accepted.height, end)),
            Verdict::Early => Ok(Read::Early(opening(accepted.epoch))),
            Verdict::Forged => {
                let answered = answered(found);
                tracing::warn!(
                    target: "ducktape::machine",
                    event = "machine_vouch_refused",
                    request = egress,
                    row = row.name,
                    expected = %hex::encode(&row.value),
                    %answered,
                    made,
                    close = accepted.height,
                    epoch = accepted.epoch,
                    "the chain's close after the call holds no such row: the run is refused as forged"
                );
                Err(format!(
                    "the chain's close at height {} holds no {} of request {egress} as the node \
                     named it (it answered {answered}, made at {made}): the run is refused \
                     as forged",
                    accepted.height, row.name
                ))
            }
        }
    }

    fn trusted(&self) -> Result<Trust, String> {
        self.trust
            .lock()
            .map(|trust| trust.clone())
            .map_err(|_| "the machine's trust is poisoned".to_owned())
    }

    fn moved(&self, moved: Trust) -> Result<(), String> {
        let mut trust = self
            .trust
            .lock()
            .map_err(|_| "the machine's trust is poisoned".to_owned())?;
        if moved.epoch <= trust.epoch {
            return Ok(());
        }
        std::fs::write(&self.kept, abi::encode(&moved)).map_err(|error| {
            format!(
                "the machine's trust of epoch {} is not kept in {}: {error}",
                moved.epoch,
                self.kept.display()
            )
        })?;
        *trust = moved;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
