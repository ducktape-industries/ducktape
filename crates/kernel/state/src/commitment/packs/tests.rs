//! Which files of a commitment's packs count, by their names and where its journal starts, and how
//! much of what was read from them is held.
use std::future::{pending, ready};
use std::pin::pin;

use futures::FutureExt as _;
use futures::channel::oneshot;

use super::*;

#[test]
fn a_pack_counts_while_the_journal_goes_on_from_it_or_from_one_after_it() {
    let whole = vec![5..64, 64..128, 128..192];
    assert_eq!(joined_to(192, whole.clone()), whole);
    assert_eq!(joined_to(128, whole.clone()), whole[..2]);
    let gap = vec![128..192, 0..64];
    assert_eq!(joined_to(192, gap), whole[2..]);
    let another_start = vec![0..64, 5..64, 64..128];
    assert_eq!(joined_to(128, another_start), [5..64, 64..128]);
    assert_eq!(joined_to(0, whole), []);
}

#[test]
fn a_name_says_which_operations_a_pack_holds() {
    let stretch = 5..OPS_IN_A_PACK;
    assert_eq!(stretch_of(&name_of(&stretch)), Some(stretch));
    let nothing = name_of(&(7..7));
    assert_eq!(stretch_of(&nothing), None);
    assert_eq!(stretch_of(b"another file"), None);
    assert_eq!(stretch_of(&[1; 24]), None);
}

fn holding(recent: &Recent<u32, Vec<u8>>, keys: [u32; 3]) -> [bool; 3] {
    keys.map(|key| recent.lock().iter().any(|(held, _)| *held == key))
}

fn read(recent: &Recent<u32, Vec<u8>>, key: u32, bytes: usize) -> Arc<Vec<u8>> {
    let read = recent.get(key, ready(Ok(vec![0; bytes])));
    read.now_or_never().unwrap().unwrap()
}

#[test]
fn what_was_read_last_is_held_up_to_its_count_and_its_bytes_and_never_less_than_the_newest() {
    let recent = Recent::new(3, 10, Vec::len);
    read(&recent, 1, 4);
    read(&recent, 2, 4);
    assert_eq!(read(&recent, 1, 0).len(), 4);
    read(&recent, 3, 4);
    assert_eq!(holding(&recent, [1, 2, 3]), [true, false, true]);
    read(&recent, 4, 11);
    assert_eq!(holding(&recent, [1, 3, 4]), [false, false, true]);
    read(&recent, 5, 4);
    assert_eq!(holding(&recent, [3, 4, 5]), [false, false, true]);
    for key in 6..9 {
        read(&recent, key, 0);
    }
    assert_eq!(holding(&recent, [5, 6, 8]), [false, true, true]);
}

#[test]
fn what_somebody_still_has_is_held_beyond_the_count_and_the_bytes() {
    let recent = Recent::new(2, 10, Vec::len);
    let first = read(&recent, 1, 11);
    for key in 2..5 {
        read(&recent, key, 0);
    }
    assert_eq!(holding(&recent, [1, 2, 4]), [true, false, true]);
    assert!(Arc::ptr_eq(&first, &read(&recent, 1, 0)));
    drop(first);
    read(&recent, 5, 0);
    assert_eq!(holding(&recent, [1, 4, 5]), [false, false, true]);
}

#[test]
fn who_asks_for_what_another_is_reading_waits_for_that_one_read() {
    let recent = Recent::new(3, 10, Vec::len);
    let (read, comes) = oneshot::channel();
    let first = recent.get(1, comes.map(|read| Ok(read.unwrap())));
    let second = recent.get(1, async { panic!("it is read twice") });
    let (mut first, mut second) = (pin!(first), pin!(second));
    assert!(first.as_mut().now_or_never().is_none());
    assert!(second.as_mut().now_or_never().is_none());
    read.send(vec![7]).unwrap();
    let first = first.now_or_never().unwrap().unwrap();
    let second = second.now_or_never().unwrap().unwrap();
    assert!(Arc::ptr_eq(&first, &second));
}

#[test]
fn a_read_that_fails_or_is_given_up_is_read_by_the_next_who_asks() {
    let recent = Recent::new(3, 10, Vec::len);
    let fails = ready(Err(merkle::Error::DataCorrupted("it does not read")));
    assert!(recent.get(1, fails).now_or_never().unwrap().is_err());
    let given_up = recent.get(1, pending()).now_or_never();
    assert!(given_up.is_none());
    assert_eq!(read(&recent, 1, 4).len(), 4);
}
