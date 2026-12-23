//! How a node writes a record it keeps on its own disk, so that every later release reads it.
//! A record of layout 1 is its bare borsh bytes; one of a later layout starts with a mark no
//! layout 1 record can start with, then its layout's number.

use abi::Refusal;
use borsh::{BorshDeserialize, BorshSerialize};

const MARK: [u8; 8] = [0xFF; 8];
const FIRST: u32 = 1;

pub trait Stored: BorshSerialize + BorshDeserialize {
    const RECORD: &'static str;
    const LAYOUT: u32 = FIRST;

    fn older(_layout: u32, _body: &[u8]) -> Option<Result<Self, Refusal>> {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unread {
    #[error("{record} is written in layout {layout}, and this release reads up to {newest}")]
    Unknown {
        record: &'static str,
        layout: u32,
        newest: u32,
    },
    #[error("{record} does not decode: {reason}")]
    Damaged {
        record: &'static str,
        reason: String,
    },
}

pub fn encode<T: Stored>(record: &T) -> Vec<u8> {
    let body = abi::encode(record);
    match T::LAYOUT {
        FIRST => body,
        layout => [MARK.as_slice(), &layout.to_le_bytes(), &body].concat(),
    }
}

pub fn decode<T: Stored>(bytes: &[u8]) -> Result<T, Unread> {
    let (layout, body) = layout_of(bytes);
    let read = match layout == T::LAYOUT {
        true => Some(abi::decode(body)),
        false => T::older(layout, body),
    };
    let Some(read) = read else {
        return Err(Unread::Unknown {
            record: T::RECORD,
            layout,
            newest: T::LAYOUT,
        });
    };
    read.map_err(|refusal| Unread::Damaged {
        record: T::RECORD,
        reason: refusal.sentence,
    })
}

fn layout_of(bytes: &[u8]) -> (u32, &[u8]) {
    let marked = bytes
        .strip_prefix(&MARK)
        .and_then(|rest| rest.split_first_chunk::<4>());
    match marked {
        Some((layout, body)) => (u32::from_le_bytes(*layout), body),
        None => (FIRST, bytes),
    }
}

#[cfg(test)]
mod tests;
