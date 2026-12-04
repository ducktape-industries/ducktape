// A lock is taken by one run at a time, answered busy to any other without waiting, and given back
// by its run's release or end; a release of a lock the run does not hold is refused.
use abi::role::halo::{Lock, LockAsk};

use super::{Locks, Taken};

fn take(run: &Taken<'_>, name: &str) -> Lock {
    let ask = LockAsk::Take {
        name: name.as_bytes().to_vec(),
    };
    abi::decode(&run.asked(&abi::encode(&ask)).unwrap()).unwrap()
}

fn release(run: &Taken<'_>, name: &str) -> Result<Vec<u8>, abi::Refusal> {
    let ask = LockAsk::Release {
        name: name.as_bytes().to_vec(),
    };
    run.asked(&abi::encode(&ask))
}

#[test]
fn a_lock_one_run_holds_is_busy_to_every_run_until_it_gives_it_back() {
    let locks = Locks::default();
    let first = locks.taken();
    let second = locks.taken();
    assert_eq!(take(&first, "grant-a"), Lock::Taken);
    assert_eq!(take(&second, "grant-a"), Lock::Busy);
    assert_eq!(take(&first, "grant-a"), Lock::Busy);
    assert_eq!(take(&second, "grant-b"), Lock::Taken);
    assert_eq!(release(&first, "grant-a").unwrap(), abi::encode(&()));
    assert_eq!(take(&second, "grant-a"), Lock::Taken);
}

#[test]
fn a_run_that_ends_gives_back_every_lock_it_took() {
    let locks = Locks::default();
    let ended = locks.taken();
    assert_eq!(take(&ended, "grant-a"), Lock::Taken);
    assert_eq!(take(&ended, "grant-b"), Lock::Taken);
    drop(ended);
    let next = locks.taken();
    assert_eq!(take(&next, "grant-a"), Lock::Taken);
    assert_eq!(take(&next, "grant-b"), Lock::Taken);
}

#[test]
fn a_release_of_a_lock_the_run_does_not_hold_is_refused_and_leaves_its_holder_be() {
    let locks = Locks::default();
    let holder = locks.taken();
    let other = locks.taken();
    assert_eq!(take(&holder, "grant-a"), Lock::Taken);
    let refused = release(&other, "grant-a").unwrap_err();
    assert_eq!(refused.reason, abi::reason::WRONG_STATE);
    assert_eq!(take(&other, "grant-a"), Lock::Busy);
    assert_eq!(
        release(&other, "never-taken").unwrap_err().reason,
        abi::reason::WRONG_STATE
    );
}

#[test]
fn an_ask_that_does_not_decode_is_refused() {
    let locks = Locks::default();
    let run = locks.taken();
    assert!(run.asked(&[9]).is_err());
}
