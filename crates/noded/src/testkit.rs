//! Seams a test parks a running node at, compiled only with the `testkit` feature.

use std::sync::Mutex;

use inbox::{Asks, Inbox};
use tokio::sync::oneshot;

#[derive(Default)]
pub struct Gate {
    armed: Mutex<Option<Asks<Parked>>>,
}

pub struct Parked {
    pub height: u64,
    release: oneshot::Sender<()>,
}

impl Gate {
    pub fn arm(&self) -> Inbox<Parked> {
        let (parking, parked) = inbox::open();
        *self.armed.lock().expect("the gate lock is never poisoned") = Some(parking);
        parked
    }

    pub(crate) async fn pass(&self, height: u64) {
        let armed = self
            .armed
            .lock()
            .expect("the gate lock is never poisoned")
            .clone();
        let Some(parking) = armed else {
            return;
        };
        parking.ask(|release| Parked { height, release }).await;
    }
}

impl Parked {
    pub fn release(self) {
        let _ = self.release.send(());
    }
}
