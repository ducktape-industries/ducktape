//! A store the marshal's actor holds on loan: its mutations run one at a time behind a gate its owner
//! can shut, and it goes back to its owner to close, whole unless one was cut off or failed. What a
//! failure says of the disk is marked before the actor, which panics on it, hears of it.

use std::future::Future;
use std::sync::Arc;

use commonware_consensus::marshal::store::{Blocks, Certificates};
use commonware_consensus::simplex::types::Finalization;
use commonware_consensus::types::Height;
use commonware_cryptography::Digestible;
use commonware_runtime::Handle;
use commonware_storage::archive::{self, Identifier};
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use futures::lock::{Mutex, OwnedMutexGuard};

use crate::marshal::Mark;

pub(crate) struct Lent<A> {
    store: Option<A>,
    gate: Arc<Mutex<()>>,
    home: Option<oneshot::Sender<A>>,
    mark: Option<Mark>,
}

pub(crate) struct Loan {
    gate: Arc<Mutex<()>>,
    closing: BoxFuture<'static, ()>,
}

pub(crate) fn lend<A, F, Fut>(store: A, mark: Option<Mark>, close: F) -> (Lent<A>, Loan)
where
    A: Send + 'static,
    F: FnOnce(A) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let gate = Arc::new(Mutex::new(()));
    let (home, back) = oneshot::channel();
    let closing = async move {
        if let Ok(store) = back.await {
            close(store).await;
        }
    }
    .boxed();
    let lent = Lent {
        store: Some(store),
        gate: gate.clone(),
        home: Some(home),
        mark,
    };
    (lent, Loan { gate, closing })
}

impl<A> Lent<A> {
    fn store(&self) -> &A {
        self.store
            .as_ref()
            .expect("a lent store is held between its mutations")
    }

    fn told<T>(&self, answered: Result<T, archive::Error>) -> Result<T, archive::Error> {
        if let (Some(mark), Err(error)) = (&self.mark, &answered) {
            mark.told(error);
        }
        answered
    }

    async fn mutate<T, F, Fut>(mut self, op: F) -> Result<(Self, T), archive::Error>
    where
        F: FnOnce(A) -> Fut,
        Fut: Future<Output = Result<(A, T), archive::Error>>,
    {
        let _turn = self.gate.clone().lock_owned().await;
        let store = self
            .store
            .take()
            .expect("a lent store is held between its mutations");
        let (store, out) = self.told(op(store).await)?;
        self.store = Some(store);
        Ok((self, out))
    }
}

impl<A> Drop for Lent<A> {
    fn drop(&mut self) {
        if let (Some(home), Some(store)) = (self.home.take(), self.store.take()) {
            let _ = home.send(store);
        }
    }
}

impl Loan {
    pub(crate) async fn shut(&self) -> OwnedMutexGuard<()> {
        self.gate.clone().lock_owned().await
    }

    pub(crate) async fn end(self) {
        self.closing.await
    }
}

impl<A: Certificates<Error = archive::Error>> Certificates for Lent<A> {
    type BlockDigest = A::BlockDigest;
    type Commitment = A::Commitment;
    type Scheme = A::Scheme;
    type Error = A::Error;

    async fn put(
        self,
        height: Height,
        digest: Self::BlockDigest,
        finalization: &Finalization<Self::Scheme, Self::Commitment>,
    ) -> Result<Self, Self::Error> {
        let (lent, ()) = self
            .mutate(|store| async move {
                Ok::<_, archive::Error>((store.put(height, digest, finalization).await?, ()))
            })
            .await?;
        Ok(lent)
    }

    async fn sync(self) -> Result<Self, Self::Error> {
        let (lent, ()) = self
            .mutate(|store| async move { Ok::<_, archive::Error>((store.sync().await?, ())) })
            .await?;
        Ok(lent)
    }

    async fn start_sync(self) -> Result<(Self, Handle<()>), Self::Error> {
        self.mutate(|store| store.start_sync()).await
    }

    async fn get(
        &self,
        id: Identifier<'_, Self::BlockDigest>,
    ) -> Result<Option<Finalization<Self::Scheme, Self::Commitment>>, Self::Error> {
        self.told(self.store().get(id).await)
    }

    async fn has(&self, height: Height) -> Result<bool, Self::Error> {
        self.told(self.store().has(height).await)
    }

    async fn prune(self, min: Height) -> Result<Self, Self::Error> {
        let (lent, ()) = self
            .mutate(|store| async move { Ok::<_, archive::Error>((store.prune(min).await?, ())) })
            .await?;
        Ok(lent)
    }

    fn last_index(&self) -> Option<Height> {
        self.store().last_index()
    }

    fn ranges_from(&self, from: Height) -> impl Iterator<Item = (Height, Height)> {
        self.store().ranges_from(from)
    }
}

impl<A: Blocks<Error = archive::Error>> Blocks for Lent<A> {
    type Block = A::Block;
    type Error = A::Error;

    async fn put(
        self,
        digest: <Self::Block as Digestible>::Digest,
        block: &Self::Block,
    ) -> Result<Self, Self::Error> {
        let (lent, ()) = self
            .mutate(|store| async move {
                Ok::<_, archive::Error>((store.put(digest, block).await?, ()))
            })
            .await?;
        Ok(lent)
    }

    async fn sync(self) -> Result<Self, Self::Error> {
        let (lent, ()) = self
            .mutate(|store| async move { Ok::<_, archive::Error>((store.sync().await?, ())) })
            .await?;
        Ok(lent)
    }

    async fn start_sync(self) -> Result<(Self, Handle<()>), Self::Error> {
        self.mutate(|store| store.start_sync()).await
    }

    async fn get(
        &self,
        id: Identifier<'_, <Self::Block as Digestible>::Digest>,
    ) -> Result<Option<Self::Block>, Self::Error> {
        self.told(self.store().get(id).await)
    }

    async fn prune(self, min: Height) -> Result<Self, Self::Error> {
        let (lent, ()) = self
            .mutate(|store| async move { Ok::<_, archive::Error>((store.prune(min).await?, ())) })
            .await?;
        Ok(lent)
    }

    fn missing_items(&self, start: Height, max: usize) -> Vec<Height> {
        self.store().missing_items(start, max)
    }

    fn next_gap(&self, value: Height) -> (Option<Height>, Option<Height>) {
        self.store().next_gap(value)
    }

    fn last_index(&self) -> Option<Height> {
        self.store().last_index()
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use futures::executor::block_on;
    use futures::future::pending;

    use super::*;

    fn lent(store: u32) -> (Lent<u32>, Loan, oneshot::Receiver<u32>) {
        let (closed, back) = oneshot::channel();
        let (lent, loan) = lend(store, None, move |store| async move {
            let _ = closed.send(store);
        });
        (lent, loan, back)
    }

    fn poll<F: Future>(future: &mut Pin<Box<F>>) -> Poll<F::Output> {
        future
            .as_mut()
            .poll(&mut Context::from_waker(futures::task::noop_waker_ref()))
    }

    #[test]
    fn a_store_let_go_between_mutations_goes_back_whole_to_close() {
        let (lent, loan, closed) = lent(5);
        let (lent, ()) =
            block_on(lent.mutate(|store| async move { Ok::<_, archive::Error>((store + 1, ())) }))
                .unwrap();
        drop(lent);
        block_on(loan.end());
        assert_eq!(block_on(closed), Ok(6));
    }

    #[test]
    fn a_store_cut_off_mid_mutation_is_not_closed() {
        let (lent, loan, closed) = lent(5);
        let mut mutation =
            Box::pin(lent.mutate(|_| pending::<Result<(u32, ()), archive::Error>>()));
        assert!(poll(&mut mutation).is_pending());
        drop(mutation);
        block_on(loan.end());
        assert!(block_on(closed).is_err());
    }

    #[test]
    fn a_store_whose_mutation_failed_is_not_closed() {
        let (lent, loan, closed) = lent(5);
        assert!(
            block_on(
                lent.mutate(|_| async { Err::<(u32, ()), _>(archive::Error::RecordCorrupted) })
            )
            .is_err()
        );
        block_on(loan.end());
        assert!(block_on(closed).is_err());
    }

    #[test]
    fn a_shut_gate_waits_for_the_running_mutation_and_holds_off_the_next() {
        let (lent, loan, closed) = lent(5);
        let (go, went) = oneshot::channel::<()>();
        let mut running = Box::pin(lent.mutate(|store| async move {
            went.await.unwrap();
            Ok::<_, archive::Error>((store + 1, ()))
        }));
        assert!(poll(&mut running).is_pending());
        let mut shutting = Box::pin(loan.shut());
        assert!(poll(&mut shutting).is_pending());
        go.send(()).unwrap();
        let Poll::Ready(Ok((lent, ()))) = poll(&mut running) else {
            panic!("the running mutation ends once it may");
        };
        let Poll::Ready(shut) = poll(&mut shutting) else {
            panic!("the gate shuts once the running mutation ended");
        };
        let mut held =
            Box::pin(lent.mutate(|store| async move { Ok::<_, archive::Error>((store + 1, ())) }));
        assert!(poll(&mut held).is_pending());
        drop(held);
        drop(shutting);
        block_on(loan.end());
        drop(shut);
        assert_eq!(block_on(closed), Ok(6));
    }
}
