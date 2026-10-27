//! Elsewhere than Linux and macOS no run is confined: no rules are built and nothing confined
//! starts.
use std::ffi::OsStr;
use std::process::Command;

use crate::{Backend, Refused, Rules};

#[derive(Clone)]
pub enum Confined {}

pub fn backend() -> Result<Backend, Refused> {
    Err(Refused::Unsupported)
}

impl Rules {
    pub fn confined(&self) -> Result<Confined, Refused> {
        Err(Refused::Unsupported)
    }
}

impl Confined {
    pub fn command(self, _: impl AsRef<OsStr>) -> Command {
        match self {}
    }
}
