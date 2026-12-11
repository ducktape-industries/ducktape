//! An open shared by every reader awaiting it and kept only once it succeeds, so a failed open
//! is tried again by the next reader.

use commonware_runtime::Error;
use futures::{
    FutureExt as _,
    future::{self, BoxFuture, Shared},
};
use std::{
    future::Future,
    pin::Pin,
    sync::{Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, ready},
};

type Pending<T> = Shared<BoxFuture<'static, Result<T, Error>>>;

/// A value opened once: closed, in flight, or open.
pub(crate) struct Opening<T: Clone> {
    held: Mutex<Option<Pending<T>>>,
}

impl<T: Clone + Send + 'static> Opening<T> {
    /// Not opened yet.
    pub(crate) const fn closed() -> Self {
        Self {
            held: Mutex::new(None),
        }
    }

    /// Open already.
    pub(crate) fn opened(value: T) -> Self {
        Self {
            held: Mutex::new(Some(future::ready(Ok(value)).boxed().shared())),
        }
    }

    /// The value, if an open of it succeeded.
    pub(crate) fn get(&self) -> Option<T> {
        self.lock().as_ref()?.peek()?.as_ref().ok().cloned()
    }

    /// The value, joining the open in flight or starting one with `start`. A failed open is
    /// dropped, so the next call starts another.
    pub(crate) fn open<F>(&self, start: F) -> Opened<'_, T>
    where
        F: FnOnce() -> BoxFuture<'static, Result<T, Error>>,
    {
        let pending = self.lock().get_or_insert_with(|| start().shared()).clone();
        Opened {
            opening: self,
            pending,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Pending<T>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One reader's wait on an [Opening]'s open.
pub(crate) struct Opened<'a, T: Clone> {
    opening: &'a Opening<T>,
    pending: Pending<T>,
}

impl<T: Clone + Send + 'static> Future for Opened<'_, T> {
    type Output = Result<T, Error>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let opened = ready!(self.pending.poll_unpin(cx));
        if opened.is_err() {
            let mut held = self.opening.lock();
            if held.as_ref().is_some_and(|held| held.ptr_eq(&self.pending)) {
                *held = None;
            }
        }
        Poll::Ready(opened)
    }
}
