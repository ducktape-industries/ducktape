//! What a browser offers this computer, as an introducer brings it. The introducer waits for the answer,
//! and then says where it sees the browser until this computer needs to hear no more of it.

use std::future::ready;
use std::net::SocketAddr;

use commonware_cryptography::ed25519::PrivateKey;
use finding::{Answer, Ask, Met, Offered, Turned};
use futures::stream::BoxStream;
use futures::{StreamExt as _, stream};
use routes::public;

use super::{Browser, Unmet};
use crate::asking::{length, said, tell};
use crate::links::{Carried, Links};

pub struct Offering {
    pub offered: Offered,
    stream: Carried,
}

impl Offering {
    pub(crate) fn over(stream: Carried, offered: Offered) -> Offering {
        Offering { offered, stream }
    }

    pub async fn refuse(mut self, why: Turned) {
        if let Err(error) = tell(&mut self.stream, &Answer::Not(why)).await {
            tracing::debug!(target: "ducktape::halo", %error, "an introducer left before its browser was refused");
        }
    }

    /// Answers as `computer`, and goes toward the browser once the answer is on its way there.
    pub(crate) async fn met(self, links: &Links, computer: &PrivateKey) -> Result<Browser, Unmet> {
        let Offering {
            offered,
            mut stream,
        } = self;
        let offer = offered.offer.read();
        let sdp = offer.map(|offer| offer.sdp).unwrap_or_default();
        match links.answers(&sdp) {
            Ok((answer, end, browser)) => {
                let met = Met::signed(computer, &offered.offer, answer);
                tell(&mut stream, &Answer::Met(met)).await?;
                links.runs(end.runs(seen_over(stream)));
                Ok(browser)
            }
            Err(unmet) => {
                let why = Turned::Unmet(unmet.to_string());
                tell(&mut stream, &Answer::Not(why)).await?;
                Err(unmet)
            }
        }
    }
}

/// Where the introducer sees the browser, and nowhere else than outside, so that nobody has this computer
/// look around its own network.
fn seen_over(stream: Carried) -> BoxStream<'static, SocketAddr> {
    let next = async |mut stream: Carried| {
        let length = length(&mut stream).await.ok()??;
        match said::<Ask>(&mut stream, length).await.ok()?? {
            Ask::Seen { at } => Some((at, stream)),
            _ => None,
        }
    };
    let seen = stream::unfold(stream, next);
    seen.filter(|at| ready(public(at.ip()))).boxed()
}
