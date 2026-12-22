//! An open shared by every reader awaiting it and kept only once it succeeds, so a failed open
//! is tried again by the next reader.

use commonware_runtime::Error;
use futures::{
    FutureExt as _,
    future::{BoxFuture, Shared},
};
use std::sync::{Mutex, MutexGuard, PoisonError};

type Pending<T> = Shared<BoxFuture<'static, Result<T, Error>>>;

enum Held<T: Clone> {
    Closed,
    InFlight(Pending<T>),
    Open(T),
}

/// A value opened once: closed, in flight, or open.
pub(crate) struct Opening<T: Clone> {
    held: Mutex<Held<T>>,
}

impl<T: Clone + Send + 'static> Opening<T> {
    /// Not opened yet.
    pub(crate) const fn closed() -> Self {
        Self {
            held: Mutex::new(Held::Closed),
        }
    }

    /// Open already.
    pub(crate) const fn opened(value: T) -> Self {
        Self {
            held: Mutex::new(Held::Open(value)),
        }
    }

    /// The value, if it is open.
    pub(crate) fn get(&self) -> Option<T> {
        match &*self.lock() {
            Held::Open(value) => Some(value.clone()),
            Held::Closed | Held::InFlight(_) => None,
        }
    }

    /// The value, joining the open in flight or starting one with `start`. A failed open leaves
    /// it closed, so the next call starts another.
    pub(crate) async fn open<F>(&self, start: F) -> Result<T, Error>
    where
        F: FnOnce() -> BoxFuture<'static, Result<T, Error>>,
    {
        let pending = {
            let mut held = self.lock();
            match &*held {
                Held::Open(value) => return Ok(value.clone()),
                Held::InFlight(pending) => pending.clone(),
                Held::Closed => {
                    let pending = start().shared();
                    *held = Held::InFlight(pending.clone());
                    pending
                }
            }
        };
        let opened = pending.clone().await;
        let mut held = self.lock();
        if matches!(&*held, Held::InFlight(current) if current.ptr_eq(&pending)) {
            *held = match &opened {
                Ok(value) => Held::Open(value.clone()),
                Err(_) => Held::Closed,
            };
        }
        opened
    }

    fn lock(&self) -> MutexGuard<'_, Held<T>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
