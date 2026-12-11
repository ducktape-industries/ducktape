use super::*;
use commonware_consensus::types::{Round, View};
use commonware_utils::Acknowledgement as _;
use commonware_utils::acknowledgement::Exact;

#[derive(Clone)]
struct Recording {
    updates: Arc<Mutex<Vec<&'static str>>>,
    feedback: Feedback,
}

impl Reporter for Recording {
    type Activity = Update<Block>;

    fn report(&mut self, update: Self::Activity) -> Feedback {
        let kind = match update {
            Update::Tip(_, _, _) => "tip",
            Update::Block(_, ack) => {
                ack.acknowledge();
                "block"
            }
        };
        self.updates.lock().unwrap().push(kind);
        self.feedback
    }
}

fn recording(feedback: Feedback) -> Recording {
    Recording {
        updates: Arc::default(),
        feedback,
    }
}

fn tip() -> Update<Block> {
    Update::Tip(
        Round::new(Epoch::new(0), View::new(1)),
        Height::new(0),
        node::Digest::from([0; 32]),
    )
}

#[test]
fn an_epoch_receives_updates_once_and_returns_its_feedback() {
    let reports = Reports::default();
    let fallback = recording(Feedback::Closed);
    let mut reporting = reports.wrap(fallback.clone());
    let epoch = recording(Feedback::Backoff);
    let registration = reports.attach(epoch.clone());
    assert_eq!(reporting.report(tip()), Feedback::Backoff);
    let (ack, waiter) = Exact::handle();
    assert_eq!(
        reporting.report(Update::Block(Arc::new(Block::genesis(b"reports", 0)), ack)),
        Feedback::Backoff
    );
    assert!(futures::executor::block_on(waiter).is_ok());
    assert_eq!(*epoch.updates.lock().unwrap(), ["tip", "block"]);
    assert!(fallback.updates.lock().unwrap().is_empty());
    drop(registration);
    assert_eq!(reporting.report(tip()), Feedback::Closed);
    assert_eq!(*fallback.updates.lock().unwrap(), ["tip"]);
}

#[test]
fn retiring_an_old_epoch_cannot_unregister_its_replacement() {
    let reports = Reports::default();
    let old = reports.attach(recording(Feedback::Closed));
    let next = recording(Feedback::Ok);
    let current = reports.attach(next.clone());
    drop(old);
    let mut reporting = reports.wrap(recording(Feedback::Closed));
    assert_eq!(reporting.report(tip()), Feedback::Ok);
    assert_eq!(*next.updates.lock().unwrap(), ["tip"]);
    drop(current);
    assert_eq!(reporting.report(tip()), Feedback::Closed);
}

mod close;
mod inline;
