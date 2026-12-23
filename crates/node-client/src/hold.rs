//! A hold of the blobs a node releases, kept for a reader of an older height: opened at the
//! node's newest anchor from the height the reader wants, renewed from it halfway through the
//! anchor window, taken again as soon as the node ends it, and after a refusal asked again only in the next epoch.
#[cfg(test)]
mod tests;

use std::future::Future;

use abi::chain::ANCHOR_WINDOW;
use chain_frame::frame::{Frame, Signing as _};
use commonware_cryptography::ed25519::PrivateKey;
use futures::StreamExt as _;
use tokio::sync::watch;

use crate::wire::Status;
use crate::{BlobsHeld, Client, Error, Heights, Result};

pub trait HoldSource {
    fn status(&self) -> impl Future<Output = Result<Status>> + Send;
    fn hold_blobs(&self, hold: &Frame) -> impl Future<Output = Result<BlobsHeld>> + Send;
}

impl HoldSource for Client {
    fn status(&self) -> impl Future<Output = Result<Status>> + Send {
        Client::status(self)
    }

    fn hold_blobs(&self, hold: &Frame) -> impl Future<Output = Result<BlobsHeld>> + Send {
        Client::hold_blobs(self, hold)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wanted {
    pub at: u64,
    pub from: u64,
}

pub enum Holding<'a> {
    /// Everything released past the height wanted, unless the node says some of it had left up to a
    /// `later` one.
    Held { from: u64, later: Option<u64> },
    Unheld {
        from: u64,
        error: &'a Error,
        refused: bool,
    },
}

pub struct Holder<'a, S> {
    pub source: &'a S,
    pub key: &'a PrivateKey,
    pub network: &'a [u8],
}

struct Open {
    answer: Heights,
    reaches: Option<u64>,
    renews_at: u64,
}

impl<S: HoldSource> Holder<'_, S> {
    pub async fn hold<T>(
        &self,
        mut wants: watch::Receiver<T>,
        wanted: impl Fn(&T) -> Option<Wanted>,
        mut told: impl FnMut(Holding<'_>),
    ) {
        let mut open: Option<Open> = None;
        let mut due = true;
        let mut asks_from = 0;
        loop {
            let wanting = wanted(&*wants.borrow_and_update());
            if let Some(Wanted { at, from }) = wanting {
                let asks = due && at >= asks_from;
                if asks {
                    match self.opened(from).await {
                        Ok(opened) => {
                            let later = opened.reaches.filter(|reaches| *reaches > from);
                            open = Some(opened);
                            due = false;
                            asks_from = 0;
                            told(Holding::Held { from, later });
                        }
                        Err((error, epoch)) => {
                            let refused = error.transient().is_none();
                            if refused {
                                asks_from = next_epoch(at, epoch);
                            }
                            told(Holding::Unheld {
                                from,
                                error: &error,
                                refused,
                            });
                        }
                    }
                }
            }
            let ended = async {
                match open.as_mut() {
                    Some(open) => open.answer.next().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                changed = wants.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                height = ended => match (height, open.as_ref()) {
                    (Some(Ok(height)), Some(held)) => due = height >= held.renews_at,
                    _ => {
                        open = None;
                        due = true;
                    }
                },
            }
        }
    }

    /// The height past which the node still has every blob it released, asked by a reader at `from`:
    /// `from` itself, or a higher one where the node let some go. An older node does not say.
    pub async fn reaches(&self, from: u64) -> Result<Option<u64>> {
        let opened = self.opened(from).await.map_err(|(error, _)| error)?;
        Ok(opened.reaches)
    }

    async fn opened(&self, from: u64) -> std::result::Result<Open, (Error, u64)> {
        let status = self.source.status().await.map_err(|error| (error, 0))?;
        let epoch = status.epoch_length;
        let anchor = status.anchor();
        let frame = Frame::sign_hold(self.key, self.network, anchor, abi::encode(&from));
        let held = (self.source.hold_blobs(&frame).await).map_err(|error| (error, epoch))?;
        Ok(Open {
            answer: held.heights,
            reaches: held.reaches,
            renews_at: anchor.height + ANCHOR_WINDOW / 2,
        })
    }
}

pub fn next_epoch(at: u64, epoch: u64) -> u64 {
    let epoch = epoch.max(1);
    (at / epoch + 1) * epoch
}
