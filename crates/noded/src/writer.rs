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
    Close(oneshot::Sender<Result<u64>>),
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
        let mut first = Box::pin(writer.close());
        let mut second = Box::pin(writer.close());
        assert!(first.as_mut().now_or_never().is_none());
        assert!(second.as_mut().now_or_never().is_none());
        assert_eq!(queued.get(), 2);
        for (close, left) in [(&mut first, 1), (&mut second, 0)] {
            let Some(Some(Command::Close(reply))) = inbox.next().now_or_never() else {
                panic!("the closes are taken in the order they were asked");
            };
            assert_eq!(queued.get(), left);
            let _ = reply.send(Ok(7));
            let closed = close.as_mut().now_or_never().map(|said| said.ok());
            assert_eq!(closed, Some(Some(7)));
        }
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
