//! A placed program computes as long as it likes, on workers the halo's links are served from: each
//! poll first hands its worker to another thread, so nothing that dies with its thread is started from
//! here. Lane runs take turns at a few places, each held only while its run is polled.
#[cfg(test)]
mod tests;

use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub(crate) async fn aside<T>(work: impl Future<Output = T>) -> T {
    let mut work = pin!(work);
    std::future::poll_fn(|asking| tokio::task::block_in_place(|| work.as_mut().poll(asking))).await
}

pub(crate) async fn in_turn<T>(
    places: Arc<Semaphore>,
    mut place: OwnedSemaphorePermit,
    work: impl Future<Output = T>,
) -> T {
    let mut work = pin!(work);
    loop {
        let polled = std::future::poll_fn(|asking| Poll::Ready(work.as_mut().poll(asking))).await;
        drop(place);
        if let Poll::Ready(done) = polled {
            return done;
        }
        woken().await;
        place = (places.clone().acquire_owned().await).expect("the places are never closed");
    }
}

async fn woken() {
    let mut waited = false;
    std::future::poll_fn(|_| match std::mem::replace(&mut waited, true) {
        true => Poll::Ready(()),
        false => Poll::Pending,
    })
    .await;
}
