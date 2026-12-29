//! Whom this computer tells where it is, of the keys its halo keeps no link to, as one is introduced
//! by a coordinator or links in: a key the network's identity knows (`seating::introduced`), asked of
//! the node the halo goes through. A computer that reads no answer tells nobody.
use std::sync::Arc;

use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use halo::Verdict;
use node_client::{Client, carrier};
use seating::introduced::{Introduced, verdict};
use tokio::sync::Mutex;

pub(crate) struct Known {
    client: Client,
    key: PrivateKey,
    /// Held by the one key being asked about: this computer's reads share one allowance at its node,
    /// which strangers must not use up.
    asking: Arc<Mutex<()>>,
}

impl Known {
    pub(crate) fn to(client: Client, key: PrivateKey) -> Known {
        Known {
            client,
            key,
            asking: Arc::default(),
        }
    }
}

impl halo::Admission for Known {
    fn admits(&self, key: PublicKey, proof: Option<Vec<u8>>) -> BoxFuture<'static, Verdict> {
        let introduced = Introduced::new(self.key.public_key().as_ref(), &key, proof.as_deref());
        let (client, own, asking) = (self.client.clone(), self.key.clone(), self.asking.clone());
        async move {
            let _asking = asking.lock().await;
            let judged = judged(&client, &own, &introduced).await;
            judged.unwrap_or_else(|error| {
                tracing::debug!(
                    target: crate::mesh::TARGET,
                    event = "halo_introduced_unread",
                    %error,
                    "the halo could not ask the network whom a key is; it tells it no address"
                );
                Verdict::Unread
            })
        }
        .boxed()
    }

    fn strangers(&self) -> bool {
        true
    }
}

async fn judged(
    client: &Client,
    own: &PrivateKey,
    introduced: &Introduced,
) -> node_client::Result<Verdict> {
    let status = client.status().await?;
    for read in introduced.asked(introduced.vouched()) {
        let answer = carrier::identity(client, own, &status, read.clone()).await;
        match (verdict(&read, answer.as_ref().ok()), answer) {
            (Verdict::Refused, _) => {}
            (Verdict::Unread, Err(error)) => return Err(error),
            (judged, _) => return Ok(judged),
        }
    }
    Ok(Verdict::Refused)
}

#[cfg(test)]
mod tests;
