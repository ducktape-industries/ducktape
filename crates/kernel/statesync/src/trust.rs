//! Whether the state a source gave stands under what this node trusts. The state names its own
//! validators and carries its own certificate, so neither says anything of it alone: either a
//! trusted epoch's validators settled its root, or they are the ones that signed its tip.
use std::cmp::Ordering;

use abi::Root;
use chain_frame::finalized::Anchor;
use clock::Context;
use commonware_codec::Encode as _;
use light::{CertificateKind, Followed, Trust};
use node::Node;

use crate::{Error, Head, Result};

pub(crate) enum Standing {
    Trusted,
    /// The trust is past the epoch the state ends in, whose validators only the state names.
    Passed {
        epoch: u64,
    },
}

pub(crate) fn standing<E: Context>(
    node: &Node<E>,
    head: &Head,
    followed: &Followed,
) -> Result<Standing> {
    let Followed { trust, close } = followed;
    let settled = close
        .as_ref()
        .filter(|close| close.height == head.tip.height);
    if let Some(close) = settled {
        let (expected, actual) = (Root(close.settled), node.host().root()?);
        return match actual == expected {
            true => Ok(Standing::Trusted),
            false => Err(Error::Root { expected, actual }),
        };
    }
    let epoch = signed_in(&head.anchor);
    let mut seated = node
        .epoch_validators(epoch)?
        .ok_or(Error::Unrecorded { epoch })?;
    seated.sort();
    let trusted = match epoch.cmp(&trust.epoch) {
        Ordering::Less => return Ok(Standing::Passed { epoch }),
        Ordering::Equal => seated == trust.validators,
        Ordering::Greater => linked(trust, &head.anchor, &seated),
    };
    match trusted {
        true => Ok(Standing::Trusted),
        false => Err(Error::Untrusted { epoch }),
    }
}

fn signed_in(anchor: &Anchor) -> u64 {
    match anchor {
        Anchor::Genesis(_) => 0,
        Anchor::Finalized(certificate) => certificate.round().epoch().get(),
    }
}

fn linked(trust: &Trust, anchor: &Anchor, seated: &[Vec<u8>]) -> bool {
    let Anchor::Finalized(certificate) = anchor else {
        return false;
    };
    let kind = CertificateKind::Ed25519SimplexFinalize;
    trust
        .links(kind, &certificate.encode(), seated)
        .unwrap_or(false)
}
