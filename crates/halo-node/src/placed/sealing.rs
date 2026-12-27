//! A value sealed on this computer to a node, for one program placed there: the other end of
//! `SecretAsk::Open`, for the command line and for the `ducktape` a kept command is lent.
#[cfg(test)]
mod tests;

use std::io::Read;

use abi::role::halo::{Bound, Sealed};
use delivery::{KEY, Seeds};
use rand::RngCore as _;
use rand::rngs::OsRng;

pub(super) fn fresh_seeds() -> Seeds {
    let mut drawn = [0; Seeds::DRAWN];
    OsRng.fill_bytes(&mut drawn);
    Seeds::of(&drawn)
}

/// Every byte `from` holds, and a word on stderr where the last is a line break: a program keeps
/// that as part of the value.
pub fn value_given(mut from: impl Read) -> Result<Vec<u8>, String> {
    let mut value = Vec::new();
    (from.read_to_end(&mut value)).map_err(|error| format!("the value was not read: {error}"))?;
    if value.is_empty() {
        return Err("no value was given".to_owned());
    }
    if value.ends_with(b"\n") {
        eprintln!(
            "ducktape: the value ends in a line break, which is sealed as part of it: `printf %s` prints one without"
        );
    }
    Ok(value)
}

/// `value` as an age file that `node`'s halo opens for `program` alone, bound to what `to` names
/// where the program takes a value only for one thing of its own.
pub fn sealed_for(
    node: &str,
    program: &str,
    to: Option<&str>,
    value: Vec<u8>,
) -> Result<Vec<u8>, String> {
    let key: Option<[u8; KEY]> = hex::decode(node).ok().and_then(|key| key.try_into().ok());
    let key =
        key.ok_or_else(|| format!("{node:?} is no node key: one is {} hex digits", 2 * KEY))?;
    let value = match to {
        Some(to) => abi::encode(&Bound {
            to: to.to_owned(),
            value,
        }),
        None => value,
    };
    let plain = abi::encode(&Sealed {
        program: program.to_owned(),
        value,
    });
    delivery::seal_to_node(&key, &fresh_seeds(), &plain)
        .map_err(|refused| format!("the value does not seal to {node}: {refused}"))
}
