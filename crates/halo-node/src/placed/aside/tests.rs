// Runs take turns at a few places: one that waits gives its place back, and takes one to go on.
use std::sync::Arc;

use tokio::sync::{Semaphore, oneshot};

use super::in_turn;

#[tokio::test]
async fn a_run_that_waits_gives_its_place_back_and_takes_one_to_go_on() {
    let places = Arc::new(Semaphore::new(1));
    let place = places.clone().try_acquire_owned().unwrap();
    let (tell, told) = oneshot::channel();
    let mut run = Box::pin(in_turn(places.clone(), place, told));
    assert!(futures::poll!(&mut run).is_pending());
    let taken = places.clone().try_acquire_owned();
    let taken = taken.expect("a waiting run holds no place");
    tell.send(7).unwrap();
    assert!(futures::poll!(&mut run).is_pending(), "no place is free");
    drop(taken);
    assert_eq!(run.await, Ok(7));
    assert_eq!(places.available_permits(), 1);
}
