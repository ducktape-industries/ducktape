// The node's one writer: the task that owns the node applies each block, in order, and takes the
// few commands that need the node itself. RPC handlers reach it through `Writer`; reads, state sync
// included, are served from what it publishes, and nothing else holds the node.

use std::pin::Pin;
use std::task::{self, Poll};

use commonware_runtime::telemetry::metrics::Gauge;
use futures::channel::{mpsc, oneshot};
use futures::{Stream, StreamExt as _};

use crate::{Error, Result};

pub(crate) enum Command {
    Hold(Hold),
    Close(oneshot::Sender<Result<u64>>),
}

pub(crate) struct Hold {
    pub(crate) holding: oneshot::Sender<()>,
    pub(crate) released: oneshot::Receiver<()>,
}

pub struct Held(oneshot::Sender<()>);

impl Held {
    pub fn release(self) {
        let _ = self.0.send(());
    }
}

#[derive(Clone)]
pub(crate) struct Writer {
    commands: mpsc::UnboundedSender<Command>,
    queued: Gauge,
}

pub(crate) struct Inbox {
    commands: mpsc::UnboundedReceiver<Command>,
    queued: Gauge,
}

impl Writer {
    pub(crate) fn new(queued: Gauge) -> (Writer, Inbox) {
        let (commands, inbox) = mpsc::unbounded();
        let writer = Writer {
            commands,
            queued: queued.clone(),
        };
        let inbox = Inbox {
            commands: inbox,
            queued,
        };
        (writer, inbox)
    }

    async fn ask<T>(&self, command: Command, answer: oneshot::Receiver<T>) -> Result<T> {
        self.queued.inc();
        if self.commands.unbounded_send(command).is_err() {
            self.queued.dec();
            return Err(Error::Stopped);
        }
        answer.await.map_err(|_| Error::Stopped)
    }

    pub(crate) async fn hold(&self) -> Result<Held> {
        let (holding, held) = oneshot::channel();
        let (release, released) = oneshot::channel();
        self.ask(Command::Hold(Hold { holding, released }), held)
            .await?;
        Ok(Held(release))
    }

    pub(crate) async fn close(&self) -> Result<u64> {
        let (reply, answer) = oneshot::channel();
        self.ask(Command::Close(reply), answer).await?
    }
}

impl Stream for Inbox {
    type Item = Command;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut task::Context<'_>) -> Poll<Option<Command>> {
        let taken = self.commands.poll_next_unpin(cx);
        let took_one = matches!(taken, Poll::Ready(Some(_)));
        if took_one {
            self.queued.dec();
        }
        taken
    }
}

#[cfg(test)]
mod tests {
    use commonware_runtime::telemetry::metrics::{Registered, Registration, raw};
    use futures::FutureExt as _;

    use super::*;

    fn gauge() -> Gauge {
        Registered::with_registration(raw::Gauge::default(), Registration::from(()))
    }

    #[test]
    fn a_command_counts_from_its_ask_until_the_writer_takes_it() {
        let queued = gauge();
        let (writer, mut inbox) = Writer::new(queued.clone());
        let mut hold = Box::pin(writer.hold());
        let mut close = Box::pin(writer.close());
        assert!(hold.as_mut().now_or_never().is_none());
        assert!(close.as_mut().now_or_never().is_none());
        assert_eq!(queued.get(), 2);
        let Some(Some(Command::Hold(taken))) = inbox.next().now_or_never() else {
            panic!("the hold is taken first");
        };
        assert_eq!(queued.get(), 1);
        let _ = taken.holding.send(());
        let held = hold.as_mut().now_or_never().expect("held once taken");
        held.unwrap().release();
        let Some(Some(Command::Close(reply))) = inbox.next().now_or_never() else {
            panic!("then the close");
        };
        assert_eq!(queued.get(), 0);
        let _ = reply.send(Ok(7));
        let closed = close.as_mut().now_or_never().map(|said| said.ok());
        assert_eq!(closed, Some(Some(7)));
    }

    #[test]
    fn an_ask_of_a_stopped_writer_counts_nothing() {
        let queued = gauge();
        let (writer, inbox) = Writer::new(queued.clone());
        drop(inbox);
        let refused = writer.close().now_or_never();
        assert!(matches!(refused, Some(Err(Error::Stopped))));
        assert_eq!(queued.get(), 0);
    }
}
