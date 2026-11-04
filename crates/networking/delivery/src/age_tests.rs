//! age files against the age reference (the age crate's own files, and seal's bytes the reference
//! opened), what the header MAC and the STREAM payload refuse, and the chunk edges.
use crate::Refused;
use crate::age::{Recipient, open, seal};

const PLAINTEXT: &[u8] = b"J-840 interop\n";
const SEALED_BY_SEAL: &[u8] = include_bytes!("../tests/age/seal-small.age");
const SEALED_BY_THE_REFERENCE: &[u8] = include_bytes!("../tests/age/reference-small.age");

fn identity() -> [u8; 32] {
    core::array::from_fn(|index| index as u8 + 1)
}

fn recipients() -> [Recipient; 2] {
    [
        Recipient {
            key: crate::public(&[42; 32]),
            ephemeral_secret: [3; 32],
        },
        Recipient {
            key: crate::public(&identity()),
            ephemeral_secret: [5; 32],
        },
    ]
}

fn sealed(plaintext: &[u8]) -> Vec<u8> {
    seal(&recipients(), &[7; 16], &[9; 16], plaintext).unwrap()
}

#[test]
fn a_file_the_age_reference_sealed_opens() {
    assert_eq!(
        open(&identity(), SEALED_BY_THE_REFERENCE).unwrap(),
        PLAINTEXT
    );
    assert_eq!(
        open(&[42; 32], SEALED_BY_THE_REFERENCE),
        Err(Refused::Unopenable)
    );
}

#[test]
fn seal_writes_the_bytes_the_age_reference_opened() {
    assert_eq!(sealed(PLAINTEXT), SEALED_BY_SEAL);
}

#[test]
fn every_recipient_opens_and_no_one_else() {
    let file = sealed(PLAINTEXT);
    assert_eq!(open(&identity(), &file).unwrap(), PLAINTEXT);
    assert_eq!(open(&[42; 32], &file).unwrap(), PLAINTEXT);
    assert_eq!(open(&[43; 32], &file), Err(Refused::Unopenable));
}

#[test]
fn a_changed_byte_anywhere_refuses() {
    let file = sealed(PLAINTEXT);
    for at in 0..file.len() {
        let mut changed = file.clone();
        changed[at] ^= 0x01;
        assert_eq!(
            open(&identity(), &changed),
            Err(Refused::Unopenable),
            "byte {at}"
        );
    }
}

#[test]
fn chunk_edges_round_trip() {
    for length in [0, 1, 65_535, 65_536, 65_537, 2 * 65_536] {
        let plaintext: Vec<u8> = (0..length).map(|index| (index % 251) as u8).collect();
        assert_eq!(
            open(&identity(), &sealed(&plaintext)).unwrap(),
            plaintext,
            "{length}"
        );
    }
}

#[test]
fn a_cut_file_refuses() {
    let plaintext = vec![7u8; 65_536 + 10];
    let file = sealed(&plaintext);
    let without_the_last_chunk = &file[..file.len() - (10 + 16)];
    assert_eq!(
        open(&identity(), without_the_last_chunk),
        Err(Refused::Unopenable)
    );
    assert_eq!(
        open(&identity(), &file[..file.len() - 1]),
        Err(Refused::Unopenable)
    );
}

#[test]
fn a_file_to_no_one_is_refused() {
    assert_eq!(
        seal(&[], &[7; 16], &[9; 16], PLAINTEXT),
        Err(Refused::NoRecipient)
    );
}
