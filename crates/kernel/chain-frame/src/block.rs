//! A block, its bytes and its id. Under `Form::Whole` the id is the digest of all its bytes. Under
//! `Form::Headed` it is the digest of its heading, itself the bytes of a small `Whole` block, so a
//! reader of either checks the id one way and needs no more of a headed block than that.
use abi::chain::Tip;
use abi::protocol::Beginning;
use abi::prove::{RESERVED, SETTLED};
use bytes::{BufMut, Bytes};
use commonware_codec::{
    Buf, Encode as _, EncodeSize, Error, RangeCfg, Read, ReadExt as _, Write, varint::UInt,
};
use commonware_consensus::Heightable;
use commonware_consensus::types::Height;
use commonware_cryptography::{Digestible, Hasher as _, Sha256, sha256};
use commonware_storage::bmt::Builder;

pub type Digest = sha256::Digest;

pub use abi::BLOCK_BYTES;
const ENVELOPE_BYTES: usize = 1 << 17;
pub const MESSAGE_BYTES: u32 = (BLOCK_BYTES + ENVELOPE_BYTES) as u32;

/// The frame a headed block is written with before its own, a name where a settled record has a root.
/// A build from before `Form::Headed` reads such a block as one more of its own, under an id nobody
/// asks it for, and blames nobody for it.
const MARK: Settled = Settled {
    height: RESERVED,
    root: *b"ducktape:headed\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
};

/// What a block's id is the digest of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// The block's bytes.
    Whole,
    /// The block's heading: its height, parent and time, the root of its body and the settled record
    /// it ends with.
    Headed,
}

impl Form {
    fn mark(self) -> Option<Bytes> {
        match self {
            Form::Whole => None,
            Form::Headed => Some(Bytes::from(MARK.frame())),
        }
    }
}

/// How much of what a block carries may be with its maker alone. Its line hands that to each of the
/// other validators before the block has its votes: at 2 Mbit/s to 99 of them in 26 s, of the 31 s a
/// view waits.
pub const LACKED_BYTES: usize = 64 << 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settled {
    pub height: u64,
    pub root: [u8; 32],
}

impl Settled {
    pub fn frame(&self) -> Vec<u8> {
        [
            SETTLED,
            self.height.to_le_bytes().as_slice(),
            self.root.as_slice(),
        ]
        .concat()
    }

    pub fn read(frame: &[u8]) -> Option<Settled> {
        let rest = frame.strip_prefix(SETTLED)?;
        let (height, root) = rest.split_first_chunk::<8>()?;
        let root = <[u8; 32]>::try_from(root).ok()?;
        Some(Settled {
            height: u64::from_le_bytes(*height),
            root,
        })
    }

    fn room(frames: usize) -> usize {
        let counted = (frames + 1).encode_size() - frames.encode_size();
        let blank = Settled {
            height: 0,
            root: [0; 32],
        };
        counted + blank.frame().encode_size()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub form: Form,
    pub height: u64,
    pub parent: Digest,
    pub time: u64,
    pub frames: Vec<Bytes>,
}

/// How full a block is, while the frames it is to carry are picked.
#[derive(Clone, Copy, Debug)]
pub struct Filling {
    size: usize,
    frames: usize,
    lacked: usize,
}

impl Filling {
    pub fn of(block: &Block) -> Filling {
        Filling {
            size: block.counted_size(),
            frames: block.frames.len(),
            lacked: 0,
        }
    }

    /// Counts `frame` in, unless a block with it could not be sealed, or holds more than
    /// [`LACKED_BYTES`] of frames that are not `held` by a quorum.
    pub fn takes(&mut self, frame: &Bytes, held: bool) -> bool {
        let mut grown = self.with(frame.len());
        if !held {
            grown.lacked += frame.len();
        }
        let sealable = grown.size + Settled::room(grown.frames) <= BLOCK_BYTES;
        let takes = sealable && grown.lacked <= LACKED_BYTES;
        if takes {
            *self = grown;
        }
        takes
    }

    /// Whether a chain carries the block that `head` is with frames of these lengths.
    pub fn fits(head: &Block, lengths: impl IntoIterator<Item = usize>) -> bool {
        let empty = Filling::of(head);
        let filled = lengths.into_iter().fold(empty, Filling::with);
        filled.size <= BLOCK_BYTES
    }

    fn with(self, length: usize) -> Filling {
        let frames = self.frames + 1;
        let counted = frames.encode_size() - self.frames.encode_size();
        Filling {
            size: self.size + counted + length.encode_size() + length,
            frames,
            lacked: self.lacked,
        }
    }
}

impl Block {
    pub fn genesis(network: &[u8], time: u64) -> Block {
        Block {
            form: Form::Whole,
            height: 0,
            parent: Sha256::hash(&[network]),
            time,
            frames: Vec::new(),
        }
    }

    pub fn founded(network: &[u8], time: u64, beginning: &Beginning) -> Block {
        let mut block = Self::genesis(network, time);
        let frame = beginning.frame(|facts| Sha256::hash(&[facts]).0);
        block.frames.push(Bytes::from(frame));
        block
    }

    pub fn next(parent: Tip, time: u64, frames: Vec<Vec<u8>>) -> Block {
        Block {
            form: Form::Whole,
            height: parent.height + 1,
            parent: sha256::Digest(parent.id),
            time,
            frames: frames.into_iter().map(Bytes::from).collect(),
        }
    }

    pub fn packed(parent: Tip, time: u64, frames: impl IntoIterator<Item = Bytes>) -> Block {
        let mut block = Block::next(parent, time, Vec::new());
        let mut filling = Filling::of(&block);
        let fit = frames
            .into_iter()
            .take_while(|frame| filling.takes(frame, true));
        block.frames.extend(fit);
        block
    }

    pub fn carries(frame: &[u8]) -> bool {
        Block::carries_length(frame.len())
    }

    pub fn carries_length(frame: usize) -> bool {
        let Ok(length) = u32::try_from(frame) else {
            return false;
        };
        let widest = Tip {
            height: u64::MAX - 1,
            id: [0; 32],
        };
        let mut sealed = Block::next(widest, u64::MAX, Vec::new());
        sealed.settle(Settled {
            height: u64::MAX,
            root: [0; 32],
        });
        let counted = 2usize.encode_size() - 1usize.encode_size();
        sealed.encode_size() + counted + UInt(length).encode_size() + frame <= BLOCK_BYTES
    }

    pub fn settle(&mut self, settled: Settled) {
        self.frames.push(Bytes::from(settled.frame()));
    }

    /// Whether a block's maker writes `frame` itself, so that no pool holds it.
    pub fn makes(frame: &[u8]) -> bool {
        Settled::read(frame).is_some()
    }

    /// The block with none of its frames.
    pub fn head(&self) -> Block {
        Block {
            form: self.form,
            height: self.height,
            parent: self.parent,
            time: self.time,
            frames: Vec::new(),
        }
    }

    /// The block with these frames in place of its own, unless they are the lines of a heading. Those
    /// have the id of the block the heading is of, and whoever holds blocks by their ids would take
    /// them for it.
    pub fn holding(self, frames: Vec<Bytes>) -> Option<Block> {
        let first = frames.first().and_then(|frame| Settled::read(frame));
        let lines = first.is_some_and(|record| record.height == RESERVED);
        let heading = self.form == Form::Whole && lines;
        (!heading).then_some(Block { frames, ..self })
    }

    pub fn records(&self) -> impl Iterator<Item = (usize, Settled)> + '_ {
        self.frames
            .iter()
            .enumerate()
            .filter_map(|(index, frame)| Some((index, Settled::read(frame)?)))
    }

    pub fn carries_only_records(&self) -> bool {
        self.records().count() == self.frames.len()
    }

    pub fn tip(&self) -> Tip {
        Tip {
            height: self.height,
            id: self.digest().0,
        }
    }

    pub fn links_to(&self, tip: Tip) -> bool {
        self.height == tip.height + 1 && self.parent.0 == tip.id
    }

    pub fn follows(&self, parent: &Block) -> bool {
        let not_backdated = self.time >= parent.time;
        let carried = self.counted_size() <= BLOCK_BYTES;
        not_backdated && carried
    }

    /// The bytes the block's id is the digest of, which `light` reads the block from.
    pub fn heading(&self) -> Bytes {
        let heading = match self.form {
            Form::Whole => return self.encode(),
            Form::Headed => Block {
                form: Form::Whole,
                height: self.height,
                parent: self.parent,
                time: self.time,
                frames: self.heading_lines(),
            },
        };
        heading.encode()
    }

    fn heading_lines(&self) -> Vec<Bytes> {
        let settles = (self.frames.last()).is_some_and(|last| Settled::read(last).is_some());
        let (body, record) = (self.frames).split_at(self.frames.len() - usize::from(settles));
        let mut tree = Builder::<Sha256>::new(body.len());
        for frame in body {
            tree.add(&Sha256::hash(&[frame]));
        }
        let body = Settled {
            height: RESERVED,
            root: tree.build().root().0,
        };
        let mut lines = vec![Bytes::from(body.frame())];
        lines.extend_from_slice(record);
        lines
    }

    fn counted_size(&self) -> usize {
        UInt(self.height).encode_size()
            + self.parent.encode_size()
            + UInt(self.time).encode_size()
            + self.frames.encode_size()
    }

    fn mark_size(&self) -> usize {
        let Some(mark) = self.form.mark() else {
            return 0;
        };
        let counted = (self.frames.len() + 1).encode_size() - self.frames.len().encode_size();
        counted + mark.encode_size()
    }

    fn whole_digest(&self) -> Digest {
        let mut head = Vec::new();
        UInt(self.height).write(&mut head);
        self.parent.write(&mut head);
        UInt(self.time).write(&mut head);
        self.frames.len().write(&mut head);
        let mut hasher = Sha256::default();
        hasher.update(&head);
        for frame in &self.frames {
            let mut length = Vec::new();
            frame.len().write(&mut length);
            hasher.update(&length).update(frame);
        }
        hasher.finalize().1
    }
}

impl Write for Block {
    fn write(&self, writer: &mut impl BufMut) {
        let mark = self.form.mark();
        UInt(self.height).write(writer);
        self.parent.write(writer);
        UInt(self.time).write(writer);
        (usize::from(mark.is_some()) + self.frames.len()).write(writer);
        for frame in mark.iter().chain(&self.frames) {
            frame.write(writer);
        }
    }
}

impl Read for Block {
    type Cfg = ();

    fn read_cfg(reader: &mut impl Buf, _: &Self::Cfg) -> Result<Self, Error> {
        let height = UInt::read(reader)?.into();
        let parent = Digest::read(reader)?;
        let time = UInt::read(reader)?.into();
        let unbounded = RangeCfg::from(0..=usize::MAX);
        let mut frames = Vec::<Bytes>::read_cfg(reader, &(unbounded, unbounded))?;
        let marked = frames.first() == Form::Headed.mark().as_ref();
        let form = match marked {
            true => Form::Headed,
            false => Form::Whole,
        };
        if marked {
            frames.remove(0);
        }
        let head = Block {
            form,
            height,
            parent,
            time,
            frames: Vec::new(),
        };
        let heading = Error::Invalid("Block", "a heading stands for a block");
        head.holding(frames).ok_or(heading)
    }
}

impl EncodeSize for Block {
    fn encode_size(&self) -> usize {
        self.mark_size() + self.counted_size()
    }
}

impl Digestible for Block {
    type Digest = Digest;

    fn digest(&self) -> Digest {
        match self.form {
            Form::Whole => self.whole_digest(),
            Form::Headed => Sha256::hash(&[&self.heading()]),
        }
    }
}

impl Heightable for Block {
    fn height(&self) -> Height {
        Height::new(self.height)
    }
}

impl commonware_consensus::Block for Block {
    fn parent(&self) -> Digest {
        self.parent
    }
}

#[cfg(test)]
mod tests;
