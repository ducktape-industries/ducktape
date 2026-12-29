//! A network of the header fixture as its computers tell of it, for the tests of whoever finds one:
//! how it began, and the card of each.
use abi::protocol::Beginning;
use abi::role::halo::Coordinators;
use abi::version::Version;
use header_fixture::{EPOCH_LENGTH, NAME, key, proved, seat_keys};
use light::Trust;

use crate::{Card, Founding, Signed};

pub type Set = &'static [u64];

pub const FIRST: Set = &[1, 2, 3, 4];
pub const SECOND: Set = &[1, 2, 3, 5];
pub const THIRD: Set = &[1, 2, 5, 6];

pub fn founded_by(set: Set) -> Founding {
    Founding {
        network: NAME.into(),
        time: 7,
        beginning: Some(Beginning {
            version: Version::Rooted as u64,
            epoch_length: EPOCH_LENGTH,
            validators: seat_keys(set),
        }),
    }
}

pub fn seated(epoch: u64, set: Set) -> Trust {
    let mut validators = seat_keys(set);
    validators.sort();
    Trust {
        network: NAME.into(),
        epoch_length: EPOCH_LENGTH,
        epoch,
        validators,
    }
}

pub fn step(epoch: u64, set: Set) -> light::Header {
    proved(header_fixture::Signed::by(epoch, set)).header
}

/// The card of the computer with the seed `of`, at an epoch its network is run by `set`.
pub fn card(founding: &Founding, epoch: u64, set: Set, of: u64) -> Card {
    let header = step(epoch, set);
    Card {
        founding: founding.clone(),
        seated: seated(epoch, set),
        kind: header.kind,
        certificate: header.certificate,
        anyone_joins: false,
        coordinators: Coordinators::default(),
        computer: computer(of),
    }
}

pub fn computer(of: u64) -> Vec<u8> {
    seat_keys(&[of]).remove(0)
}

pub fn signed(founding: &Founding, epoch: u64, set: Set, of: u64) -> Signed {
    card(founding, epoch, set, of).sign(&key(of))
}
