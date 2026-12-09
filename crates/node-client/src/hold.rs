//! A hold of the blobs a node releases, kept for a reader of an older height: opened at the
//! node's newest anchor from the reader's height, renewed halfway through the anchor window, taken
//! again as soon as the node ends it, and after a refusal asked again only in the next epoch.
#[cfg(test)]
mod tests;

use std::future::Future;
use std::sync::Arc;

use abi::chain::ANCHOR_WINDOW;
use chain_frame::frame::Frame;
use commonware_cryptography::ed25519::PrivateKey;
use futures::StreamExt as _;
use tokio::sync::{Mutex, watch};

use crate::wire::Status;
use crate::{Client, Error, Heights, Result};

pub trait HoldSource {
    fn status(&self) -> impl Future<Output = Result<Status>> + Send;
    fn hold_blobs(&self, hold: &Frame) -> impl Future<Output = Result<Heights>> + Send;
}

impl HoldSource for Client {
    fn status(&self) -> impl Future<Output = Result<Status>> + Send {
        Client::status(self)
    }

    fn hold_blobs(&self, hold: &Frame) -> impl Future<Output = Result<Heights>> + Send {
        Client::hold_blobs(self, hold)
    }
}

#[derive(Clone)]
pub struct Kept {
    _answer: Arc<Mutex<Heights>>,
}

pub enum Holding<'a> {
    Held {
        from: u64,
        kept: Kept,
    },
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
    answer: Arc<Mutex<Heights>>,
    renews_at: u64,
}

impl<S: HoldSource> Holder<'_, S> {
    pub async fn hold<T>(
        &self,
        mut froms: watch::Receiver<T>,
        from_of: impl Fn(&T) -> Option<u64>,
        mut told: impl FnMut(Holding<'_>),
    ) {
        let mut open: Option<Open> = None;
        let mut due = true;
        let mut asks_from = 0;
        loop {
            let from = from_of(&*froms.borrow_and_update());
            if let Some(from) = from {
                let asks = due && from >= asks_from;
                if asks {
                    match self.opened(from).await {
                        Ok(opened) => {
                            let kept = Kept {
                                _answer: opened.answer.clone(),
                            };
                            open = Some(opened);
                            due = false;
                            asks_from = 0;
                            told(Holding::Held { from, kept });
                        }
                        Err((error, epoch)) => {
                            let refused = error.transient().is_none();
                            if refused {
                                asks_from = next_epoch(from, epoch);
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
                match open.as_ref() {
                    Some(open) => open.answer.lock().await.next().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                changed = froms.changed() => {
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

    async fn opened(&self, from: u64) -> std::result::Result<Open, (Error, u64)> {
        let status = self.source.status().await.map_err(|error| (error, 0))?;
        let epoch = status.epoch_length;
        let anchor = status.anchor();
        let frame = Frame::sign_hold(self.key, self.network, anchor, abi::encode(&from));
        let answer = (self.source.hold_blobs(&frame).await).map_err(|error| (error, epoch))?;
        Ok(Open {
            answer: Arc::new(Mutex::new(answer)),
            renews_at: anchor.height + ANCHOR_WINDOW / 2,
        })
    }
}

fn next_epoch(from: u64, epoch: u64) -> u64 {
    let epoch = epoch.max(1);
    (from / epoch + 1) * epoch
}
