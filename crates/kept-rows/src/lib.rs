//! A program's kept rows read off a node and decoded as a program's code declares each table: the
//! check that a type change leaves every row a program keeps readable.
use std::fmt;

use abi::chain::Layer;
use abi::role::halo::MAX_PAGE;
use abi::section::schema::{LONGER, SECTION, returned, roots};
use abi::{BlobId, HashKind, Scan};
use borsh::BorshDeserialize;
use borsh::schema::{BorshSchemaContainer, Definition, Fields};
use ducklink::ChainId;
use node_client::Client;

pub type Result<T> = std::result::Result<T, String>;

pub struct Table<'s> {
    pub prefix: String,
    pub blobs: Option<String>,
    pub row: Row<'s>,
}

#[derive(Clone, Copy, Debug)]
pub struct Row<'s> {
    pub declaration: &'s str,
    pub longer: bool,
}

pub fn row_of<'s>(schema: &'s BorshSchemaContainer, declared: &'s str) -> Row<'s> {
    let exact = Row {
        declaration: declared,
        longer: false,
    };
    if !declared.starts_with(LONGER) {
        return exact;
    }
    match schema.get_definition(declared) {
        Some(Definition::Struct {
            fields: Fields::UnnamedFields(fields),
        }) if fields.len() == 1 => Row {
            declaration: fields[0].as_str(),
            longer: true,
        },
        _ => exact,
    }
}

pub struct Count {
    pub table: String,
    pub read: u64,
    pub unread: u64,
    pub missing: u64,
    pub faults: Vec<String>,
}

impl Count {
    pub fn named(table: &str) -> Count {
        Count {
            table: table.to_owned(),
            read: 0,
            unread: 0,
            missing: 0,
            faults: Vec::new(),
        }
    }

    pub fn saw(&mut self, key: &[u8], fault: Option<String>) {
        let Some(fault) = fault else {
            self.read += 1;
            return;
        };
        self.unread += 1;
        if self.faults.len() < MAX_PAGE as usize {
            self.faults.push(format!("{} {fault}", hex::encode(key)));
        }
    }
}

impl fmt::Display for Count {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} read {} unread {} missing {}",
            self.table, self.read, self.unread, self.missing
        )?;
        for fault in &self.faults {
            write!(f, "\n  unread {fault}")?;
        }
        Ok(())
    }
}

pub fn code_id(code: &[u8]) -> Result<String> {
    let framed = blob::frame("program", code).map_err(|refusal| refusal.sentence)?;
    let id =
        blob::id_of(HashKind::Sha256, &framed).map_err(|collision| format!("{collision:?}"))?;
    Ok(hex::encode(id.digest()))
}

pub fn network_as_links_name_it(name: &str, genesis: &[u8]) -> Result<String> {
    ChainId::of(name, genesis)
        .map(|chain| chain.authority())
        .ok_or_else(|| format!("no link can name a network {name:?}"))
}

pub fn schema_of(code: &[u8]) -> Result<BorshSchemaContainer> {
    let section = match code.starts_with(b"\0asm") {
        true => schema_section(code)?,
        false => code.to_vec(),
    };
    BorshSchemaContainer::try_from_slice(&section)
        .map_err(|error| format!("the schema does not decode: {error}"))
}

fn schema_section(code: &[u8]) -> Result<Vec<u8>> {
    for payload in wasmparser::Parser::new(0).parse_all(code) {
        let payload = payload.map_err(|error| error.to_string())?;
        let wasmparser::Payload::CustomSection(section) = payload else {
            continue;
        };
        if section.name() == SECTION {
            return Ok(section.data().to_vec());
        }
    }
    Err(format!("the code carries no {SECTION} section"))
}

pub fn tables<'s>(schema: &'s BorshSchemaContainer, asked: &[String]) -> Result<Vec<Table<'s>>> {
    let roots = roots(schema).ok_or("the schema names no op, query and reply")?;
    let declared = roots
        .tables
        .and_then(|tables| returned(schema, tables))
        .ok_or("the schema declares no tables")?;
    asked
        .iter()
        .map(|ask| {
            let (prefix, blobs) = match ask.split_once('=') {
                Some((prefix, blobs)) => (prefix, Some(blobs.to_owned())),
                None => (ask.as_str(), None),
            };
            let row_type = declared
                .iter()
                .find(|(name, _)| *name == prefix)
                .map(|(_, declaration)| *declaration)
                .ok_or_else(|| format!("the code declares no table {prefix}"))?;
            Ok(Table {
                prefix: prefix.to_owned(),
                blobs,
                row: row_of(schema, row_type),
            })
        })
        .collect()
}

pub fn unread(schema: &BorshSchemaContainer, row: Row<'_>, bytes: &[u8]) -> Option<String> {
    match borsh_json::decode(schema, row.declaration, "row", bytes) {
        Ok(_) => None,
        Err(borsh_json::Fault::Trailing { .. }) if row.longer => None,
        Err(fault) => Some(fault.to_string()),
    }
}

pub fn body_unread(schema: &BorshSchemaContainer, row: Row<'_>, framed: &[u8]) -> Option<String> {
    match blob::parse(framed) {
        Some((_, body)) => unread(schema, row, body),
        None => Some("the node's bytes are no framed blob".to_owned()),
    }
}

pub async fn scan(
    client: &Client,
    program: &str,
    prefix: &str,
    mut each: impl FnMut(&[u8], &[u8]),
) -> Result<()> {
    let mut asked = Scan::prefix(prefix.as_bytes());
    asked.limit = Some(u64::from(MAX_PAGE));
    loop {
        let page = client
            .scan(Layer::Confirmed, program, &asked)
            .await
            .map_err(|error| format!("{program} {prefix}: {error}"))?;
        for entry in &page {
            each(&entry.key, &entry.value);
        }
        let page_was_full = page.len() as u64 == u64::from(MAX_PAGE);
        let Some(last) = page.last().filter(|_| page_was_full) else {
            return Ok(());
        };
        asked.lo = [last.key.as_slice(), &[0]].concat();
    }
}

pub async fn bodies(
    client: &Client,
    schema: &BorshSchemaContainer,
    row: Row<'_>,
    page: &[(Vec<u8>, Vec<u8>)],
    count: &mut Count,
) -> Result<()> {
    let mut keys = Vec::new();
    let mut ids = Vec::new();
    for (key, value) in page {
        match BlobId::try_from_slice(value) {
            Ok(id) => {
                keys.push(key.as_slice());
                ids.push(id);
            }
            Err(error) => count.saw(key, Some(format!("the blob id does not decode: {error}"))),
        }
    }
    let held = client
        .blobs(&ids)
        .await
        .map_err(|error| format!("blobs: {error}"))?;
    if held.len() != ids.len() {
        return Err(format!(
            "blobs answered {} of {} ids",
            held.len(),
            ids.len()
        ));
    }
    for (key, served) in keys.into_iter().zip(held) {
        match served {
            node_client::wire::Served::Held(framed) => {
                count.saw(key, body_unread(schema, row, &framed))
            }
            node_client::wire::Served::Absent | node_client::wire::Served::Failed(_) => {
                count.missing += 1
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
