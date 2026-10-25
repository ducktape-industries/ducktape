//! Elsewhere than Linux there is no Landlock, so no ruleset is built and nothing confined starts.
use crate::{Refused, Rules};

pub struct Confined(());

pub fn abi() -> Result<u32, Refused> {
    Err(Refused::Unsupported)
}

impl Rules {
    pub fn confined(&self) -> Result<Confined, Refused> {
        Err(Refused::Unsupported)
    }
}

impl Confined {
    pub fn restrict_self(&self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}
