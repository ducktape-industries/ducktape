use crate::authenticated::data::Data;
use commonware_codec::{Buf, EncodeSize, Error, Read, ReadExt, Write, varint::UInt};
use commonware_runtime::{BufMut, IoBuf};

/// Prefix that identifies the message as a Data message.
pub const DATA_PREFIX: u8 = crate::authenticated::data::DATA_PREFIX; // 0
/// Prefix that identifies the message as a Ping message.
pub const PING_PREFIX: u8 = 1;
/// Prefix that identifies the message as a Stated data message.
pub const STATED_PREFIX: u8 = crate::authenticated::data::STATED_PREFIX; // 208
/// Prefix that identifies the message as a Credit message.
pub const CREDIT_PREFIX: u8 = STATED_PREFIX + 1;
/// Prefix that identifies the message as a Refused message.
pub const REFUSED_PREFIX: u8 = STATED_PREFIX + 2;
/// Prefix of a Credit message from a node of before these prefixes moved. Such a node writes
/// one to each peer it still takes for its like, and a peer that answers with none is written
/// nothing else of theirs.
pub const CREDIT_BEFORE_PREFIX: u8 = 3;

/// The messages that can be sent between peers.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "arbitrary", derive(arbitrary::Arbitrary))]
pub enum Message {
    Data(Data),
    Ping,
    /// Data on a stated channel, which the sender sent within the receiver's credit.
    Stated { token: u64, data: Data },
    /// The sender may send `amount` more stated messages on `channel`.
    Credit { channel: u64, amount: u64 },
    /// The stated message `token` on `channel` was not taken.
    Refused { channel: u64, token: u64 },
    /// A credit under its earlier prefix, which the reader passes over.
    CreditBefore { channel: u64, amount: u64 },
}

impl From<Data> for Message {
    fn from(data: Data) -> Self {
        Self::Data(data)
    }
}

impl EncodeSize for Message {
    fn encode_size(&self) -> usize {
        (match self {
            Self::Data(data) => data.encode_size(),
            Self::Ping => 0, // Ping has no payload
            Self::Stated { token, data } => data.encode_size() + UInt(*token).encode_size(),
            Self::Credit { channel, amount } | Self::CreditBefore { channel, amount } => {
                UInt(*channel).encode_size() + UInt(*amount).encode_size()
            }
            Self::Refused { channel, token } => {
                UInt(*channel).encode_size() + UInt(*token).encode_size()
            }
        }) + 1 // 1 bytes for Message discriminant
    }
}

impl Write for Message {
    fn write(&self, buf: &mut impl BufMut) {
        match self {
            Self::Data(data) => {
                DATA_PREFIX.write(buf); // Discriminant for Data
                data.write(buf);
            }
            Self::Ping => {
                PING_PREFIX.write(buf); // Discriminant for Ping
            }
            Self::Stated { token, data } => {
                STATED_PREFIX.write(buf);
                UInt(data.channel).write(buf);
                UInt(*token).write(buf);
                data.message.write(buf);
            }
            Self::Credit { channel, amount } => {
                CREDIT_PREFIX.write(buf);
                UInt(*channel).write(buf);
                UInt(*amount).write(buf);
            }
            Self::Refused { channel, token } => {
                REFUSED_PREFIX.write(buf);
                UInt(*channel).write(buf);
                UInt(*token).write(buf);
            }
            Self::CreditBefore { channel, amount } => {
                CREDIT_BEFORE_PREFIX.write(buf);
                UInt(*channel).write(buf);
                UInt(*amount).write(buf);
            }
        }
    }
}

impl Read for Message {
    type Cfg = usize; // Maximum amount of data to read

    fn read_cfg(buf: &mut impl Buf, max_data_length: &Self::Cfg) -> Result<Self, Error> {
        let message_type = <u8>::read(buf)?;
        match message_type {
            DATA_PREFIX => {
                let data = Data::read_cfg(buf, &(..=*max_data_length).into())?;
                Ok(Self::Data(data))
            }
            PING_PREFIX => Ok(Self::Ping),
            STATED_PREFIX => {
                let channel = UInt::read(buf)?.into();
                let token = UInt::read(buf)?.into();
                let message = IoBuf::read_cfg(buf, &(..=*max_data_length).into())?;
                Ok(Self::Stated {
                    token,
                    data: Data { channel, message },
                })
            }
            CREDIT_PREFIX => {
                let channel = UInt::read(buf)?.into();
                let amount = UInt::read(buf)?.into();
                Ok(Self::Credit { channel, amount })
            }
            REFUSED_PREFIX => {
                let channel = UInt::read(buf)?.into();
                let token = UInt::read(buf)?.into();
                Ok(Self::Refused { channel, token })
            }
            CREDIT_BEFORE_PREFIX => {
                let channel = UInt::read(buf)?.into();
                let amount = UInt::read(buf)?.into();
                Ok(Self::CreditBefore { channel, amount })
            }
            other => Err(Error::InvalidEnum(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authenticated::{
        MAX_PAYLOAD_OVERHEAD,
        data::allocations::{allocation_calls_during, frame},
    };
    use commonware_codec::{Decode as _, Encode as _, Error};
    use commonware_runtime::IoBufs;
    use commonware_utils::Widen;

    #[test]
    fn test_data_prefix_value() {
        assert_eq!(DATA_PREFIX, 0);
    }

    #[test]
    fn test_max_payload_overhead() {
        let message = IoBuf::from(vec![0; 1 << 29]);
        let message_len = message.len();
        let payload = Message::Stated {
            token: u64::MAX,
            data: Data {
                channel: u64::MAX,
                message,
            },
        };
        assert_eq!(
            payload.encode_size(),
            message_len + MAX_PAYLOAD_OVERHEAD as usize
        );
    }

    #[test]
    fn test_ping_fits_framing_overhead() {
        let overhead: usize = Widen::widen(MAX_PAYLOAD_OVERHEAD);
        assert!(Message::Ping.encode_size() <= overhead);
    }

    #[test]
    fn this_patchs_frames_are_numbered_far_from_upstreams() {
        let credit = Message::Credit {
            channel: 7,
            amount: 128,
        };
        assert_eq!(credit.encode()[0], 209);
        let refused = Message::Refused {
            channel: 7,
            token: 300,
        };
        assert_eq!(refused.encode()[0], 210);
        let before: &[u8] = &[3, 7, 128, 1];
        assert!(matches!(
            Message::decode_cfg(IoBuf::from(before), &0),
            Ok(Message::CreditBefore {
                channel: 7,
                amount: 128,
            })
        ));
        for free in 4..208 {
            assert!(Message::decode_cfg(IoBuf::from(vec![free, 0, 0]), &0).is_err());
        }
    }

    #[test]
    fn stated_frames_round_trip() {
        let frames = [
            Message::Stated {
                token: 300,
                data: Data {
                    channel: 7,
                    message: IoBuf::from(b"ask"),
                },
            },
            Message::Credit {
                channel: 7,
                amount: 128,
            },
            Message::Refused {
                channel: 7,
                token: 300,
            },
            Message::CreditBefore {
                channel: 7,
                amount: 128,
            },
        ];
        for frame in frames {
            let encoded = frame.encode();
            assert_eq!(encoded.len(), frame.encode_size());
            let decoded = Message::decode_cfg(encoded, &3).expect("within limit");
            assert_eq!(format!("{decoded:?}"), format!("{frame:?}"));
        }
    }

    #[test]
    fn stated_frame_matches_the_encoded_stated_data() {
        let frame = Message::Stated {
            token: 300,
            data: Data {
                channel: 7,
                message: IoBuf::from(b"ask"),
            },
        };
        let encoded = crate::authenticated::data::EncodedData::stated(
            7,
            300,
            IoBufs::from(IoBuf::from(b"ask")),
        );
        assert_eq!(
            encoded.payload.coalesce(),
            IoBufs::from(frame.encode()).coalesce()
        );
    }

    #[test]
    fn test_decode_data_within_limit() {
        let payload = Message::Data(Data {
            channel: 7,
            message: IoBuf::from(b"ping"),
        });
        let encoded = payload.encode();

        let decoded = Message::decode_cfg(encoded, &4).expect("within limit");
        match decoded {
            Message::Data(data) => {
                assert_eq!(data.channel, 7);
                assert_eq!(data.message, IoBuf::from(b"ping"));
            }
            other => panic!("unexpected message variant: {other:?}"),
        }
    }

    #[test]
    fn test_decode_data_exceeding_limit() {
        let payload = Message::Data(Data {
            channel: 9,
            message: IoBuf::from(b"hello"),
        });
        let encoded = payload.encode();

        let result = Message::decode_cfg(encoded, &4);
        assert!(matches!(result, Err(Error::InvalidLength(5))));
    }

    #[cfg(feature = "arbitrary")]
    mod conformance {
        use super::*;
        use commonware_codec::conformance::CodecConformance;

        commonware_conformance::conformance_tests! {
            CodecConformance<Message>,
        }
    }

    /// Decoding a data frame through the message type the peer actor uses neither copies the
    /// message nor allocates owner records for it.
    #[commonware_macros::test_group("miri")]
    #[test]
    fn test_decode_does_not_allocate() {
        let original = Data {
            channel: 12345,
            message: IoBuf::from(b"Hello, world!"),
        };
        let (frame, bytes) = frame(&Message::Data(original.clone()).encode());
        let (decoded, calls) =
            allocation_calls_during(|| Message::decode_cfg(frame, &1024).unwrap());
        assert_eq!(calls, 0);
        let Message::Data(decoded) = decoded else {
            panic!("expected a data frame");
        };
        assert_eq!(decoded, original);
        assert!(bytes.contains(&decoded.message.as_ptr()));
    }
}
