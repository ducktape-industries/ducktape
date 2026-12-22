//! An operation of a commitment's log, in the bytes its leaves hash: a key's write, its delete, or
//! the commit that ends a block and names the first location still active. A log keeps these bytes
//! for good and every node hashes them, so they never change.
use bytes::BufMut;
use commonware_codec::{Buf, EncodeSize, Error, Read, ReadExt as _, ReadRangeExt as _, Write};
use commonware_cryptography::sha256::Digest;

use crate::Location;

const DELETE: u8 = 0xD1;
const UPDATE: u8 = 0xD2;
const COMMIT: u8 = 0xD3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Delete(Digest),
    Update(Digest, Vec<u8>),
    Commit(Option<Vec<u8>>, Location),
}

impl Write for Op {
    fn write(&self, buf: &mut impl BufMut) {
        match self {
            Op::Delete(key) => {
                DELETE.write(buf);
                key.write(buf);
            }
            Op::Update(key, value) => {
                UPDATE.write(buf);
                key.write(buf);
                value.write(buf);
            }
            Op::Commit(metadata, floor) => {
                COMMIT.write(buf);
                metadata.write(buf);
                floor.write(buf);
            }
        }
    }
}

impl EncodeSize for Op {
    fn encode_size(&self) -> usize {
        let body = match self {
            Op::Delete(key) => key.encode_size(),
            Op::Update(key, value) => key.encode_size() + value.encode_size(),
            Op::Commit(metadata, floor) => metadata.encode_size() + floor.encode_size(),
        };
        DELETE.encode_size() + body
    }
}

impl Read for Op {
    type Cfg = ();

    fn read_cfg(buf: &mut impl Buf, _: &()) -> Result<Op, Error> {
        match u8::read(buf)? {
            DELETE => Ok(Op::Delete(Digest::read(buf)?)),
            UPDATE => Ok(Op::Update(Digest::read(buf)?, Vec::read_range(buf, ..)?)),
            COMMIT => {
                let metadata = match bool::read(buf)? {
                    true => Some(Vec::read_range(buf, ..)?),
                    false => None,
                };
                Ok(Op::Commit(metadata, Location::read(buf)?))
            }
            tag => Err(Error::InvalidEnum(tag)),
        }
    }
}
