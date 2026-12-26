//! A trust: first the validators a state recorded for an epoch, never the validators program's
//! list, which votes move at once; then followed to the newest close a node proves, over each change
//! of validators it keeps since. Those a trust names sign what moves it, so any node may carry it.

use abi::chain::Layer;
use abi::prove::{Changes, Header, Prove, ProveChanges, validators_key};
use abi::{Scan, reason};
use commonware_cryptography::ed25519::PrivateKey;
use light::{Followed, Refused, Trust};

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

pub async fn followed(client: &Client, trust: Trust) -> std::result::Result<Followed, Unfollowed> {
    following(trust, accepts, client).await
}

pub async fn named(client: &Client, key: &PrivateKey) -> std::result::Result<Followed, Unfollowed> {
    let status = client.status().await?;
    match client.newest().await {
        Ok(header) => {
            let named = Trust {
                network: status.network,
                epoch_length: status.epoch_length,
                epoch: 0,
                validators: header.validators,
            };
            following(named, accepts, client).await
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

/// Where a trust's next headers come from.
trait Proofs: Sync {
    fn newest(&self) -> impl Future<Output = Result<Header>> + Send;

    fn changes(&self, after: u64) -> impl Future<Output = Result<Changes>> + Send;
}

impl Proofs for Client {
    async fn newest(&self) -> Result<Header> {
        let asked = Prove {
            program: light::NETWORK.into(),
            rows: Vec::new(),
        };
        Ok(self.prove(&asked).await?.header)
    }

    async fn changes(&self, after: u64) -> Result<Changes> {
        let asked = ProveChanges {
            program: light::NETWORK.into(),
            after: Some(after),
            limit: MOST_LISTED,
        };
        self.prove_changes(&asked).await
    }
}

type Accepts = fn(&Trust, &Header) -> Step;

/// What a header does to a trust.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Moved(Followed),
    Earlier,
    Unlinked(Refused),
    Forged(Refused),
}

fn accepts(trust: &Trust, header: &Header) -> Step {
    match trust.accept(header) {
        Ok((trust, close)) => Step::Moved(Followed {
            trust,
            close: Some(close),
        }),
        Err(Refused::Earlier { .. }) => Step::Earlier,
        Err(refused @ Refused::Unlinked { .. }) => Step::Unlinked(refused),
        Err(refused @ Refused::Forged(_)) => Step::Forged(refused),
    }
}

fn unmoved(trust: Trust) -> Followed {
    Followed { trust, close: None }
}

async fn following(
    trust: Trust,
    accepts: Accepts,
    proofs: &impl Proofs,
) -> std::result::Result<Followed, Unfollowed> {
    let newest = match proofs.newest().await {
        Ok(header) => header,
        Err(error) if closed_none(&error) => return Ok(unmoved(trust)),
        Err(error) => return Err(error.into()),
    };
    match accepts(&trust, &newest) {
        Step::Moved(followed) => return Ok(followed),
        Step::Earlier => return Ok(unmoved(trust)),
        Step::Forged(refused) => return Err(Unfollowed::Forged(refused)),
        Step::Unlinked(_) => {}
    }
    let trust = walked(trust, accepts, proofs).await?;
    match accepts(&trust, &newest) {
        Step::Moved(followed) => Ok(followed),
        Step::Earlier => Ok(unmoved(trust)),
        Step::Forged(refused) => Err(Unfollowed::Forged(refused)),
        Step::Unlinked(refused) => Err(Unfollowed::Unlinked(refused)),
    }
}

async fn walked(
    mut trust: Trust,
    accepts: Accepts,
    proofs: &impl Proofs,
) -> std::result::Result<Trust, Unfollowed> {
    let mut after = Some(trust.epoch);
    while let Some(from) = after {
        let page = proofs.changes(from).await?;
        for change in &page.changes {
            trust = match accepts(&trust, &change.header) {
                Step::Moved(followed) => followed.trust,
                Step::Earlier => trust,
                Step::Forged(refused) => return Err(Unfollowed::Forged(refused)),
                Step::Unlinked(refused) => return Err(Unfollowed::Unlinked(refused)),
            };
        }
        after = page.next.filter(|next| *next > from);
    }
    Ok(trust)
}

fn closed_none(error: &Error) -> bool {
    matches!(error, Error::Refused(refusal) if refusal.reason == reason::NOT_YET)
}

#[cfg(test)]
mod tests {
    use abi::prove::{CertificateKind, Change, StateProof};

    use super::*;

    const LENGTH: u64 = 4;

    fn trusting(epoch: u64, set: u8) -> Trust {
        Trust {
            network: "pond".into(),
            epoch_length: LENGTH,
            epoch,
            validators: vec![vec![set; 32]],
        }
    }

    fn header(epoch: u64, set: u8, signed: &[u8]) -> Header {
        Header {
            kind: CertificateKind::Ed25519SimplexFinalize,
            block: epoch.to_le_bytes().to_vec(),
            certificate: signed.to_vec(),
            roots: Vec::new(),
            roots_proof: Vec::new(),
            validators: vec![vec![set; 32]],
            validators_proof: StateProof {
                location: 0,
                proof: Vec::new(),
            },
        }
    }

    fn step(trust: &Trust, header: &Header) -> Step {
        let epoch = u64::from_le_bytes(header.block.as_slice().try_into().unwrap());
        if epoch < trust.epoch {
            return Step::Earlier;
        }
        let links = header.certificate.contains(&trust.validators[0][0]);
        match links {
            true => Step::Moved(unmoved(Trust {
                epoch,
                validators: header.validators.clone(),
                ..trust.clone()
            })),
            false => Step::Unlinked(Refused::Unlinked {
                epoch: trust.epoch,
                overlap: 0,
                trusted: 1,
            }),
        }
    }

    struct Kept {
        newest: Header,
        changes: Vec<Change>,
        page: usize,
    }

    impl Proofs for Kept {
        async fn newest(&self) -> Result<Header> {
            Ok(self.newest.clone())
        }

        async fn changes(&self, after: u64) -> Result<Changes> {
            let kept = self.changes.iter();
            let left: Vec<Change> = kept
                .filter(|change| change.epoch > after)
                .cloned()
                .collect();
            let more = left.len() > self.page;
            let changes: Vec<Change> = left.into_iter().take(self.page).collect();
            let last = changes.last().map(|change| change.epoch);
            Ok(Changes {
                next: last.filter(|_| more),
                changes,
            })
        }
    }

    async fn walk(
        trust: Trust,
        newest: Header,
        changes: Vec<Change>,
        page: usize,
    ) -> std::result::Result<Trust, Unfollowed> {
        let kept = Kept {
            newest,
            changes,
            page,
        };
        let followed = following(trust, step, &kept).await?;
        Ok(followed.trust)
    }

    fn change(epoch: u64, set: u8, signed: &[u8]) -> Change {
        Change {
            epoch,
            header: header(epoch, set, signed),
        }
    }

    #[tokio::test]
    async fn a_trust_the_newest_close_links_to_moves_at_once() {
        let moved = walk(trusting(3, 1), header(9, 1, &[1]), Vec::new(), 8).await;
        assert_eq!(moved.unwrap(), trusting(9, 1));
    }

    #[tokio::test]
    async fn a_trust_whose_every_validator_was_replaced_follows_each_change_page_by_page() {
        let kept = vec![
            change(1, 1, &[1]),
            change(5, 2, &[1, 2]),
            change(6, 3, &[2, 3]),
            change(8, 4, &[3, 4]),
        ];
        let moved = walk(trusting(3, 1), header(9, 4, &[4]), kept, 1).await;
        assert_eq!(moved.unwrap(), trusting(9, 4));
    }

    #[tokio::test]
    async fn a_node_whose_changes_do_not_reach_back_to_the_trust_moves_it_nowhere() {
        let kept = vec![change(6, 3, &[2, 3]), change(8, 4, &[3, 4])];
        let unmoved = walk(trusting(3, 1), header(9, 4, &[4]), kept, 8).await;
        assert!(matches!(unmoved, Err(Unfollowed::Unlinked(_))));
    }

    #[tokio::test]
    async fn a_node_behind_the_trust_leaves_it_where_it_is() {
        let kept = walk(trusting(9, 4), header(3, 1, &[1]), Vec::new(), 8).await;
        assert_eq!(kept.unwrap(), trusting(9, 4));
    }
}
