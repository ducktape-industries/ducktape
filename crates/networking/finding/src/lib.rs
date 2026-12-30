//! How a network is found by its link: the card a computer of the network signs, what a device goes by
//! to tell it from a look-alike, what an introducer is asked and answers, and the networks it keeps.
//! README.md says how they fit together.
mod asks;
mod browser;
mod card;
mod goes_by;
mod registry;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;

pub use asks::{Answer, Ask, MOST_ASKED, Named, Turned};
pub use browser::{MOST_OFFERED, Met, OFFERING, Offer, Offered};
pub use card::{Card, Founding, Signed, Unfit};
pub use goes_by::{Found, GoesBy, Known, Sought, Strange};
pub use registry::{Entry, Genesis, Registry, Taken, Telling, Unentered};
