//! Whether the state a source gave stands under what this node trusts. The state names its own
//! validators and carries its own certificate, so neither says anything of it alone: either a
//! trusted epoch's validators settled its root, or they are the ones that signed its tip.
use std::cmp::Ordering;

use abi::Root;
use chain_frame::finalized::Anchor;
use clock::Context;
use commonware_codec::Encode as _;
use light::{Accepted, CertificateKind, Followed, Trust};
use node::Node;

use crate::{Error, Head, Result};

pub(crate) enum Standing {
    Trusted,
    /// The trust is past the epoch the state ends in, whose validators only the state names.
    Passed {
        epoch: u64,
        trusted: u64,
    },
}

pub(crate) fn has_passed(head: &Head, followed: &Followed) -> bool {
    let is_settled = settling(head, followed).is_some();
    !is_settled && signed_in(&head.anchor) < followed.trust.epoch
}

pub(crate) fn is_an_epoch_past(now: &Head, head: &Head) -> bool {
    signed_in(&now.anchor) > signed_in(&head.anchor)
}

fn settling<'a>(head: &Head, followed: &'a Followed) -> Option<&'a Accepted> {
    let close = followed.close.as_ref();
    close.filter(|close| close.height == head.tip.height)
}

pub(crate) fn standing<E: Context>(
    node: &Node<E>,
    head: &Head,
    followed: &Followed,
) -> Result<Standing> {
    if let Some(close) = settling(head, followed) {
        let (expected, actual) = (Root(close.settled), node.host().root()?);
        return match actual == expected {
            true => Ok(Standing::Trusted),
            false => Err(Error::Root { expected, actual }),
        };
    }
    let trust = &followed.trust;
    let epoch = signed_in(&head.anchor);
    let mut seated = node
        .epoch_validators(epoch)?
        .ok_or(Error::Unrecorded { epoch })?;
    seated.sort();
    let trusted = match epoch.cmp(&trust.epoch) {
        Ordering::Less => {
            let trusted = trust.epoch;
            return Ok(Standing::Passed { epoch, trusted });
        }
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
