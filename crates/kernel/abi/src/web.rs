//! The web app a network serves, as the program filling the validators role keeps it and a node reads it: the archive
//! its vote put up, and the one before it, which stays held so that a vote can go back.
use crate::{BlobId, BorshDeserialize, BorshSchema, BorshSerialize};

pub const WEB: &str = "web";
pub const KIND: &str = "web";

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Web {
    pub archive: BlobId,
    pub before: Option<BlobId>,
}
