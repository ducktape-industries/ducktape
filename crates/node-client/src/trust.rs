//! A trust: first the validators a state recorded for an epoch, never the validators program's
//! list, which votes move at once; then followed to the newest close a node proves, over each change
//! of validators it keeps since. Those a trust names sign what moves it, so any node may carry it.

use abi::chain::Layer;
use abi::prove::{Header, Prove, ProveChanges, validators_key};
use abi::{Scan, reason};
use commonware_cryptography::ed25519::PrivateKey;
use light::{Followed, Refused, Trust, Walk};

use crate::wire::{MOST_LISTED, Status};
use crate::{Client, Error, Result};

#[derive(Debug, thiserror::Error)]
pub enum Unfollowed {
    #[error("the node's proofs do not lead on from the trust: {0}")]
    Unlinked(Refused),
    #[error("the node's proof is refused: {0}")]
    Forged(Refused),
    #[error(transparent)]
    Unanswered(#[from] Error),
}

impl From<Refused> for Unfollowed {
    fn from(refused: Refused) -> Unfollowed {
        match refused {
            Refused::Unlinked { .. } => Unfollowed::Unlinked(refused),
            Refused::Earlier { .. } | Refused::Forged(_) => Unfollowed::Forged(refused),
        }
    }
}

pub async fn named(client: &Client, key: &PrivateKey) -> std::result::Result<Followed, Unfollowed> {
    let status = client.status().await?;
    match newest(client).await {
        Ok(header) => {
            let named = Trust {
                network: status.network,
                epoch_length: status.epoch_length,
                epoch: 0,
                validators: header.validators,
            };
            followed(client, named).await
        }
        Err(error) if closed_none(&error) => {
            let epoch = status.epoch_of_the_tip();
            Ok(unmoved(recorded(client, key, &status, epoch).await?))
        }
        Err(error) => Err(error.into()),
    }
}

pub async fn recorded(
    client: &Client,
    key: &PrivateKey,
    status: &Status,
    epoch: u64,
) -> Result<Trust> {
    let row = validators_key(epoch);
    let past = [row.as_slice(), &[0]].concat();
    let scan = Scan {
        limit: Some(1),
        ..Scan::range(row, Some(past))
    };
    let entries = (client.scan_as(key, Layer::Confirmed, light::NETWORK, &scan)).await?;
    let Some(row) = entries.first() else {
        return Err(Error::corrupt(format!(
            "the node's state records no validators for epoch {epoch}"
        )));
    };
    let mut validators: Vec<Vec<u8>> = abi::decode(&row.value).map_err(Error::Decode)?;
    validators.sort();
    Ok(Trust {
        network: status.network.clone(),
        epoch_length: status.epoch_length,
        epoch,
        validators,
    })
}

pub async fn followed(client: &Client, trust: Trust) -> std::result::Result<Followed, Unfollowed> {
    let newest = match newest(client).await {
        Ok(header) => header,
        Err(error) if closed_none(&error) => return Ok(unmoved(trust)),
        Err(error) => return Err(error.into()),
    };
    let mut walk = Walk::begun(trust, newest)?;
    loop {
        let walking = match walk {
            Walk::There(followed) => return Ok(followed),
            Walk::Between(walking) => walking,
        };
        let asked = ProveChanges {
            program: light::NETWORK.into(),
            after: Some(walking.after()),
            limit: MOST_LISTED,
        };
        walk = walking.heard(&client.prove_changes(&asked).await?)?;
    }
}

async fn newest(client: &Client) -> Result<Header> {
    let asked = Prove {
        program: light::NETWORK.into(),
        rows: Vec::new(),
    };
    Ok(client.prove(&asked).await?.header)
}

fn unmoved(trust: Trust) -> Followed {
    Followed { trust, close: None }
}

fn closed_none(error: &Error) -> bool {
    matches!(error, Error::Refused(refusal) if refusal.reason == reason::NOT_YET)
}
