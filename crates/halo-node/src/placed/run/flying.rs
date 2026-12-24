//! What a run asked its host and was not answered yet. Every ask goes on for as long as the run
//! lives, while the run waits for its node included: an ask that stood still would keep what it
//! holds, such as the run's session half opened, from the run and from every other.
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::pin::pin;

use futures::StreamExt as _;
use futures::stream::FuturesUnordered;

pub(super) struct Flying<Ask: Future> {
    asks: FuturesUnordered<Ask>,
    answered: VecDeque<Ask::Output>,
}

impl<Ask: Future> Flying<Ask> {
    pub(super) fn new() -> Flying<Ask> {
        Flying {
            asks: FuturesUnordered::new(),
            answered: VecDeque::new(),
        }
    }

    pub(super) fn push(&mut self, ask: Ask) {
        self.asks.push(ask);
    }

    pub(super) async fn next(&mut self) -> Option<Ask::Output> {
        match self.answered.pop_front() {
            Some(answer) => Some(answer),
            None => self.asks.next().await,
        }
    }

    pub(super) async fn beside<T>(&mut self, waited: impl Future<Output = T>) -> T {
        let mut waited = pin!(waited);
        loop {
            tokio::select! {
                biased;
                done = &mut waited => return done,
                Some(answer) = self.asks.next() => self.answered.push_back(answer),
            }
        }
    }
}
