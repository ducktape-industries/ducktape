//! A network looked up at introducers by its link: which computer of it to link with, and which
//! introducer carries a first link there.

use std::sync::Arc;

use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use finding::{Answer, Known, Sought, Strange, Unfit};
use futures::StreamExt as _;
use futures::stream::FuturesUnordered;

use crate::asking::Unasked;
use crate::links::Links;

/// A network an introducer names, whose card opens it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    pub introducer: PublicKey,
    pub computer: PublicKey,
    pub known: Known,
}

/// Why one introducer led to no network.
#[derive(Debug, thiserror::Error)]
pub enum Unfound {
    #[error("{0}")]
    Unasked(#[from] Unasked),
    #[error("{0}")]
    Strange(#[from] Strange),
}

pub(crate) async fn look_up(
    links: &Arc<Links>,
    introducers: &[PublicKey],
    sought: &Sought,
) -> Result<Located, Vec<(PublicKey, Unfound)>> {
    let asks = introducers.iter().cloned().map(|introducer| async move {
        let named = named_by(links, &introducer, sought).await;
        (introducer, named)
    });
    let mut asked: FuturesUnordered<_> = asks.collect();
    let mut unfound = Vec::new();
    while let Some((introducer, named)) = asked.next().await {
        match named {
            Ok(located) => return Ok(located),
            Err(why) => unfound.push((introducer, why)),
        }
    }
    Err(unfound)
}

async fn named_by(
    links: &Arc<Links>,
    introducer: &PublicKey,
    sought: &Sought,
) -> Result<Located, Unfound> {
    let mut asking = links.asking(introducer).await?;
    let found = match asking.ask(&sought.ask()).await? {
        Answer::Found(found) => found,
        Answer::Not(turned) => return Err(Unasked::from(turned).into()),
        _ => return Err(Unasked::Older.into()),
    };
    let known = sought.opened(&found)?;
    let computer = PublicKey::decode(Copying(known.card.computer.as_slice()))
        .map_err(|_| Strange::from(Unfit::Signature))?;
    Ok(Located {
        introducer: introducer.clone(),
        computer,
        known,
    })
}
