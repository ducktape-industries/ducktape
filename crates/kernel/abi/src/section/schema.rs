//! The interface a program's code carries: its op, query and reply, what each op returns and the
//! tables it keeps, one borsh schema under named fields ([`Roots`]) in the [`SECTION`]
//! custom section; and in [`CALLS_SECTION`] each program the code calls, with the schema it was built against.
use std::collections::BTreeMap;

use borsh::BorshSchema;
use borsh::schema::{BorshSchemaContainer, Declaration, Definition, Fields, add_definition};

pub const SECTION: &str = "ducktape.schema";
pub const CALLS_SECTION: &str = "ducktape.calls";

pub type Calls = Vec<(Callee, Vec<u8>)>;

#[derive(Clone, Debug, PartialEq, Eq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum Callee {
    Program(String),
    Role(String),
}

#[derive(Clone, Copy, Debug)]
pub struct Return {
    pub op: &'static str,
    pub of: fn(&mut BTreeMap<Declaration, Definition>) -> Declaration,
}

pub const fn returns<T: BorshSchema>(op: &'static str) -> Return {
    Return {
        op,
        of: declared::<T>,
    }
}

fn declared<T: BorshSchema>(definitions: &mut BTreeMap<Declaration, Definition>) -> Declaration {
    T::add_definitions_recursively(definitions);
    T::declaration()
}

#[derive(Clone, Copy)]
pub struct Table {
    pub name: &'static str,
    pub of: fn(&mut BTreeMap<Declaration, Definition>) -> Declaration,
}

pub const fn table<T: BorshSchema>(name: &'static str) -> Table {
    Table {
        name,
        of: declared::<T>,
    }
}

#[derive(BorshSchema)]
pub struct ReadsALongerRow<T>(pub T);

pub const fn longer_table<T: BorshSchema>(name: &'static str) -> Table {
    Table {
        name,
        of: declared::<ReadsALongerRow<T>>,
    }
}

// What an op returns whose output is an HTTP response. Its declaration is no Rust name, so a type a
// program defines never reads as one.
pub struct HttpResponse;

pub const HTTP_RESPONSE: &str = "ducktape.http.response";

impl BorshSchema for HttpResponse {
    fn declaration() -> Declaration {
        HTTP_RESPONSE.to_owned()
    }

    fn add_definitions_recursively(definitions: &mut BTreeMap<Declaration, Definition>) {
        let fields = vec![
            ("status".to_owned(), declared::<u16>(definitions)),
            (
                "headers".to_owned(),
                declared::<Vec<(String, String)>>(definitions),
            ),
            ("body".to_owned(), declared::<Vec<u8>>(definitions)),
        ];
        add_definition(Self::declaration(), named(fields), definitions);
    }
}

pub fn interface<O, Q, R>(
    program: &str,
    returning: &[Return],
    tables: &[Table],
) -> BorshSchemaContainer
where
    O: BorshSchema,
    Q: BorshSchema,
    R: BorshSchema,
{
    let mut definitions = BTreeMap::new();
    let op = declared::<O>(&mut definitions);
    let query = declared::<Q>(&mut definitions);
    let reply = declared::<R>(&mut definitions);
    let variants = variants(&definitions, &op);
    let mut returned: Vec<(String, Declaration)> = Vec::new();
    for Return { op, of } in returning {
        let named = variants.iter().any(|variant| variant == op);
        assert!(
            named,
            "{program} says what its op {op} returns, and its Op has no variant {op}"
        );
        let again = returned.iter().any(|(field, _)| field == op);
        assert!(!again, "{program} says what its op {op} returns twice");
        returned.push(((*op).to_owned(), of(&mut definitions)));
    }
    let returns = format!("Returns<{op}>");
    add_definition(returns.clone(), named(returned), &mut definitions);
    let mut root = "Interface";
    let mut fields = vec![
        ("op", op),
        ("query", query),
        ("reply", reply),
        ("returns", returns),
    ];
    if !tables.is_empty() {
        let mut rows: Vec<(String, Declaration)> = Vec::new();
        for Table { name, of } in tables {
            let again = rows.iter().any(|(field, _)| field == name);
            assert!(!again, "{program} declares its table {name} twice");
            rows.push(((*name).to_owned(), of(&mut definitions)));
        }
        let kept = format!("Tables<{program}>");
        add_definition(kept.clone(), named(rows), &mut definitions);
        fields.push(("tables", kept));
        root = "Stateful";
    }
    let of: Vec<&str> = fields.iter().map(|(_, of)| of.as_str()).collect();
    let root = format!("{root}<{}>", of.join(", "));
    let fields = fields
        .into_iter()
        .map(|(field, of)| (field.to_owned(), of))
        .collect();
    add_definition(root.clone(), named(fields), &mut definitions);
    BorshSchemaContainer::new(root, definitions)
}

fn named(fields: Vec<(String, Declaration)>) -> Definition {
    Definition::Struct {
        fields: Fields::NamedFields(fields),
    }
}

fn variants(definitions: &BTreeMap<Declaration, Definition>, op: &str) -> Vec<String> {
    match definitions.get(op) {
        Some(Definition::Enum { variants, .. }) => {
            variants.iter().map(|(_, name, _)| name.clone()).collect()
        }
        _ => Vec::new(),
    }
}

/// Whatever answers a schema's types by name: a container that holds them all, or a section's bytes
/// read a type at a time.
pub trait Types {
    fn declaration(&self) -> &str;
    fn get_definition(&self, declaration: &str) -> Option<&Definition>;
}

impl Types for BorshSchemaContainer {
    fn declaration(&self) -> &str {
        self.declaration()
    }

    fn get_definition(&self, declaration: &str) -> Option<&Definition> {
        self.get_definition(declaration)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Roots<'s> {
    pub op: &'s str,
    pub query: &'s str,
    pub reply: &'s str,
    pub returns: Option<&'s str>,
    pub tables: Option<&'s str>,
}

pub fn roots(schema: &dyn Types) -> Option<Roots<'_>> {
    let Some(Definition::Struct {
        fields: Fields::NamedFields(fields),
    }) = schema.get_definition(schema.declaration())
    else {
        return None;
    };
    let field = |name: &str| {
        fields
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, declaration)| declaration.as_str())
    };
    Some(Roots {
        op: field("op")?,
        query: field("query")?,
        reply: field("reply")?,
        returns: field("returns"),
        tables: field("tables"),
    })
}

pub fn returned<'s>(schema: &'s dyn Types, returns: &str) -> Option<Vec<(&'s str, &'s str)>> {
    match schema.get_definition(returns)? {
        Definition::Struct {
            fields: Fields::NamedFields(fields),
        } => Some(
            fields
                .iter()
                .map(|(op, declaration)| (op.as_str(), declaration.as_str()))
                .collect(),
        ),
        Definition::Struct {
            fields: Fields::Empty,
        } => Some(Vec::new()),
        _ => None,
    }
}

pub const LONGER: &str = "ReadsALongerRow<";
