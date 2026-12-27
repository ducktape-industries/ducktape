//! One custom section of a module, found by the headers of the sections before it, so a node asked
//! for a section reads little of the code beside it.
use std::io;

use wasmparser::{BinaryReader, BinaryReaderError};

#[cfg(test)]
pub(crate) mod tests;

const MAGIC: &[u8] = b"\0asm";
const PREAMBLE_BYTES: u64 = 8;
const WINDOW_BYTES: usize = 4096;
const CUSTOM: u8 = 0;
const MOST_LEB_U32_BYTES: usize = 5;

/// A section's bytes, header and all, and where in them the payload begins if it is the one named.
struct Header {
    whole: u64,
    payload_from: Option<u64>,
}

/// The payload a module carries under a name, none where it carries no section by that name.
pub(crate) type Carried = Option<Vec<u8>>;

pub(crate) fn carried(
    name: &str,
    read_up_to: impl Fn(u64, u64) -> crate::Result<Option<Vec<u8>>>,
) -> crate::Result<Option<Carried>> {
    let most_header_bytes = 1 + 2 * MOST_LEB_U32_BYTES + name.len();
    let window_bytes = WINDOW_BYTES.max(most_header_bytes) as u64;
    let Some(mut window) = read_up_to(0, window_bytes)? else {
        return Ok(None);
    };
    let is_module = window.starts_with(MAGIC) && window.len() as u64 >= PREAMBLE_BYTES;
    if !is_module {
        return Err(unread("the blob is no wasm module").into());
    }
    let (mut window_from, mut at) = (0, PREAMBLE_BYTES);
    loop {
        let begun = window
            .get((at - window_from) as usize..)
            .unwrap_or_default();
        let holds_a_header = begun.len() >= most_header_bytes;
        if !holds_a_header {
            let Some(next) = read_up_to(at, window_bytes)? else {
                return Ok(None);
            };
            (window, window_from) = (next, at);
        }
        let begun = &window[(at - window_from) as usize..];
        if begun.is_empty() {
            return Ok(Some(None));
        }
        let header = header_of(begun, name).map_err(|error| unread(error.message()))?;
        let Some(from) = header.payload_from else {
            at += header.whole;
            continue;
        };
        let len = header.whole.checked_sub(from);
        let len = len.ok_or_else(|| unread("a custom section ends inside its name"))?;
        let Some(payload) = read_up_to(at + from, len)? else {
            return Ok(None);
        };
        let cut_short = (payload.len() as u64) < len;
        if cut_short {
            return Err(unread("the module ends inside the section").into());
        }
        return Ok(Some(Some(payload)));
    }
}

fn header_of(begun: &[u8], name: &str) -> Result<Header, BinaryReaderError> {
    let mut header = BinaryReader::new(begun, 0);
    let kind = header.read_u8()?;
    let body_bytes = u64::from(header.read_var_u32()?);
    let whole = header.current_position() as u64 + body_bytes;
    let unnamed = Header {
        whole,
        payload_from: None,
    };
    if kind != CUSTOM {
        return Ok(unnamed);
    }
    let name_bytes = header.read_var_u32()? as usize;
    let as_long_as_the_name = name_bytes == name.len();
    if !as_long_as_the_name {
        return Ok(unnamed);
    }
    let named = header.read_bytes(name_bytes)? == name.as_bytes();
    let payload_from = named.then(|| header.current_position() as u64);
    Ok(Header {
        whole,
        payload_from,
    })
}

fn unread(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why.to_owned())
}
