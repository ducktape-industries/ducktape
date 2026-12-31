//! The protocol version each tag of what a frame or a program asks the kernel began at: a later
//! one refuses there as on a build that never knew it. A new tag gets its row in [`LATER`], a new
//! word of an enum that has `Other` gets `Other`'s version. One a published build reads gets none.
use std::sync::LazyLock;

use borsh::BorshDeserialize;
use borsh::schema::{BorshSchemaContainer, Definition, Fields};

use crate::open::{OTHER, OTHER_TAG};
use crate::role::halo::Capability;
use crate::version::Version;
use crate::{HostOp, Refusal, Scheme, carrier, open, reason, role::reads};

pub const FIRST: u64 = Version::First as u64;

pub const SCHEME: &str = "Scheme";

const CAPABILITY: &str = "Capability";

/// A tag that began after [`FIRST`]: its enum, its number and variant there, and the version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Later {
    pub kind: &'static str,
    pub tag: u8,
    pub name: &'static str,
    pub version: Version,
}

const HALO: &str = "halo::Act";
const VALSET: &str = "valset::Act";
const SESSIONS: &str = "sessions::Act";
const RUNS: &str = "Runs";

pub const LATER: &[Later] = &[
    Later {
        kind: CAPABILITY,
        tag: OTHER_TAG,
        name: OTHER,
        version: Version::OpenWords,
    },
    Later {
        kind: CAPABILITY,
        tag: 10,
        name: "Loopback",
        version: Version::OpenWords,
    },
    Later {
        kind: CAPABILITY,
        tag: 11,
        name: "Command",
        version: Version::OpenWords,
    },
    Later {
        kind: CAPABILITY,
        tag: 12,
        name: "Counts",
        version: Version::OpenWords,
    },
    Later {
        kind: CAPABILITY,
        tag: 13,
        name: "Confined",
        version: Version::OpenWords,
    },
    Later {
        kind: CAPABILITY,
        tag: 14,
        name: "Abroad",
        version: Version::OpenWords,
    },
    Later {
        kind: CAPABILITY,
        tag: 15,
        name: "Upload",
        version: Version::OpenWords,
    },
    Later {
        kind: HALO,
        tag: 3,
        name: "Unrunnable",
        version: Version::Unrunnable,
    },
    Later {
        kind: HALO,
        tag: 4,
        name: RUNS,
        version: Version::Running,
    },
    Later {
        kind: VALSET,
        tag: 2,
        name: RUNS,
        version: Version::Running,
    },
    Later {
        kind: SESSIONS,
        tag: 4,
        name: "Unsigned",
        version: Version::RoomFaults,
    },
    Later {
        kind: SESSIONS,
        tag: 5,
        name: "Fail",
        version: Version::RoomFaults,
    },
    Later {
        kind: "sessions::Act",
        tag: 6,
        name: "Checked",
        version: Version::Growth,
    },
    Later {
        kind: "reads::Op",
        tag: 5,
        name: "Reply",
        version: Version::Replied,
    },
    Later {
        kind: ACT,
        tag: 3,
        name: "Programs",
        version: Version::Prepared,
    },
    Later {
        kind: "programs::Act",
        tag: 0,
        name: "Prepared",
        version: Version::Prepared,
    },
    stowed("HostOp", 30, "BlobUnread"),
    stowed("HostOp", 31, "BlobStowed"),
    stowed("HostOp", 32, "BlobStow"),
    stowed("HostOp", 33, "BlobStowage"),
    stowed("HostOp", 34, "BlobReaders"),
];

const fn stowed(kind: &'static str, tag: u8, name: &'static str) -> Later {
    Later {
        kind,
        tag,
        name,
        version: Version::Stowed,
    }
}

pub fn began(kind: &str, tag: u8) -> u64 {
    began_in(LATER, kind, tag)
}

pub const fn began_named(kind: &str, name: &str) -> u64 {
    named_in(LATER, kind, name)
}

fn began_in(table: &[Later], kind: &str, tag: u8) -> u64 {
    table
        .iter()
        .find(|later| later.kind == kind && later.tag == tag)
        .map_or(FIRST, |later| later.version as u64)
}

const fn named_in(table: &[Later], kind: &str, name: &str) -> u64 {
    let mut index = 0;
    while index < table.len() {
        let later = &table[index];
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

impl Capability {
    pub fn began(self) -> u64 {
        match self {
            Capability::Other(_) => began(CAPABILITY, OTHER_TAG),
            named => began(CAPABILITY, named.byte()),
        }
    }
}

impl carrier::Read {
    /// The version the act this reads back began at: below it a network holds none, and whoever
    /// would send one hears so here.
    pub fn began(&self) -> u64 {
        match self {
            carrier::Read::Halo(carrier::halo::Read::Runs { .. }) => began_named(HALO, RUNS),
            carrier::Read::Valset(carrier::valset::Read::Runs { .. }) => began_named(VALSET, RUNS),
            _ => FIRST,
        }
    }
}

/// What a block of one version reads: every tag but those its table begins later.
#[derive(Clone, Copy)]
pub struct Reads<'t> {
    later: &'t [Later],
    version: u64,
}

impl Reads<'_> {
    fn decode<T: Asked>(self, bytes: &[u8]) -> Result<T, Refusal> {
        match T::unread_from(bytes, self) {
            Some(at) => Err(unknown(bytes[at])),
            None => crate::decode(bytes),
        }
    }

    fn unread(self, kind: &str, tag: u8) -> bool {
        began_in(self.later, kind, tag) > self.version
    }

    fn whole(self, root: &Root) -> bool {
        let mut unread = (self.later.iter()).filter(|later| later.version as u64 > self.version);
        !unread.any(|later| root.holds(later.kind))
    }
}

/// A type a block's frames and programs send the kernel.
pub trait Asked: BorshDeserialize {
    fn unread_from(bytes: &[u8], reads: Reads<'_>) -> Option<usize>;
}

pub fn decode_at<T: Asked>(bytes: &[u8], version: u64) -> Result<T, Refusal> {
    let reads = Reads {
        later: LATER,
        version,
    };
    reads.decode(bytes)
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

    fn holds(&self, kind: &str) -> bool {
        self.name == kind || self.schema.get_definition(kind).is_some()
    }

    fn unread_from(&self, bytes: &[u8], reads: Reads<'_>) -> Option<usize> {
        if reads.whole(self) {
            return None;
        }
        let mut walk = Walk {
            root: self,
            bytes,
            at: 0,
            reads,
        };
        match walk.over(self.schema.declaration()) {
            Ok(()) | Err(Stop::Ended) => None,
            Err(Stop::Unread(at)) => Some(at),
        }
    }
}

static HOST_OP: LazyLock<Root> = LazyLock::new(|| Root::of::<HostOp>("HostOp"));
static READS_OP: LazyLock<Root> = LazyLock::new(|| Root::of::<reads::Op>("reads::Op"));
static HALO_ACT: LazyLock<Root> = LazyLock::new(|| Root::of::<carrier::halo::Act>(HALO));
static VALSET_ACT: LazyLock<Root> = LazyLock::new(|| Root::of::<carrier::valset::Act>(VALSET));
static SESSIONS_ACT: LazyLock<Root> =
    LazyLock::new(|| Root::of::<carrier::sessions::Act>("sessions::Act"));
static PROGRAMS_ACT: LazyLock<Root> =
    LazyLock::new(|| Root::of::<carrier::programs::Act>("programs::Act"));

const ACT: &str = "carrier::Act";

fn act_root(tag: u8) -> Option<&'static Root> {
    match tag {
        0 => Some(&HALO_ACT),
        1 => Some(&VALSET_ACT),
        2 => Some(&SESSIONS_ACT),
        3 => Some(&PROGRAMS_ACT),
        _ => None,
    }
}

impl Asked for HostOp {
    fn unread_from(bytes: &[u8], reads: Reads<'_>) -> Option<usize> {
        HOST_OP.unread_from(bytes, reads)
    }
}

impl Asked for reads::Op {
    fn unread_from(bytes: &[u8], reads: Reads<'_>) -> Option<usize> {
        READS_OP.unread_from(bytes, reads)
    }
}

impl Asked for carrier::Act {
    fn unread_from(bytes: &[u8], reads: Reads<'_>) -> Option<usize> {
        let (&tag, act) = bytes.split_first()?;
        if reads.unread(ACT, tag) {
            return Some(0);
        }
        let inside = act_root(tag)?.unread_from(act, reads)?;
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
    reads: Reads<'w>,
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
                let kind = self.root.kind(declared);
                let unread =
                    u8::try_from(*discriminant).is_ok_and(|tag| self.reads.unread(kind, tag));
                if unread {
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
