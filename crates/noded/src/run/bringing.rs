//! The writer beside a block it applies: it fetches each blob the block stands at and hears the
//! node's commands meanwhile. A block is never cut: one whose blob does not come is told so and
//! ends by itself, before it commits anything.
use std::sync::Arc;
use std::time::Duration;

use abi::BlobId;
use futures::StreamExt as _;
use tokio::sync::{mpsc, oneshot};

use super::{Flow, Held, Lap, Tally, Unblocked, asked};
use crate::writer::Inbox;
use crate::{Context, Result};

pub(super) enum Raced<T> {
    Done(T),
    Held(Held),
}

impl<T> Raced<T> {
    pub(super) fn held(self) -> Option<Held> {
        match self {
            Raced::Done(_) => None,
            Raced::Held(held) => Some(held),
        }
    }
}

struct Ask {
    id: BlobId,
    here: oneshot::Sender<bool>,
}

pub(super) struct Asks(mpsc::UnboundedReceiver<Ask>);

/// What a block asks its writer through for the blobs it stands at.
pub(super) struct Bringing(mpsc::UnboundedSender<Ask>);

impl Bringing {
    pub(super) fn new() -> (Arc<Bringing>, Asks) {
        let (asks, asked) = mpsc::unbounded_channel();
        (Arc::new(Bringing(asks)), Asks(asked))
    }
}

impl host::Brings for Bringing {
    fn brings(&self, id: BlobId) -> host::Bringing<'_> {
        Box::pin(async move {
            let (here, answer) = oneshot::channel();
            let asked = self.0.send(Ask { id, here }).is_ok();
            asked && answer.await.unwrap_or(false)
        })
    }
}

/// The writer's ear for the node's commands while something else it waits on goes on.
pub(super) struct Hearing<'a, E> {
    pub(super) commands: &'a mut Inbox,
    pub(super) tally: &'a mut Tally,
    pub(super) clock: &'a E,
}

impl<E: Context> Hearing<'_, E> {
    pub(super) async fn racing<T>(&mut self, work: impl Future<Output = T>) -> Raced<T> {
        futures::pin_mut!(work);
        loop {
            let command = tokio::select! {
                done = &mut work => return Raced::Done(done),
                command = self.commands.next() => command,
            };
            match asked(self.tally, self.clock, command).await {
                Flow::Writing => {}
                Flow::Closing(closer) => return Raced::Held(Held::Closing(closer)),
                Flow::Unasked => return Raced::Held(Held::Unasked),
            }
        }
    }

    /// Carries a block to its end over the blobs it stands at, and answers with that end and, where
    /// a blob did not come, how its fetch ended.
    pub(super) async fn carrying<T, F: Future<Output = Result<Unblocked>>>(
        &mut self,
        height: u64,
        applying: impl Future<Output = T>,
        Asks(mut asks): Asks,
        fetch: impl Fn(BlobId) -> F,
    ) -> (T, Option<Raced<Result<Unblocked>>>) {
        futures::pin_mut!(applying);
        let mut blobs = 0u64;
        let mut waited = Duration::ZERO;
        let mut unbrought = None;
        loop {
            let Ask { id, here } = tokio::select! {
                biased;
                applied = &mut applying => {
                    if blobs > 0 {
                        tracing::info!(
                            target: "ducktape::node",
                            event = "blobs_awaited",
                            height,
                            blobs,
                            seconds = waited.as_secs_f64(),
                            "the block waited at its reads for blobs this node lacked"
                        );
                    }
                    return (applied, unbrought);
                }
                Some(ask) = asks.recv() => ask,
            };
            if blobs == 0 {
                lacks(height, id);
            }
            let clock = self.clock;
            let mut lap = Lap::start(clock);
            let fetched = self.racing(Box::pin(fetch(id))).await;
            blobs += 1;
            waited += lap.lap();
            let landed = matches!(fetched, Raced::Done(Ok(Unblocked::Landed)));
            if !landed {
                unbrought = Some(fetched);
            }
            let _ = here.send(landed);
        }
    }
}

pub(super) fn lacks(height: u64, id: BlobId) {
    tracing::warn!(
        target: "ducktape::node",
        event = "blob_unavailable",
        height,
        ?id,
        reason = "blob_missing",
        "the block reads a blob this node lacks; it waits while the node fetches it"
    );
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use commonware_runtime::{Runner as _, tokio as runtime};
    use host::Brings as _;

    use super::*;
    use crate::writer::Writer;

    const HEIGHT: u64 = 7;

    fn id(byte: u8) -> BlobId {
        BlobId::Sha256([byte; 32])
    }

    #[test]
    fn a_block_goes_on_from_each_blob_it_stands_at_and_begins_once() {
        runtime::Runner::default().start(|context| async move {
            let context = node::Steady::new(context);
            let mut tally = Tally::registered(&context);
            let (_writer, mut commands) = Writer::new(tally.queued.clone());
            let mut hearing = Hearing {
                commands: &mut commands,
                tally: &mut tally,
                clock: &context,
            };
            let (bringing, asks) = Bringing::new();
            let steps = RefCell::new(Vec::new());
            let applying = async {
                steps.borrow_mut().push("begun".to_owned());
                for byte in 1..=3 {
                    let here = bringing.brings(id(byte)).await;
                    steps.borrow_mut().push(format!("read {byte}: {here}"));
                }
                "committed"
            };
            let fetch = |fetched: BlobId| {
                let byte = fetched.digest()[0];
                steps.borrow_mut().push(format!("fetched {byte}"));
                async { Ok(Unblocked::Landed) }
            };
            let (applied, unbrought) = hearing.carrying(HEIGHT, applying, asks, fetch).await;
            assert_eq!(applied, "committed");
            assert!(unbrought.is_none());
            let whole = [
                "begun",
                "fetched 1",
                "read 1: true",
                "fetched 2",
                "read 2: true",
                "fetched 3",
                "read 3: true",
            ];
            assert_eq!(*steps.borrow(), whole);
        });
    }

    #[test]
    fn a_blob_nobody_gives_is_told_to_the_block_which_ends_by_itself() {
        runtime::Runner::default().start(|context| async move {
            let context = node::Steady::new(context);
            let mut tally = Tally::registered(&context);
            let (_writer, mut commands) = Writer::new(tally.queued.clone());
            let mut hearing = Hearing {
                commands: &mut commands,
                tally: &mut tally,
                clock: &context,
            };
            let (bringing, asks) = Bringing::new();
            let applying = async { bringing.brings(id(1)).await };
            let fetch = |_| async { Ok(Unblocked::Passed(8)) };
            let (here, unbrought) = hearing.carrying(HEIGHT, applying, asks, fetch).await;
            assert!(!here);
            assert!(matches!(
                unbrought,
                Some(Raced::Done(Ok(Unblocked::Passed(8))))
            ));
        });
    }

    #[test]
    fn a_close_is_heard_while_a_block_waits_for_a_blob_and_the_block_ends_before_it() {
        runtime::Runner::default().start(|context| async move {
            let context = node::Steady::new(context);
            let mut tally = Tally::registered(&context);
            let (writer, mut commands) = Writer::new(tally.queued.clone());
            let mut hearing = Hearing {
                commands: &mut commands,
                tally: &mut tally,
                clock: &context,
            };
            let (bringing, asks) = Bringing::new();
            let applying = async { bringing.brings(id(1)).await };
            let fetch = |_| std::future::pending();
            let closing = tokio::spawn(async move { writer.close().await });
            let (here, unbrought) = hearing.carrying(HEIGHT, applying, asks, fetch).await;
            assert!(!here, "the block hears that its blob does not come");
            let Some(Raced::Held(Held::Closing(closer))) = unbrought else {
                panic!("the close is not lost");
            };
            closer.send(Ok(HEIGHT)).unwrap();
            assert_eq!(closing.await.unwrap().unwrap(), HEIGHT);
        });
    }
}
