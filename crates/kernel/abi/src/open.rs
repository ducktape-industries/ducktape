//! The form a value takes where its reader can't be updated together with its writer: another
//! network, an installed app or node, or a program that carries it unread. `docs/growing-shapes.md`
//! has the rule each contract follows.
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::marker::PhantomData;

#[doc(hidden)]
pub use borsh;
use borsh::schema::{Declaration, Definition, Fields, add_definition};
use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};

pub const OTHER_TAG: u8 = u8::MAX;
pub const OTHER: &str = "Other";

/// A `T` in a frame of its own: a `u32` length, then its borsh. It keeps the bytes it came in, so
/// whoever carries, compares or proves it does so whole, and only a reader that asks reads it.
pub struct Open<T> {
    bytes: Vec<u8>,
    holds: PhantomData<fn() -> T>,
}

impl<T> Open<T> {
    pub fn carried(bytes: Vec<u8>) -> Open<T> {
        Open {
            bytes,
            holds: PhantomData,
        }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

impl<T: BorshSerialize> Open<T> {
    pub fn of(value: &T) -> Open<T> {
        Open::carried(crate::encode(value))
    }
}

impl<T: BorshSerialize + Default> Default for Open<T> {
    fn default() -> Open<T> {
        Open::of(&T::default())
    }
}

impl<T: BorshDeserialize> Open<T> {
    pub fn read(&self) -> Option<T> {
        read(&self.bytes)
    }
}

pub fn read<T: BorshDeserialize>(bytes: &[u8]) -> Option<T> {
    T::deserialize(&mut &bytes[..]).ok()
}

impl<T> Clone for Open<T> {
    fn clone(&self) -> Open<T> {
        Open::carried(self.bytes.clone())
    }
}

impl<T> PartialEq for Open<T> {
    fn eq(&self, other: &Open<T>) -> bool {
        self.bytes == other.bytes
    }
}

impl<T> Eq for Open<T> {}

impl<T: BorshDeserialize + std::fmt::Debug> std::fmt::Debug for Open<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.read() {
            Some(value) => value.fmt(f),
            None => write!(f, "Unknown({} bytes)", self.bytes.len()),
        }
    }
}

impl<T: BorshSerialize> From<T> for Open<T> {
    fn from(value: T) -> Open<T> {
        Open::of(&value)
    }
}

impl<T> BorshSerialize for Open<T> {
    fn serialize<W: Write>(&self, writer: &mut W) -> std::io::Result<()> {
        self.bytes.serialize(writer)
    }
}

impl<T> BorshDeserialize for Open<T> {
    fn deserialize_reader<R: Read>(reader: &mut R) -> std::io::Result<Open<T>> {
        Vec::<u8>::deserialize_reader(reader).map(Open::carried)
    }
}

impl<T: BorshSchema> BorshSchema for Open<T> {
    fn add_definitions_recursively(definitions: &mut BTreeMap<Declaration, Definition>) {
        T::add_definitions_recursively(definitions);
        u8::add_definitions_recursively(definitions);
        let frame = Definition::Sequence {
            length_width: Definition::DEFAULT_LENGTH_WIDTH,
            length_range: Definition::DEFAULT_LENGTH_RANGE,
            elements: u8::declaration(),
        };
        add_definition(Self::declaration(), frame, definitions);
    }

    fn declaration() -> Declaration {
        format!("Open<{}>", T::declaration())
    }
}

pub fn held(declaration: &str) -> Option<&str> {
    declaration.strip_prefix("Open<")?.strip_suffix('>')
}

pub fn later(declaration: &str) -> Option<&str> {
    declaration.strip_prefix("Later<")?.strip_suffix('>')
}

pub fn other(tag: i64, name: &str) -> bool {
    match name {
        OTHER => tag == i64::from(OTHER_TAG),
        _ => false,
    }
}

/// A field added to the end of a shape that is already read: its default from a writer that
/// doesn't send it yet. It stands only last in an [`Open`], or in a row its program keeps for itself
/// alone, after every field that came before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Later<T>(pub T);

impl<T: BorshSerialize> BorshSerialize for Later<T> {
    fn serialize<W: Write>(&self, writer: &mut W) -> std::io::Result<()> {
        self.0.serialize(writer)
    }
}

impl<T: BorshDeserialize + Default> BorshDeserialize for Later<T> {
    fn deserialize_reader<R: Read>(reader: &mut R) -> std::io::Result<Later<T>> {
        let mut first = [0; 1];
        let sent = reader.read(&mut first)? == 1;
        if !sent {
            return Ok(Later(T::default()));
        }
        let mut whole = first.as_slice().chain(reader);
        T::deserialize_reader(&mut whole).map(Later)
    }
}

impl<T: BorshSchema> BorshSchema for Later<T> {
    fn add_definitions_recursively(definitions: &mut BTreeMap<Declaration, Definition>) {
        T::add_definitions_recursively(definitions);
        let alone = Definition::Tuple {
            elements: vec![T::declaration()],
        };
        add_definition(Self::declaration(), alone, definitions);
    }

    fn declaration() -> Declaration {
        format!("Later<{}>", T::declaration())
    }
}

pub fn add_words(
    declaration: Declaration,
    words: &[(u8, &str)],
    definitions: &mut BTreeMap<Declaration, Definition>,
) {
    let named = words.iter().copied().chain([(OTHER_TAG, OTHER)]);
    let variants: Vec<(i64, String, Declaration)> = named
        .map(|(byte, name)| {
            (
                i64::from(byte),
                name.to_owned(),
                format!("{declaration}__{name}"),
            )
        })
        .collect();
    for (_, _, unit) in &variants {
        let empty = Definition::Struct {
            fields: Fields::Empty,
        };
        add_definition(unit.clone(), empty, definitions);
    }
    let words = Definition::Enum {
        tag_width: 1,
        variants,
    };
    add_definition(declaration, words, definitions);
}

/// An enum of one byte that may gain names: a byte this build has no name for is read, carried and
/// written back as `Other`.
#[macro_export]
macro_rules! words {
    ($(#[$meta:meta])* $vis:vis enum $word:ident {
        $($(#[$doc:meta])* $name:ident = $byte:literal),+ $(,)?
    }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        $vis enum $word {
            $($(#[$doc])* $name,)+
            /// One a later build named, by its byte.
            Other(u8),
        }

        impl $word {
            pub fn byte(self) -> u8 {
                match self {
                    $($word::$name => $byte,)+
                    $word::Other(byte) => byte,
                }
            }

            pub fn of_byte(byte: u8) -> $word {
                match byte {
                    $($byte => $word::$name,)+
                    byte => $word::Other(byte),
                }
            }
        }

        impl $crate::open::borsh::BorshSerialize for $word {
            fn serialize<W: std::io::Write>(&self, writer: &mut W) -> std::io::Result<()> {
                writer.write_all(&[self.byte()])
            }
        }

        impl $crate::open::borsh::BorshDeserialize for $word {
            fn deserialize_reader<R: std::io::Read>(reader: &mut R) -> std::io::Result<$word> {
                let byte = <u8 as $crate::open::borsh::BorshDeserialize>::deserialize_reader(reader)?;
                Ok($word::of_byte(byte))
            }
        }

        impl $crate::open::borsh::BorshSchema for $word {
            fn add_definitions_recursively(
                definitions: &mut std::collections::BTreeMap<
                    $crate::open::borsh::schema::Declaration,
                    $crate::open::borsh::schema::Definition,
                >,
            ) {
                let words = [$(($byte, stringify!($name))),+];
                $crate::open::add_words(stringify!($word).to_owned(), &words, definitions);
            }

            fn declaration() -> $crate::open::borsh::schema::Declaration {
                stringify!($word).to_owned()
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use borsh::schema::BorshSchemaContainer;

    use super::*;

    #[derive(Debug, PartialEq, BorshSerialize, BorshDeserialize, BorshSchema)]
    enum Kind {
        Plain,
        Named { name: String },
    }

    #[derive(Debug, PartialEq, BorshSerialize, BorshDeserialize)]
    enum LaterKind {
        Plain,
        Named { name: String, note: Later<u64> },
        Drawn(Vec<u8>),
    }

    #[test]
    fn a_reader_passes_over_a_later_field_and_carries_a_later_kind_whole() {
        let named = LaterKind::Named {
            name: "a".into(),
            note: Later(7),
        };
        let list = vec![
            Open::of(&LaterKind::Plain),
            Open::of(&named),
            Open::of(&LaterKind::Drawn(vec![9])),
        ];
        let sent = crate::encode(&list);
        let read: Vec<Open<Kind>> = crate::decode(&sent).unwrap();
        let kinds: Vec<Option<Kind>> = read.iter().map(Open::read).collect();
        assert_eq!(
            kinds,
            [
                Some(Kind::Plain),
                Some(Kind::Named { name: "a".into() }),
                None
            ]
        );
        assert_eq!(crate::encode(&read), sent);
    }

    #[test]
    fn a_later_reader_reads_an_earlier_writers_value_with_the_fields_default() {
        let sent = Open::of(&Kind::Named { name: "a".into() });
        let read = Open::<LaterKind>::carried(sent.into_bytes()).read();
        let named = LaterKind::Named {
            name: "a".into(),
            note: Later(0),
        };
        assert_eq!(read, Some(named));
    }

    #[test]
    fn a_later_field_cut_short_is_not_its_default() {
        let mut cut = crate::encode(&LaterKind::Named {
            name: "a".into(),
            note: Later(7),
        });
        cut.pop();
        assert_eq!(read::<LaterKind>(&cut), None);
    }

    #[test]
    fn a_schema_names_what_an_open_value_holds() {
        let schema = BorshSchemaContainer::for_type::<Vec<Open<Kind>>>();
        let open = Open::<Kind>::declaration();
        assert_eq!(held(&open), Some("Kind"));
        assert!(schema.get_definition("Kind").is_some());
        assert!(matches!(
            schema.get_definition(&open),
            Some(Definition::Sequence { .. })
        ));
    }

    crate::words! {
        enum Why {
            Left = 0,
            Cut = 2,
        }
    }

    #[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
    enum Derived {
        Left,
        Cut,
    }

    #[test]
    fn a_word_a_later_build_named_is_kept_by_its_byte() {
        let sent = crate::encode(&[Why::Left, Why::Cut, Why::of_byte(9)]);
        assert_eq!(sent, [0, 2, 9]);
        let read: [Why; 3] = crate::decode(&sent).unwrap();
        assert_eq!(read, [Why::Left, Why::Cut, Why::Other(9)]);
    }

    #[test]
    fn words_are_declared_as_the_enum_they_stand_for_and_other_at_its_reserved_tag() {
        let variants = |schema: BorshSchemaContainer, name: &str| match schema.get_definition(name)
        {
            Some(Definition::Enum { variants, .. }) => variants.clone(),
            other => panic!("{name} is declared as {other:?}"),
        };
        let words = variants(BorshSchemaContainer::for_type::<Why>(), "Why");
        let derived = variants(BorshSchemaContainer::for_type::<Derived>(), "Derived");
        let left = |of: &str| (0, "Left".to_owned(), format!("{of}__Left"));
        assert_eq!(derived[0], left("Derived"));
        assert_eq!(words[0], left("Why"));
        let other = (
            i64::from(OTHER_TAG),
            OTHER.to_owned(),
            "Why__Other".to_owned(),
        );
        assert_eq!(words.last(), Some(&other));
        let marks = |variants: &[(i64, String, Declaration)]| {
            variants
                .iter()
                .filter(|(tag, name, _)| super::other(*tag, name))
                .count()
        };
        assert_eq!((marks(&words), marks(&derived)), (1, 0));
    }
}
