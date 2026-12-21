//! A placed program computes as long as it likes, on workers the halo's links are served from: each
//! poll of its work first hands its worker to another thread. The thread it runs on may then end
//! before the work does, so nothing that dies with its thread is started from here.
use std::pin::pin;

pub(crate) async fn aside<T>(work: impl Future<Output = T>) -> T {
    let mut work = pin!(work);
    std::future::poll_fn(|asking| tokio::task::block_in_place(|| work.as_mut().poll(asking))).await
}
