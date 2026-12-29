use abi::role::halo::Class;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;

use super::*;

fn key(seed: u64) -> PublicKey {
    PrivateKey::from_seed(seed).public_key()
}

fn seat(seed: u64, halo: Option<&str>) -> Seat {
    Seat {
        key: key(seed),
        halo: halo.map(str::to_owned),
        https: None,
        validator: true,
    }
}

fn halo_of(book: &Book, seed: u64) -> Option<String> {
    book.seats()
        .into_iter()
        .find(|seat| seat.key == key(seed))
        .and_then(|seat| seat.halo)
}

#[test]
fn a_cleared_or_missing_row_keeps_the_relay_and_its_address() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    book.add([seat(75, Some("relay:4433"))]);
    book.add([seat(75, None)]);
    book.add([seat(4, Some("other:4433"))]);
    assert_eq!(halo_of(&book, 75).as_deref(), Some("relay:4433"));
    assert_eq!(book.seats().len(), 2);
}

#[test]
fn the_book_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    book.add([seat(75, Some("relay:4433"))]);
    let lanes = vec![Lane {
        name: "ducktape/egress".into(),
        id: 9,
        cap: Class::Member,
        enabled: true,
        pinned: false,
        since: 1,
    }];
    book.keep_lanes(&lanes);
    let reopened = Book::open(dir.path());
    assert_eq!(halo_of(&reopened, 75).as_deref(), Some("relay:4433"));
    assert_eq!(reopened.lanes(), Some(lanes));
}

#[test]
fn a_moved_address_replaces_the_old_and_a_cleared_one_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    book.add([seat(75, Some("old:4433"))]);
    book.add([seat(75, Some("new:4433"))]);
    assert_eq!(halo_of(&book, 75).as_deref(), Some("new:4433"));
    book.add([seat(75, None)]);
    assert_eq!(halo_of(&book, 75).as_deref(), Some("new:4433"));
}

#[test]
fn the_same_rows_again_leave_the_seats_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    book.add([seat(75, Some("relay:4433")), seat(4, None)]);
    let seated = book.seats();
    book.served(&key(75));
    book.add([seat(75, None), seat(4, None)]);
    assert_eq!(book.seats(), seated);
}

#[test]
fn where_a_member_is_survives_a_restart_until_it_moved_or_is_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    let at = |at: &str| vec![at.to_owned()];
    book.add([seat(75, None)]);
    book.keep_at(&key(75), at("192.168.0.7:9100"));
    book.keep_at(&key(4), at("192.168.0.8:9100"));
    let mut reopened = Book::open(dir.path());
    let both = [
        (key(75), at("192.168.0.7:9100")),
        (key(4), at("192.168.0.8:9100")),
    ];
    assert_eq!(reopened.kept_at(), both);
    assert_eq!(reopened.seats().len(), 2);
    reopened.keep_at(&key(4), at("192.168.0.9:9100"));
    assert_eq!(reopened.kept_at()[1].1, at("192.168.0.9:9100"));
    assert_eq!(reopened.forget_at(), [key(75), key(4)]);
    let forgotten = Book::open(dir.path());
    assert!(forgotten.kept_at().is_empty());
    assert_eq!(forgotten.seats().len(), 2);
}

#[test]
fn the_relay_that_served_last_is_dialed_first() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    book.add([seat(1, Some("one:1")), seat(2, Some("two:2"))]);
    assert_eq!(book.by_last_served(), vec![key(1), key(2)]);
    book.served(&key(2));
    assert_eq!(book.by_last_served(), vec![key(2), key(1)]);
}

#[test]
fn the_relay_that_served_last_serving_again_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    book.add([seat(1, Some("one:1")), seat(2, Some("two:2"))]);
    book.served(&key(2));
    std::fs::remove_file(dir.path().join(FILE)).unwrap();
    book.served(&key(2));
    assert!(!dir.path().join(FILE).exists());
    book.served(&key(1));
    let kept = Book::open(dir.path());
    assert_eq!(kept.by_last_served(), vec![key(1), key(2)]);
}

#[test]
fn the_first_time_the_books_only_relay_serves_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    book.add([seat(1, Some("one:1"))]);
    std::fs::remove_file(dir.path().join(FILE)).unwrap();
    book.served(&key(1));
    assert!(dir.path().join(FILE).exists());
}

#[test]
fn an_undecodable_book_starts_empty_and_is_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(FILE), b"not json").unwrap();
    let mut book = Book::open(dir.path());
    assert!(book.seats().is_empty());
    book.add([seat(75, Some("relay:4433"))]);
    assert_eq!(
        halo_of(&Book::open(dir.path()), 75).as_deref(),
        Some("relay:4433")
    );
}

#[test]
fn the_lanes_an_earlier_release_kept_are_read_whole() {
    let dir = tempfile::tempdir().unwrap();
    let kept = include_str!("layout_1/lanes.hex").trim();
    let book = format!("{{\"peers\":[],\"lanes\":\"{kept}\"}}");
    std::fs::write(dir.path().join(FILE), book).unwrap();
    let lane = |name: &str, id, cap, enabled, pinned, since| Lane {
        name: name.into(),
        id,
        cap,
        enabled,
        pinned,
        since,
    };
    let lanes = vec![
        lane("ducktape/a", 1, Class::Critical, true, true, 0),
        lane("ducktape/b", 7, Class::Member, true, false, 40),
        lane("ducktape/c", 200, Class::Client, false, false, 41),
    ];
    assert_eq!(Book::open(dir.path()).lanes(), Some(lanes));
}
