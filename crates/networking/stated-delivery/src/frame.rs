//! The frames stated delivery writes between two members, by the numbers docs/mesh-frames.md gives
//! them.
#[cfg(test)]
mod tests;

use commonware_codec::{Buf, EncodeSize, Error, Read as _, ReadExt as _, Write, varint::UInt};
use commonware_runtime::{BufMut, IoBuf, IoBufMut, IoBufs};

use crate::{Channel, Token};

pub const STATED: u8 = 208;
pub const CREDIT: u8 = 209;
pub const REFUSED: u8 = 210;
pub const CREDIT_BEFORE: u8 = 3;

pub const TOKEN_OVERHEAD: u32 = 10;

#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    Stated {
        channel: Channel,
        token: Token,
        message: IoBuf,
    },
    Credit {
        channel: Channel,
        amount: u64,
    },
    Refused {
        channel: Channel,
        token: Token,
    },
    CreditBefore {
        channel: Channel,
        amount: u64,
    },
}

impl Frame {
    pub fn read(kind: u8, buf: &mut impl Buf, max_message: usize) -> Result<Frame, Error> {
        let ours = matches!(kind, STATED | CREDIT | REFUSED | CREDIT_BEFORE);
        if !ours {
            return Err(Error::InvalidEnum(kind));
        }
        let channel = UInt::read(buf)?.into();
        let number = UInt::read(buf)?.into();
        Ok(match kind {
            STATED => Frame::Stated {
                channel,
                token: number,
                message: IoBuf::read_cfg(buf, &(..=max_message).into())?,
            },
            CREDIT => Frame::Credit {
                channel,
                amount: number,
            },
            REFUSED => Frame::Refused {
                channel,
                token: number,
            },
            _ => Frame::CreditBefore {
                channel,
                amount: number,
            },
        })
    }

    pub fn stated(channel: Channel, token: Token, mut message: IoBufs) -> IoBufs {
        let len = message.len();
        let size = STATED.encode_size()
            + UInt(channel).encode_size()
            + UInt(token).encode_size()
            + len.encode_size();
        let mut header = IoBufMut::with_capacity(size);
        STATED.write(&mut header);
        UInt(channel).write(&mut header);
        UInt(token).write(&mut header);
        len.write(&mut header);
        message.prepend(header.freeze());
        message
    }

    fn head(&self) -> (u8, u64, u64) {
        match self {
            Frame::Stated { channel, token, .. } => (STATED, *channel, *token),
            Frame::Credit { channel, amount } => (CREDIT, *channel, *amount),
            Frame::Refused { channel, token } => (REFUSED, *channel, *token),
            Frame::CreditBefore { channel, amount } => (CREDIT_BEFORE, *channel, *amount),
        }
    }

    fn message(&self) -> Option<&IoBuf> {
        match self {
            Frame::Stated { message, .. } => Some(message),
            Frame::Credit { .. } | Frame::Refused { .. } | Frame::CreditBefore { .. } => None,
        }
    }
}

impl EncodeSize for Frame {
    fn encode_size(&self) -> usize {
        let (kind, channel, number) = self.head();
        kind.encode_size()
            + UInt(channel).encode_size()
            + UInt(number).encode_size()
            + self.message().map_or(0, IoBuf::encode_size)
    }
}

impl Write for Frame {
    fn write(&self, buf: &mut impl BufMut) {
        let (kind, channel, number) = self.head();
        kind.write(buf);
        UInt(channel).write(buf);
        UInt(number).write(buf);
        if let Some(message) = self.message() {
            message.write(buf);
        }
    }
}
