//! The protocol version each tag of what a frame or a program asks the kernel began at. A node
//! decodes under the version its network voted, so a later tag refuses there as it does on a
//! build that never knew it. A new tag gets its row in [`LATER`], and a new word of an enum that
//! has `Other` gets `Other`'s version: every build reads its byte from there on.
use std::sync::LazyLock;

use borsh::BorshDeserialize;
use borsh::schema::{BorshSchemaContainer, Definition, Fields};

use crate::open::{OTHER, OTHER_TAG};
use crate::version::Version;
use crate::{HostOp, Refusal, Scheme, carrier, open, reason, role::reads};

pub const FIRST: u64 = Version::First as u64;

pub const SCHEME: &str = "Scheme";

/// A tag that began after [`FIRST`]: its enum, its number and variant there, and the version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Later {
    pub kind: &'static str,
    pub tag: u8,
    pub name: &'static str,
    pub version: Version,
}

pub const LATER: &[Later] = &[
    Later {
        kind: SCHEME,
        tag: Scheme::SlhDsaSha2_192s as u8,
        name: "SlhDsaSha2_192s",
        version: Version::Bulk,
    },
    Later {
        kind: "Capability",
        tag: OTHER_TAG,
        name: OTHER,
        version: Version::OpenWords,
    },
];

pub fn began(kind: &str, tag: u8) -> u64 {
    LATER
        .iter()
        .find(|later| later.kind == kind && later.tag == tag)
        .map_or(FIRST, |later| later.version as u64)
}

pub const fn began_named(kind: &str, name: &str) -> u64 {
    let mut index = 0;
    while index < LATER.len() {
        let later = &LATER[index];
        let named = same(later.kind, kind) && same(later.name, name);
        if named {
            return later.version as u64;
        }
        index += 1;
    }
    FIRST
}

const fn same(one: &str, other: &str) -> bool {
    let (one, other) = (one.as_bytes(), other.as_bytes());
    if one.len() != other.len() {
        return false;
    }
    let mut index = 0;
    while index < one.len() {
        if one[index] != other[index] {
            return false;
        }
        index += 1;
    }
    true
}

impl Scheme {
    pub fn began(self) -> u64 {
        began(SCHEME, self as u8)
    }
}

/// A type a block's frames and programs send the kernel.
pub trait Asked: BorshDeserialize {
    fn unread_from(bytes: &[u8], version: u64) -> Option<usize>;
}

pub fn decode_at<T: Asked>(bytes: &[u8], version: u64) -> Result<T, Refusal> {
    let reads_every_tag = LATER.iter().all(|later| later.version as u64 <= version);
    if reads_every_tag {
        return crate::decode(bytes);
    }
    match T::unread_from(bytes, version) {
        Some(at) => Err(unknown(bytes[at])),
        None => crate::decode(bytes),
    }
}

fn unknown(tag: u8) -> Refusal {
    Refusal::new(reason::PROTOCOL, format!("Unexpected variant tag: {tag:?}"))
}

/// One schema and the name [`LATER`] gives its root, since several roots are declared alike.
pub struct Root {
    pub name: &'static str,
    pub schema: BorshSchemaContainer,
}

impl Root {
    fn of<T: borsh::BorshSchema>(name: &'static str) -> Root {
        Root {
            name,
            schema: BorshSchemaContainer::for_type::<T>(),
        }
    }

    pub fn kind<'n>(&'n self, declared: &'n str) -> &'n str {
        match declared == self.schema.declaration() {
            true => self.name,
            false => declared,
        }
    }

    fn unread_from(&self, bytes: &[u8], version: u64) -> Option<usize> {
        let mut walk = Walk {
            root: self,
            bytes,
            at: 0,
            version,
        };
        match walk.over(self.schema.declaration()) {
            Ok(()) | Err(Stop::Ended) => None,
            Err(Stop::Unread(at)) => Some(at),
        }
    }
}

static HOST_OP: LazyLock<Root> = LazyLock::new(|| Root::of::<HostOp>("HostOp"));
static READS_OP: LazyLock<Root> = LazyLock::new(|| Root::of::<reads::Op>("reads::Op"));
static HALO_ACT: LazyLock<Root> = LazyLock::new(|| Root::of::<carrier::halo::Act>("halo::Act"));
static VALSET_ACT: LazyLock<Root> =
    LazyLock::new(|| Root::of::<carrier::valset::Act>("valset::Act"));
static SESSIONS_ACT: LazyLock<Root> =
    LazyLock::new(|| Root::of::<carrier::sessions::Act>("sessions::Act"));

const ACT: &str = "carrier::Act";

fn act_root(tag: u8) -> Option<&'static Root> {
    match tag {
        0 => Some(&HALO_ACT),
        1 => Some(&VALSET_ACT),
        2 => Some(&SESSIONS_ACT),
        _ => None,
    }
}

impl Asked for HostOp {
    fn unread_from(bytes: &[u8], version: u64) -> Option<usize> {
        HOST_OP.unread_from(bytes, version)
    }
}

impl Asked for reads::Op {
    fn unread_from(bytes: &[u8], version: u64) -> Option<usize> {
        READS_OP.unread_from(bytes, version)
    }
}

impl Asked for carrier::Act {
    fn unread_from(bytes: &[u8], version: u64) -> Option<usize> {
        let (&tag, act) = bytes.split_first()?;
        if began(ACT, tag) > version {
            return Some(0);
        }
        let inside = act_root(tag)?.unread_from(act, version)?;
        Some(1 + inside)
    }
}

enum Stop {
    Ended,
    Unread(usize),
}

struct Walk<'w> {
    root: &'w Root,
    bytes: &'w [u8],
    at: usize,
    version: u64,
}

impl Walk<'_> {
    fn over(&mut self, declared: &str) -> Result<(), Stop> {
        let schema = &self.root.schema;
        match schema.get_definition(declared).ok_or(Stop::Ended)? {
            Definition::Primitive(size) => self.skip(usize::from(*size)),
            Definition::Sequence {
                length_width,
                length_range,
                elements,
            } => {
                let count = match length_width {
                    0 => *length_range.end(),
                    width => self.number(usize::from(*width))?,
                };
                self.sequence(count, elements)
            }
            Definition::Tuple { elements } => {
                elements.iter().try_for_each(|element| self.over(element))
            }
            Definition::Enum {
                tag_width,
                variants,
            } => {
                let at = self.at;
                let tag = self.number(usize::from(*tag_width))?;
                let named = variants
                    .iter()
                    .find(|(discriminant, _, _)| u64::try_from(*discriminant) == Ok(tag));
                let other = || {
                    variants
                        .iter()
                        .find(|(discriminant, name, _)| open::other(*discriminant, name))
                };
                let (discriminant, _, fields) = named.or_else(other).ok_or(Stop::Ended)?;
                let begins = u8::try_from(*discriminant)
                    .map_or(FIRST, |tag| began(self.root.kind(declared), tag));
                if begins > self.version {
                    return Err(Stop::Unread(at));
                }
                self.over(fields)
            }
            Definition::Struct { fields } => match fields {
                Fields::NamedFields(fields) => {
                    fields.iter().try_for_each(|(_, field)| self.over(field))
                }
                Fields::UnnamedFields(fields) => {
                    fields.iter().try_for_each(|field| self.over(field))
                }
                Fields::Empty => Ok(()),
            },
        }
    }

    fn sequence(&mut self, count: u64, elements: &str) -> Result<(), Stop> {
        let elements_size = match self.root.schema.get_definition(elements) {
            Some(Definition::Primitive(size)) => Some(u64::from(*size)),
            _ => None,
        };
        if let Some(size) = elements_size {
            let bytes = usize::try_from(count.saturating_mul(size)).map_err(|_| Stop::Ended)?;
            return self.skip(bytes);
        }
        for _ in 0..count {
            let before = self.at;
            self.over(elements)?;
            let takes_no_bytes = self.at == before;
            if takes_no_bytes {
                break;
            }
        }
        Ok(())
    }

    fn skip(&mut self, count: usize) -> Result<(), Stop> {
        self.at = self
            .at
            .checked_add(count)
            .filter(|end| *end <= self.bytes.len())
            .ok_or(Stop::Ended)?;
        Ok(())
    }

    fn number(&mut self, width: usize) -> Result<u64, Stop> {
        let from = self.at;
        self.skip(width)?;
        let little_endian = self.bytes[from..self.at].iter().rev();
        Ok(little_endian.fold(0, |number, byte| (number << 8) | u64::from(*byte)))
    }
}

#[cfg(test)]
mod tests;
