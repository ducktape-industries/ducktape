//! What two members say to each other of a proposed block: the list of what it carries, what the one
//! that reads it lacks, and those frames. A message this build cannot read is passed over, so a new
//! kind goes at the end.
use bytes::{BufMut, Bytes};
use chain_frame::block::{Block, Digest, Filling};
use commonware_codec::varint::UInt;
use commonware_codec::{Buf, DecodeExt as _, Encode as _, EncodeSize, Error, RangeCfg};
use commonware_codec::{Read, ReadExt as _, Write};
use commonware_consensus::types::Round;
use commonware_cryptography::{Hasher as _, Sha256};

use crate::arrived::Name;

const LIST: u8 = 0;
const ASK: u8 = 1;
const ANSWER: u8 = 2;

const NAMED: u8 = 0;
const WHOLE: u8 = 1;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Message {
    List(List),
    Ask(Ask),
    Answer(Answer),
}

/// A block proposed in `round`. Its head is the block with no frames as a block writes itself, so
/// whatever a later form of it says there goes along.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct List {
    pub(crate) round: Round,
    pub(crate) id: Digest,
    pub(crate) head: Bytes,
    pub(crate) parts: Vec<Part>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Part {
    /// A frame every validator is handed as it is taken.
    Named { name: Name, length: u32 },
    /// A frame only the block's maker has.
    Whole(Bytes),
}

/// The places in the list of the frames asked for, each once and in order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Ask {
    pub(crate) id: Digest,
    pub(crate) places: Vec<u32>,
}

/// The frames asked for, or none where whoever was asked no longer holds the block.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Answer {
    pub(crate) id: Digest,
    pub(crate) frames: Vec<Bytes>,
}

impl List {
    pub(crate) fn of(round: Round, id: Digest, block: &Block) -> List {
        List {
            round,
            id,
            head: block.head().encode(),
            parts: block.frames.iter().map(Part::of).collect(),
        }
    }

    /// The block with no frames, unless the list is of none a chain could carry.
    pub(crate) fn head(&self) -> Option<Block> {
        let head = Block::decode(self.head.clone()).ok()?;
        let bare = head.frames.is_empty();
        let fits = Filling::fits(&head, self.parts.iter().map(Part::length));
        (bare && fits).then_some(head)
    }
}

impl Part {
    fn of(frame: &Bytes) -> Part {
        let length = u32::try_from(frame.len());
        match (Block::makes(frame), length) {
            (false, Ok(length)) => Part::Named {
                name: Sha256::hash(&[frame]),
                length,
            },
            _ => Part::Whole(frame.clone()),
        }
    }

    fn length(&self) -> usize {
        match self {
            Part::Named { length, .. } => *length as usize,
            Part::Whole(frame) => frame.len(),
        }
    }
}

impl Ask {
    /// What `block` has at the places asked for, or nothing where they are none a reader of its list
    /// would ask for. Each is asked for once, so an answer is never longer than the block.
    pub(crate) fn of(&self, block: &Block) -> Vec<Bytes> {
        let in_order = self.places.is_sorted_by(|earlier, later| earlier < later);
        if !in_order {
            return Vec::new();
        }
        let frames = (self.places.iter()).map(|place| block.frames.get(*place as usize).cloned());
        frames.collect::<Option<_>>().unwrap_or_default()
    }
}

/// A list, or a run of bytes, of any length: the message that holds it bounds it.
fn any() -> RangeCfg<usize> {
    RangeCfg::from(0..=usize::MAX)
}

impl Read for Message {
    type Cfg = ();

    fn read_cfg(reader: &mut impl Buf, (): &()) -> Result<Message, Error> {
        match u8::read(reader)? {
            LIST => Ok(Message::List(List {
                round: Round::read(reader)?,
                id: Digest::read(reader)?,
                head: Bytes::read_cfg(reader, &any())?,
                parts: Vec::read_cfg(reader, &(any(), ()))?,
            })),
            ASK => Ok(Message::Ask(Ask {
                id: Digest::read(reader)?,
                places: Vec::<UInt<u32>>::read_cfg(reader, &(any(), ()))?
                    .into_iter()
                    .map(Into::into)
                    .collect(),
            })),
            ANSWER => Ok(Message::Answer(Answer {
                id: Digest::read(reader)?,
                frames: Vec::read_cfg(reader, &(any(), any()))?,
            })),
            kind => Err(Error::InvalidEnum(kind)),
        }
    }
}

impl Write for Message {
    fn write(&self, writer: &mut impl BufMut) {
        match self {
            Message::List(list) => {
                LIST.write(writer);
                list.round.write(writer);
                list.id.write(writer);
                list.head.write(writer);
                list.parts.write(writer);
            }
            Message::Ask(ask) => {
                ASK.write(writer);
                ask.id.write(writer);
                ask.places.len().write(writer);
                for place in &ask.places {
                    UInt(*place).write(writer);
                }
            }
            Message::Answer(answer) => {
                ANSWER.write(writer);
                answer.id.write(writer);
                answer.frames.write(writer);
            }
        }
    }
}

impl EncodeSize for Message {
    fn encode_size(&self) -> usize {
        let said = match self {
            Message::List(list) => {
                list.round.encode_size()
                    + list.id.encode_size()
                    + list.head.encode_size()
                    + list.parts.encode_size()
            }
            Message::Ask(ask) => {
                let places = ask.places.iter().map(|place| UInt(*place).encode_size());
                ask.id.encode_size() + ask.places.len().encode_size() + places.sum::<usize>()
            }
            Message::Answer(answer) => answer.id.encode_size() + answer.frames.encode_size(),
        };
        LIST.encode_size() + said
    }
}

impl Read for Part {
    type Cfg = ();

    fn read_cfg(reader: &mut impl Buf, (): &()) -> Result<Part, Error> {
        match u8::read(reader)? {
            NAMED => Ok(Part::Named {
                name: Name::read(reader)?,
                length: UInt::read(reader)?.into(),
            }),
            WHOLE => Ok(Part::Whole(Bytes::read_cfg(reader, &any())?)),
            kind => Err(Error::InvalidEnum(kind)),
        }
    }
}

impl Write for Part {
    fn write(&self, writer: &mut impl BufMut) {
        match self {
            Part::Named { name, length } => {
                NAMED.write(writer);
                name.write(writer);
                UInt(*length).write(writer);
            }
            Part::Whole(frame) => {
                WHOLE.write(writer);
                frame.write(writer);
            }
        }
    }
}

impl EncodeSize for Part {
    fn encode_size(&self) -> usize {
        let said = match self {
            Part::Named { name, length } => name.encode_size() + UInt(*length).encode_size(),
            Part::Whole(frame) => frame.encode_size(),
        };
        NAMED.encode_size() + said
    }
}

#[cfg(test)]
mod tests {
    use commonware_codec::Decode as _;
    use commonware_consensus::types::{Epoch, View};
    use commonware_cryptography::Digestible as _;

    use super::*;

    fn block() -> Block {
        let parent = abi::chain::Tip {
            height: 3,
            id: [1; 32],
        };
        let mut block = Block::next(parent, 9, vec![vec![1; 80], vec![2; 90]]);
        block.settle(chain_frame::block::Settled {
            height: 2,
            root: [4; 32],
        });
        block
    }

    #[test]
    fn each_message_is_read_as_it_was_written_and_a_later_kind_is_none_of_them() {
        let (block, id) = (block(), block().digest());
        let round = Round::new(Epoch::new(2), View::new(300));
        let list = List::of(round, id, &block);
        assert!(matches!(
            list.parts.as_slice(),
            [Part::Named { length: 80, .. }, Part::Named { length: 90, .. }, Part::Whole(settled)]
                if *settled == block.frames[2]
        ));
        assert_eq!(list.head().unwrap(), block.head());
        let messages = [
            Message::List(list),
            Message::Ask(Ask {
                id,
                places: vec![0, 1, 200],
            }),
            Message::Answer(Answer {
                id,
                frames: block.frames.clone(),
            }),
        ];
        for message in messages {
            let written = message.encode();
            assert_eq!(written.len(), message.encode_size());
            assert_eq!(Message::decode_cfg(written, &()).unwrap(), message);
        }
        let later = Bytes::from_static(&[3, 0, 0]);
        assert!(Message::decode_cfg(later, &()).is_err());
    }

    #[test]
    fn an_ask_is_answered_with_what_it_names_and_one_that_repeats_a_place_with_nothing() {
        let block = block();
        let answered = |places: &[u32]| {
            let ask = Ask {
                id: block.digest(),
                places: places.to_vec(),
            };
            ask.of(&block)
        };
        assert_eq!(answered(&[0, 2]), [&block.frames[0], &block.frames[2]]);
        for wrong in [&[1, 1][..], &[1, 0], &[0, 3]] {
            assert!(answered(wrong).is_empty());
        }
    }
}
