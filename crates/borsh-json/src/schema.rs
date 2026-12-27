//! A program's schema as its section's bytes: where each type stands is read at once, and a type
//! itself where a value first reaches it. A program names a thousand types and a value is of a few.
use std::ops::Range;
use std::sync::OnceLock;

use abi::section::schema::Types;
use borsh::schema::{Declaration, Definition};

#[derive(Clone, Debug)]
pub struct Schema {
    section: Vec<u8>,
    declaration: Declaration,
    types: Vec<Type>,
}

#[derive(Clone, Debug)]
struct Type {
    name: Range<usize>,
    definition: Range<usize>,
    read: OnceLock<Option<Box<Definition>>>,
}

impl PartialEq for Schema {
    fn eq(&self, other: &Schema) -> bool {
        self.section == other.section
    }
}

impl Types for Schema {
    fn declaration(&self) -> &str {
        &self.declaration
    }

    fn get_definition(&self, declaration: &str) -> Option<&Definition> {
        let named = |of: &Type| self.section[of.name.clone()].cmp(declaration.as_bytes());
        let at = self.types.binary_search_by(named).ok()?;
        let of = &self.types[at];
        let read = || abi::decode(&self.section[of.definition.clone()]).ok();
        of.read.get_or_init(|| read().map(Box::new)).as_deref()
    }
}

impl Schema {
    /// None for bytes that are no `BorshSchemaContainer` as borsh writes one, its types by name.
    pub fn read(section: &[u8]) -> Option<Schema> {
        let mut walk = Walk {
            bytes: section,
            at: 0,
        };
        let root = walk.text()?;
        let declaration = std::str::from_utf8(&section[root]).ok()?.to_owned();
        let mut types = Vec::new();
        walk.each(|walk| {
            let name = walk.text()?;
            let from = walk.at;
            walk.definition()?;
            types.push(Type {
                name,
                definition: from..walk.at,
                read: OnceLock::new(),
            });
            Some(())
        })?;
        let named = |of: &Type| &section[of.name.clone()];
        let by_name = types.is_sorted_by(|one, next| named(one) < named(next));
        let whole = walk.at == section.len();
        (by_name & whole).then(|| Schema {
            section: section.to_vec(),
            declaration,
            types,
        })
    }
}

/// Passes over a schema as borsh lays it out, reading its counts and tags alone.
struct Walk<'b> {
    bytes: &'b [u8],
    at: usize,
}

impl Walk<'_> {
    fn past(&mut self, count: usize) -> Option<Range<usize>> {
        let passed = self.at..self.at.checked_add(count)?;
        self.bytes.get(passed.clone())?;
        self.at = passed.end;
        Some(passed)
    }

    fn tag(&mut self) -> Option<u8> {
        let tag = self.past(size_of::<u8>())?;
        self.bytes[tag].first().copied()
    }

    fn count(&mut self) -> Option<usize> {
        let count = self.past(size_of::<u32>())?;
        let le = self.bytes[count].try_into().ok()?;
        usize::try_from(u32::from_le_bytes(le)).ok()
    }

    fn text(&mut self) -> Option<Range<usize>> {
        let count = self.count()?;
        self.past(count)
    }

    fn each(&mut self, mut one: impl FnMut(&mut Self) -> Option<()>) -> Option<()> {
        for _ in 0..self.count()? {
            one(self)?;
        }
        Some(())
    }

    fn texts(&mut self) -> Option<()> {
        self.each(|walk| walk.text().map(drop))
    }

    fn definition(&mut self) -> Option<()> {
        match self.tag()? {
            // Primitive: its size
            0 => self.past(size_of::<u8>()).map(drop),
            // Sequence: its length's width and range, then its elements
            1 => {
                self.past(size_of::<(u8, [u8; 16])>())?;
                self.text().map(drop)
            }
            // Tuple: its elements
            2 => self.texts(),
            // Enum: its tag's width, then each variant's tag, name and type
            3 => {
                self.past(size_of::<u8>())?;
                self.each(|walk| {
                    walk.past(size_of::<i64>())?;
                    walk.text()?;
                    walk.text().map(drop)
                })
            }
            // Struct: its fields
            4 => match self.tag()? {
                0 => self.each(|walk| {
                    walk.text()?;
                    walk.text().map(drop)
                }),
                1 => self.texts(),
                2 => Some(()),
                _ => None,
            },
            _ => None,
        }
    }
}
