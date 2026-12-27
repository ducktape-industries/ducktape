//! Values of any program as JSON, by the borsh schema its code carries: JSON to borsh bytes, borsh
//! bytes to JSON, each type's shape as JSON a model follows, and a code's whole [`Interface`].
//! An agent's `network_*` tools say it in `discover`'s words.
mod decode;
pub mod discover;
mod encode;
mod example;
mod interface;
mod path;
mod schema;
mod shape;
mod spoken;
#[cfg(test)]
mod tests;
pub mod tools;

use std::fmt;
use std::ops::RangeInclusive;

use abi::open;
use abi::section::schema::Types;
use borsh::schema::{Declaration, Definition, Fields};

use crate::discover::Side;

pub use abi::section::schema::SECTION;
pub use decode::decode;
pub use encode::{encode, fits};
pub use example::{example, examples, variant_example};
pub use interface::{Interface, Unreadable, unread};
pub use path::declared_at;
pub use schema::Schema;
pub use shape::{shape, variant_shape};
pub use spoken::{spoken, unquoted};

/// How many values may hold one another, in a type's shape as in its data: twice the 128 levels
/// serde_json reads, since an option or a one-field struct is a level the JSON does not show.
pub const MAX_DEPTH: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    Mismatch {
        at: String,
        expected: String,
        given: Option<String>,
    },
    UnknownVariant {
        at: String,
        variant: String,
        known: Vec<String>,
    },
    OtherSide {
        at: String,
        variant: String,
        is: Side,
    },
    UnknownField {
        at: String,
        field: String,
        known: Vec<String>,
    },
    MissingField {
        at: String,
        field: String,
    },
    OutOfRange {
        at: String,
        declaration: String,
    },
    Length {
        at: String,
        length: u64,
    },
    Truncated {
        at: String,
    },
    Trailing {
        left: usize,
    },
    Tag {
        at: String,
        tag: u64,
    },
    NotUtf8 {
        at: String,
    },
    NotANumber {
        at: String,
    },
    Deep {
        at: String,
    },
    Undefined {
        declaration: String,
    },
    Unsupported {
        declaration: String,
    },
    Several(Vec<Fault>),
}

impl Fault {
    // What a value's parts refused, together: nothing, one fault, or each of several in order.
    fn all(faults: Vec<Fault>) -> Result<(), Fault> {
        let mut flat = Vec::new();
        for fault in faults {
            match fault {
                Fault::Several(inner) => flat.extend(inner),
                fault => flat.push(fault),
            }
        }
        match flat.len() {
            0 => Ok(()),
            1 => Err(flat.remove(0)),
            _ => Err(Fault::Several(flat)),
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::Mismatch {
                at,
                expected,
                given: None,
            } => write!(f, "at {at}: expected {expected}"),
            Fault::Mismatch {
                at,
                expected,
                given: Some(given),
            } => write!(f, "at {at}: expected {expected}, got {given}"),
            Fault::UnknownVariant { at, variant, known } => write!(
                f,
                "at {at}: there is no variant named {variant}; the variants are {}",
                known.join(", ")
            ),
            Fault::OtherSide { at, variant, is } => {
                write!(f, "at {at}: {}", is.not_the_other(variant))
            }
            Fault::UnknownField { at, field, known } => write!(
                f,
                "at {at}: there is no field {field}; the fields are {}",
                known.join(", ")
            ),
            Fault::MissingField { at, field } => write!(f, "at {at}: field {field} is missing"),
            Fault::OutOfRange { at, declaration } => {
                write!(f, "at {at}: the number does not fit {declaration}")
            }
            Fault::Length { at, length } => {
                write!(
                    f,
                    "at {at}: a length of {length} is not one this type allows"
                )
            }
            Fault::Truncated { at } => write!(f, "at {at}: the bytes end early"),
            Fault::Trailing { left } => write!(f, "{left} bytes are left after the value"),
            Fault::Tag { at, tag } => write!(f, "at {at}: no variant has tag {tag}"),
            Fault::NotUtf8 { at } => write!(f, "at {at}: the string is not UTF-8"),
            Fault::NotANumber { at } => write!(f, "at {at}: the float is not a number"),
            Fault::Deep { at } => {
                write!(
                    f,
                    "at {at}: values hold one another more than {MAX_DEPTH} deep"
                )
            }
            Fault::Undefined { declaration } => {
                write!(f, "the schema does not define {declaration}")
            }
            Fault::Unsupported { declaration } => {
                write!(f, "the schema's {declaration} has no JSON form")
            }
            Fault::Several(faults) => {
                let each: Vec<String> = faults.iter().map(Fault::to_string).collect();
                write!(f, "{} problems: {}", faults.len(), each.join("; "))
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Step<'a> {
    Root(&'a str),
    Field(&'a str),
    Index(usize),
}

#[derive(Clone, Copy)]
struct At<'a> {
    up: Option<&'a At<'a>>,
    step: Step<'a>,
    depth: usize,
}

impl<'a> At<'a> {
    fn root(name: &'a str) -> At<'a> {
        At {
            up: None,
            step: Step::Root(name),
            depth: 0,
        }
    }

    fn field(&'a self, name: &'a str) -> At<'a> {
        At {
            up: Some(self),
            step: Step::Field(name),
            depth: self.depth,
        }
    }

    fn index(&'a self, index: usize) -> At<'a> {
        At {
            up: Some(self),
            step: Step::Index(index),
            depth: self.depth,
        }
    }

    fn deeper(&self) -> Result<At<'a>, Fault> {
        let depth = self.depth + 1;
        if depth > MAX_DEPTH {
            return Err(Fault::Deep { at: self.render() });
        }
        Ok(At { depth, ..*self })
    }

    fn render(&self) -> String {
        let here = match self.step {
            Step::Root(name) => name.to_owned(),
            Step::Field(name) => format!(".{name}"),
            Step::Index(index) => format!("[{index}]"),
        };
        match self.up {
            Some(up) => up.render() + &here,
            None => here,
        }
    }

    fn mismatch(&self, expected: impl Into<String>) -> Fault {
        Fault::Mismatch {
            at: self.render(),
            expected: expected.into(),
            given: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Length<'a> {
    Prefixed {
        width: u8,
        range: &'a RangeInclusive<u64>,
    },
    Fixed(u64),
}

impl Length<'_> {
    fn allows(&self, length: u64) -> bool {
        match self {
            Length::Prefixed { width, range } => {
                let fits_width = *width >= 8 || length < 1u64 << (u32::from(*width) * 8);
                fits_width && range.contains(&length)
            }
            Length::Fixed(fixed) => length == *fixed,
        }
    }
}

type Variants = [(i64, String, Declaration)];

#[derive(Clone, Copy, Debug)]
enum Kind<'a> {
    Unit,
    Bool,
    Int {
        bytes: u8,
        signed: bool,
    },
    Float {
        bytes: u8,
    },
    Text(Length<'a>),
    Bytes(Length<'a>),
    Option(&'a str),
    Seq {
        length: Length<'a>,
        elements: &'a str,
    },
    Tuple(&'a [Declaration]),
    Struct(&'a Fields),
    Enum {
        tag_width: u8,
        variants: &'a Variants,
    },
    Open(&'a str),
    Later(&'a str),
}

// The least width no length and no tag has: borsh writes neither in more than a u64's bytes.
const WIDER: u8 = 9;

const VALUE: &str = "$value";
const LATER: &str = "$later";
const UNREAD: &str = "$unread";

fn nullable(schema: &dyn Types, declaration: &str) -> Result<bool, Fault> {
    let mut held = declaration;
    loop {
        match kind(schema, held)? {
            Kind::Unit | Kind::Option(_) => return Ok(true),
            Kind::Open(inner) | Kind::Later(inner) => held = inner,
            _ => return Ok(false),
        }
    }
}

fn kind<'a>(schema: &'a dyn Types, declaration: &'a str) -> Result<Kind<'a>, Fault> {
    if let Some(held) = open::held(declaration) {
        return Ok(Kind::Open(held));
    }
    if let Some(added) = open::later(declaration) {
        return Ok(Kind::Later(added));
    }
    let definition = schema
        .get_definition(declaration)
        .ok_or_else(|| Fault::Undefined {
            declaration: declaration.to_owned(),
        })?;
    match definition {
        Definition::Primitive(size) => primitive(declaration, *size),
        Definition::Sequence {
            length_width,
            length_range,
            elements,
        } => sequence(schema, declaration, *length_width, length_range, elements),
        Definition::Tuple { elements } => Ok(Kind::Tuple(elements)),
        Definition::Enum {
            tag_width: WIDER.., ..
        } => Err(Fault::Unsupported {
            declaration: declaration.to_owned(),
        }),
        Definition::Enum {
            tag_width,
            variants,
        } => Ok(enumeration(*tag_width, variants)),
        Definition::Struct { fields } => Ok(Kind::Struct(fields)),
    }
}

fn primitive(declaration: &str, size: u8) -> Result<Kind<'static>, Fault> {
    let kind = match declaration {
        "()" => Kind::Unit,
        "bool" => Kind::Bool,
        "u8" | "u16" | "u32" | "u64" | "u128" => Kind::Int {
            bytes: size,
            signed: false,
        },
        "i8" | "i16" | "i32" | "i64" | "i128" => Kind::Int {
            bytes: size,
            signed: true,
        },
        "f32" | "f64" => Kind::Float { bytes: size },
        _ => {
            return Err(Fault::Unsupported {
                declaration: declaration.to_owned(),
            });
        }
    };
    let sized = match kind {
        Kind::Unit => size == 0,
        Kind::Bool => size == 1,
        Kind::Int { bytes, .. } => matches!(bytes, 1 | 2 | 4 | 8 | 16),
        Kind::Float { bytes } => matches!(bytes, 4 | 8),
        _ => false,
    };
    if !sized {
        return Err(Fault::Unsupported {
            declaration: declaration.to_owned(),
        });
    }
    Ok(kind)
}

fn sequence<'a>(
    schema: &'a dyn Types,
    declaration: &'a str,
    width: u8,
    range: &'a RangeInclusive<u64>,
    elements: &'a str,
) -> Result<Kind<'a>, Fault> {
    let fixed = width == 0 && range.start() == range.end();
    let length = match (width, fixed) {
        (0, true) => Length::Fixed(*range.start()),
        (0, false) | (WIDER.., _) => {
            return Err(Fault::Unsupported {
                declaration: declaration.to_owned(),
            });
        }
        (width, _) => Length::Prefixed { width, range },
    };
    let of_bytes = elements == "u8"
        && matches!(
            schema.get_definition(elements),
            Some(Definition::Primitive(1))
        );
    let text = declaration == "String" && of_bytes;
    let kind = match (text, of_bytes) {
        (true, _) => Kind::Text(length),
        (false, true) => Kind::Bytes(length),
        (false, false) => Kind::Seq { length, elements },
    };
    Ok(kind)
}

fn enumeration(tag_width: u8, variants: &Variants) -> Kind<'_> {
    let option = match variants {
        [(0, none, unit), (1, some, inner)] if none == "None" && unit == "()" && some == "Some" => {
            Some(inner)
        }
        _ => None,
    };
    match (tag_width, option) {
        (1, Some(inner)) => Kind::Option(inner),
        _ => Kind::Enum {
            tag_width,
            variants,
        },
    }
}

fn payload<'a>(schema: &'a dyn Types, variant: &'a str) -> Option<&'a Fields> {
    match schema.get_definition(variant) {
        Some(Definition::Struct { fields }) => Some(fields),
        _ => None,
    }
}

fn unit_variant(fields: Option<&Fields>) -> bool {
    matches!(fields, Some(Fields::Empty))
}

// The variant of enum `declaration` whose tag `bytes` start with.
pub fn variant(schema: &dyn Types, declaration: &str, bytes: &[u8]) -> Option<String> {
    let Ok(Kind::Enum {
        tag_width,
        variants,
    }) = kind(schema, declaration)
    else {
        return None;
    };
    let width = usize::from(tag_width);
    let mut le = [0u8; 8];
    le.get_mut(..width)?.copy_from_slice(bytes.get(..width)?);
    let tag = i64::from_le_bytes(le);
    variants
        .iter()
        .find(|(discriminant, _, _)| *discriminant == tag)
        .map(|(_, name, _)| name.clone())
}

// The variants of enum `declaration`, in the schema's order; none for a type that is no enum.
pub fn variants(schema: &dyn Types, declaration: &str) -> Vec<String> {
    match kind(schema, declaration) {
        Ok(Kind::Enum { variants, .. }) => {
            variants.iter().map(|(_, name, _)| name.clone()).collect()
        }
        _ => Vec::new(),
    }
}

pub fn spelled(variant: &str) -> String {
    let letters: Vec<char> = variant.chars().collect();
    let mut written = String::new();
    for (at, letter) in letters.iter().enumerate() {
        let before = at
            .checked_sub(1)
            .and_then(|before| letters.get(before).copied());
        if starts_word(before, *letter, letters.get(at + 1).copied()) {
            written.push('_');
        }
        written.push(letter.to_ascii_lowercase());
    }
    written
}

fn starts_word(before: Option<char>, letter: char, after: Option<char>) -> bool {
    let upper = letter.is_ascii_uppercase();
    let lower_after = after.is_some_and(|after| after.is_ascii_lowercase());
    match before {
        Some(before) if before.is_ascii_lowercase() => upper,
        Some(before) if before.is_ascii_digit() => upper,
        Some(before) if before.is_ascii_uppercase() => upper & lower_after,
        _ => false,
    }
}

fn named<'v>(variants: &'v Variants, given: &str) -> Option<&'v (i64, String, Declaration)> {
    variants.iter().find(|(_, name, _)| spelled(name) == given)
}

fn spelled_all(variants: &Variants) -> Vec<String> {
    variants.iter().map(|(_, name, _)| spelled(name)).collect()
}

pub fn variant_named(schema: &dyn Types, declaration: &str, given: &str) -> Option<String> {
    match kind(schema, declaration) {
        Ok(Kind::Enum { variants, .. }) => named(variants, given).map(|(_, name, _)| name.clone()),
        _ => None,
    }
}
