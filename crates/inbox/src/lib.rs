//! How one task asks another that reads its asks from an inbox. Every word an inbox took is read or
//! let go of, also one on its way as the task ends, so whoever asked hears the answer or that none
//! comes.
use futures::channel::mpsc;
use futures::{FutureExt as _, StreamExt as _};
use tokio::sync::oneshot;
use tokio::task::coop;

/// Tells a task or asks it. What it tells an ended task it gets back.
pub struct Asks<T>(mpsc::UnboundedSender<T>);

/// What a task was told and asked and has yet to read, in that order.
pub struct Inbox<T>(mpsc::UnboundedReceiver<T>);

pub fn open<T>() -> (Asks<T>, Inbox<T>) {
    let (asks, inbox) = mpsc::unbounded();
    (Asks(asks), Inbox(inbox))
}

impl<T> Clone for Asks<T> {
    fn clone(&self) -> Asks<T> {
        Asks(self.0.clone())
    }
}

impl<T> Asks<T> {
    pub fn tell(&self, word: T) -> Result<(), T> {
        self.0
            .unbounded_send(word)
            .map_err(mpsc::TrySendError::into_inner)
    }

    pub async fn ask<A>(&self, word: impl FnOnce(oneshot::Sender<A>) -> T) -> Option<A> {
        self.asking(word).await.ok()
    }

    pub fn asking<A>(&self, word: impl FnOnce(oneshot::Sender<A>) -> T) -> oneshot::Receiver<A> {
        let (reply, answer) = oneshot::channel();
        let _ = self.tell(word(reply));
        answer
    }

    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }
}

impl<T> Inbox<T> {
    pub async fn recv(&mut self) -> Option<T> {
        coop::cooperative(self.0.next()).await
    }

    pub fn waiting(&mut self) -> Option<T> {
        self.0.next().now_or_never().flatten()
    }

    pub fn close(&mut self) {
        self.0.close();
    }
}
