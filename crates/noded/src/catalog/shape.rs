//! What an app speaks to a pack's program before it founds a network with it: the definitions its
//! op, its query and its reply reach, cut out of the code's `ducktape.schema` section.
use std::collections::BTreeMap;

use borsh::BorshDeserialize;
use borsh::schema::{BorshSchemaContainer, Declaration, Definition, Fields};
use programs_sdk::schema::{SECTION, roots};

use crate::wire::Shape;

pub fn shape_of(id: &str, code: &[u8]) -> Option<Shape> {
    let schema = schema_in(code)?;
    let roots = roots(&schema)?;
    let op = borsh::to_vec(&reached(&schema, roots.op)).ok()?;
    let query = borsh::to_vec(&reached(&schema, roots.query)).ok()?;
    let reply = borsh::to_vec(&reached(&schema, roots.reply)).ok()?;
    Some(Shape {
        id: id.to_owned(),
        op,
        query,
        reply,
    })
}

fn schema_in(code: &[u8]) -> Option<BorshSchemaContainer> {
    let payloads = wasmparser::Parser::new(0).parse_all(code);
    let section = payloads
        .filter_map(Result::ok)
        .find_map(|payload| match payload {
            wasmparser::Payload::CustomSection(section) if section.name() == SECTION => {
                Some(section.data().to_vec())
            }
            _ => None,
        })?;
    BorshSchemaContainer::try_from_slice(&section).ok()
}

fn reached(schema: &BorshSchemaContainer, root: &str) -> BorshSchemaContainer {
    let mut definitions = BTreeMap::new();
    let mut next = vec![root.to_owned()];
    while let Some(declaration) = next.pop() {
        if definitions.contains_key(&declaration) {
            continue;
        }
        let Some(definition) = schema.get_definition(&declaration) else {
            continue;
        };
        next.extend(declared_by(definition));
        definitions.insert(declaration, definition.clone());
    }
    BorshSchemaContainer::new(root.to_owned(), definitions)
}

fn declared_by(definition: &Definition) -> Vec<Declaration> {
    match definition {
        Definition::Primitive(_) => Vec::new(),
        Definition::Sequence { elements, .. } => vec![elements.clone()],
        Definition::Tuple { elements } => elements.clone(),
        Definition::Enum { variants, .. } => variants
            .iter()
            .map(|(_, _, declaration)| declaration.clone())
            .collect(),
        Definition::Struct {
            fields: Fields::NamedFields(named),
        } => named
            .iter()
            .map(|(_, declaration)| declaration.clone())
            .collect(),
        Definition::Struct {
            fields: Fields::UnnamedFields(unnamed),
        } => unnamed.clone(),
        Definition::Struct {
            fields: Fields::Empty,
        } => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use borsh::schema::BorshSchemaContainer;
    use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};
    use programs_sdk::schema::{Interface, SECTION};

    #[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
    enum Op {
        Place { lane: String, at: Vec<u16> },
    }

    #[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
    enum Query {
        Lanes,
        Lane { id: u16 },
    }

    #[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
    struct Listed {
        name: String,
        held: Option<u64>,
    }

    fn leb(mut value: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        loop {
            let low = (value & 0x7f) as u8;
            value >>= 7;
            match value {
                0 => {
                    bytes.push(low);
                    return bytes;
                }
                _ => bytes.push(low | 0x80),
            }
        }
    }

    fn code_carrying(name: &str, section: &[u8]) -> Vec<u8> {
        let mut body = leb(name.len());
        body.extend(name.as_bytes());
        body.extend(section);
        let mut code = b"\0asm\x01\0\0\0".to_vec();
        code.push(0);
        code.extend(leb(body.len()));
        code.extend(body);
        code
    }

    #[test]
    fn a_programs_shape_is_its_op_its_query_and_its_reply_each_cut_to_what_it_reaches() {
        let interface = BorshSchemaContainer::for_type::<Interface<Op, Query, Listed, ()>>();
        let code = code_carrying(SECTION, &borsh::to_vec(&interface).unwrap());
        let shape = super::shape_of("halo", &code).expect("a shape");
        assert_eq!(shape.id, "halo");
        let op = BorshSchemaContainer::for_type::<Op>();
        let query = BorshSchemaContainer::for_type::<Query>();
        assert_eq!(shape.op, borsh::to_vec(&op).unwrap());
        let reply = BorshSchemaContainer::for_type::<Listed>();
        assert_eq!(shape.query, borsh::to_vec(&query).unwrap());
        assert_eq!(shape.reply, borsh::to_vec(&reply).unwrap());
        let read = BorshSchemaContainer::try_from_slice(&shape.query).unwrap();
        assert!(
            read.get_definition("Listed").is_none(),
            "the query holds none of the reply"
        );
    }

    #[test]
    fn code_without_its_interface_section_has_no_shape() {
        let other = code_carrying("name", b"x");
        assert!(super::shape_of("halo", &other).is_none());
        assert!(super::shape_of("halo", b"not wasm").is_none());
    }
}
