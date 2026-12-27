use abi::chain::Tip;
use abi::protocol::Beginning;
use abi::prove::SETTLED;
use bytes::{BufMut, Bytes};
use commonware_codec::{Buf, EncodeSize, Error, RangeCfg, Read, ReadExt as _, Write, varint::UInt};
use commonware_consensus::Heightable;
use commonware_consensus::types::Height;
use commonware_cryptography::{Digestible, Hasher as _, Sha256, sha256};

pub type Digest = sha256::Digest;

pub use abi::BLOCK_BYTES;
const ENVELOPE_BYTES: usize = 1 << 17;
pub const MESSAGE_BYTES: u32 = (BLOCK_BYTES + ENVELOPE_BYTES) as u32;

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
    pub height: u64,
    pub parent: Digest,
    pub time: u64,
    pub frames: Vec<Bytes>,
}

/// The bytes whoever makes a block lets it hold, within what a block may carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Load {
    /// With several frames in it.
    pub together: usize,
    /// With one.
    pub alone: usize,
}

impl Load {
    /// All a block may carry.
    pub const WHOLE: Load = Load {
        together: BLOCK_BYTES,
        alone: BLOCK_BYTES,
    };

    fn of(&self, frames: usize) -> usize {
        let most = match frames {
            0 | 1 => self.together.max(self.alone),
            _ => self.together,
        };
        most.min(BLOCK_BYTES)
    }
}

/// How full a block is, while the frames it is to carry are picked.
#[derive(Clone, Copy, Debug)]
pub struct Filling {
    size: usize,
    frames: usize,
    load: Load,
}

impl Filling {
    pub fn of(block: &Block, load: Load) -> Filling {
        Filling {
            size: block.encode_size(),
            frames: block.frames.len(),
            load,
        }
    }

    /// Counts `frame` in, unless a block with it, once sealed, would hold more than it is let.
    pub fn takes(&mut self, frame: &Bytes) -> bool {
        let grown = self.with(frame.len());
        let fits = grown.size + Settled::room(grown.frames) <= self.load.of(grown.frames);
        if fits {
            *self = grown;
        }
        fits
    }

    /// Whether a chain carries the block that `head` is with frames of these lengths.
    pub fn fits(head: &Block, lengths: impl IntoIterator<Item = usize>) -> bool {
        let empty = Filling::of(head, Load::WHOLE);
        let filled = lengths.into_iter().fold(empty, Filling::with);
        filled.size <= BLOCK_BYTES
    }

    fn with(self, length: usize) -> Filling {
        let frames = self.frames + 1;
        let counted = frames.encode_size() - self.frames.encode_size();
        Filling {
            size: self.size + counted + length.encode_size() + length,
            frames,
            load: self.load,
        }
    }
}

impl Block {
    pub fn genesis(network: &[u8], time: u64) -> Block {
        Block {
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
            height: parent.height + 1,
            parent: sha256::Digest(parent.id),
            time,
            frames: frames.into_iter().map(Bytes::from).collect(),
        }
    }

    pub fn packed(parent: Tip, time: u64, frames: impl IntoIterator<Item = Bytes>) -> Block {
        let mut block = Block::next(parent, time, Vec::new());
        let mut filling = Filling::of(&block, Load::WHOLE);
        let fit = frames.into_iter().take_while(|frame| filling.takes(frame));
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
            height: self.height,
            parent: self.parent,
            time: self.time,
            frames: Vec::new(),
        }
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
        let carried = self.encode_size() <= BLOCK_BYTES;
        not_backdated && carried
    }
}

impl Write for Block {
    fn write(&self, writer: &mut impl BufMut) {
        UInt(self.height).write(writer);
        self.parent.write(writer);
        UInt(self.time).write(writer);
        self.frames.write(writer);
    }
}

impl Read for Block {
    type Cfg = ();

    fn read_cfg(reader: &mut impl Buf, _: &Self::Cfg) -> Result<Self, Error> {
        let height = UInt::read(reader)?.into();
        let parent = Digest::read(reader)?;
        let time = UInt::read(reader)?.into();
        let unbounded = RangeCfg::from(0..=usize::MAX);
        let frames = Vec::<Bytes>::read_cfg(reader, &(unbounded, unbounded))?;
        Ok(Block {
            height,
            parent,
            time,
            frames,
        })
    }
}

impl EncodeSize for Block {
    fn encode_size(&self) -> usize {
        UInt(self.height).encode_size()
            + self.parent.encode_size()
            + UInt(self.time).encode_size()
            + self.frames.encode_size()
    }
}

impl Digestible for Block {
    type Digest = Digest;

    fn digest(&self) -> Digest {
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
