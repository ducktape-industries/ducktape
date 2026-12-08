//! A fixture program's interface as the bytes of one borsh schema, under the named fields programs'
//! SDK reads: its op, query and reply, and what each op returns. fixture-wasm packs it as [`SECTION`].
use std::collections::BTreeMap;
use std::io;

use borsh::BorshSchema;
use borsh::schema::{BorshSchemaContainer, Declaration, Definition, Fields, add_definition};

pub const SECTION: &str = "ducktape.schema";

type Declared = fn(&mut BTreeMap<Declaration, Definition>) -> Declaration;

pub struct Return {
    op: &'static str,
    of: Declared,
}

pub const fn returns<T: BorshSchema>(op: &'static str) -> Return {
    Return {
        op,
        of: declared::<T>,
    }
}

pub fn interface<O, Q, R>(returning: &[Return]) -> io::Result<Vec<u8>>
where
    O: BorshSchema,
    Q: BorshSchema,
    R: BorshSchema,
{
    let mut definitions = BTreeMap::new();
    let op = declared::<O>(&mut definitions);
    let query = declared::<Q>(&mut definitions);
    let reply = declared::<R>(&mut definitions);
    let returned = returning
        .iter()
        .map(|Return { op, of }| ((*op).to_owned(), of(&mut definitions)))
        .collect();
    let returns = format!("Returns<{op}>");
    add_definition(returns.clone(), named(returned), &mut definitions);
    let interface = format!("Interface<{op}>");
    let roots = vec![
        ("op".to_owned(), op),
        ("query".to_owned(), query),
        ("reply".to_owned(), reply),
        ("returns".to_owned(), returns),
    ];
    add_definition(interface.clone(), named(roots), &mut definitions);
    borsh::to_vec(&BorshSchemaContainer::new(interface, definitions))
}

fn declared<T: BorshSchema>(definitions: &mut BTreeMap<Declaration, Definition>) -> Declaration {
    T::add_definitions_recursively(definitions);
    T::declaration()
}

fn named(fields: Vec<(String, Declaration)>) -> Definition {
    Definition::Struct {
        fields: Fields::NamedFields(fields),
    }
}
