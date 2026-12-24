//! Work under way that everyone who asks for it meanwhile waits for as one. Whichever of them is
//! polled carries it on, so nobody waits behind one who left off, and it is dropped with the last.
use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared, WeakShared};

type Work<T> = BoxFuture<'static, T>;

pub(super) struct Joined<T>(Mutex<BTreeMap<String, WeakShared<Work<T>>>>);

impl<T> Default for Joined<T> {
    fn default() -> Joined<T> {
        Joined(Mutex::default())
    }
}

impl<T: Clone + Send + Sync + 'static> Joined<T> {
    /// The work of that name under way, or `work` begun as it.
    pub(super) fn join(
        &self,
        name: &str,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Shared<Work<T>> {
        let mut under_way = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        under_way.retain(|_, work| work.upgrade().is_some_and(|work| work.peek().is_none()));
        if let Some(joined) = under_way.get(name).and_then(WeakShared::upgrade) {
            return joined;
        }
        let begun = work.boxed().shared();
        if let Some(held) = begun.downgrade() {
            under_way.insert(name.to_owned(), held);
        }
        begun
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// Work that ends at its second poll, answering how many were begun.
    fn work(begun: &Arc<AtomicUsize>) -> impl Future<Output = usize> + Send + 'static {
        let begun = begun.clone();
        async move {
            let number = begun.fetch_add(1, Ordering::Relaxed) + 1;
            futures::pending!();
            number
        }
    }

    #[test]
    fn whoever_is_still_polled_carries_the_work_on_for_one_who_is_not() {
        let (joined, begun) = (Joined::default(), Arc::default());
        let mut left_off = joined.join("pack", work(&begun));
        assert_eq!((&mut left_off).now_or_never(), None);
        let going_on = joined.join("pack", work(&begun));
        assert_eq!(going_on.now_or_never(), Some(1));
        assert_eq!(left_off.now_or_never(), Some(1));
    }

    #[test]
    fn work_everyone_left_or_that_ended_is_begun_anew_by_the_next_who_asks() {
        let (joined, begun) = (Joined::default(), Arc::default());
        let mut left = joined.join("pack", work(&begun));
        assert_eq!((&mut left).now_or_never(), None);
        drop(left);

        let mut second = joined.join("pack", work(&begun));
        let not_yet_answered = joined.join("pack", work(&begun));
        assert_eq!((&mut second).now_or_never(), None);
        assert_eq!(second.now_or_never(), Some(2));

        let mut third = joined.join("pack", work(&begun));
        assert_eq!((&mut third).now_or_never(), None);
        assert_eq!(third.now_or_never(), Some(3));
        assert_eq!(not_yet_answered.now_or_never(), Some(2));
    }

    #[test]
    fn work_of_another_name_is_its_own() {
        let (joined, begun) = (Joined::default(), Arc::default());
        let mut stalled = joined.join("pack", work(&begun));
        assert_eq!((&mut stalled).now_or_never(), None);
        let mut later = joined.join("later pack", work(&begun));
        assert_eq!((&mut later).now_or_never(), None);
        assert_eq!(later.now_or_never(), Some(2));
    }
}
