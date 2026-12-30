//! A running node's program spoken to through the interface its live code carries: the code found by
//! the program's id or the name it was renamed to, its `ducktape.schema` section fetched once and
//! kept by code id, and a query signed, sent and its reply read as JSON. `asks` holds every ask that
//! this repository makes so of a program.
pub mod asks;
pub mod computer;
pub mod forge;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use abi::chain::Layer;
use abi::{BlobId, Refusal, reason, role};
use borsh_json::Interface;
use chain_frame::frame::{Frame, Signing as _};
use keyscheme::Signer;
use node_client::Client;
pub use node_client::Section;
use node_client::wire::{Served, Status};
use serde_json::Value;

/// The folder it keeps the interfaces it read in, in the one it is given.
pub const SCHEMAS: &str = "schemas";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Client(#[from] node_client::Error),
    #[error("{0}")]
    Said(String),
    /// The program's code was read, and it names no op or query.
    #[error("{0}")]
    NoSchema(String),
    /// The node answers this key nothing of the program: an older one's code, on a network that
    /// answers its own alone, says nothing of what anyone may ask of it.
    #[error("this network lists no program named {0} to this key")]
    Unlisted(String),
}

impl From<String> for Error {
    fn from(said: String) -> Error {
        Error::Said(said)
    }
}

#[derive(Clone, Copy)]
pub struct Caller<'a> {
    pub name: &'a str,
    pub key: &'a dyn Signer,
}

pub async fn of_role(
    dir: &Path,
    client: &Client,
    status: &Status,
    role: &str,
) -> Result<Interface, Error> {
    let program = status
        .roles
        .bound(role)
        .map_err(|refusal| refusal.sentence)?;
    interface(dir, client, program).await
}

pub async fn interface(dir: &Path, client: &Client, program: &str) -> Result<Interface, Error> {
    let programs = client.programs().await?;
    let unlisted = || Error::Unlisted(program.to_owned());
    let code = programs.get(program).ok_or_else(unlisted)?;
    interface_of(dir, client, program, code).await
}

pub async fn followed<K: Signer>(
    dir: &Path,
    client: &Client,
    name: &str,
    signer: impl Fn() -> Result<K, String>,
    program: &str,
) -> Result<Interface, Error> {
    let code = running(dir, client, name, signer, program).await?;
    interface_of(dir, client, program, &code).await
}

pub async fn running<K: Signer>(
    dir: &Path,
    client: &Client,
    name: &str,
    signer: impl Fn() -> Result<K, String>,
    program: &str,
) -> Result<BlobId, Error> {
    let programs = client.programs().await?;
    if let Some(code) = programs.get(program) {
        return Ok(*code);
    }
    let key = signer().map_err(|why| {
        let missing = unknown(program);
        format!("{missing}; whether it was renamed takes a signed query: {why}")
    })?;
    let caller = Caller { name, key: &key };
    let status = client.status().await?;
    answered_for(client, caller, &status, program).await?;
    let renames = renames(dir, client, caller, &status).await?;
    let successor = successor(&programs, &renames, program).copied();
    Ok(successor.ok_or_else(|| unknown(program))?)
}

/// A node lists to each reader the programs it answers them for, so one missing from the list may
/// run: asked of it, the node says why it answers this reader nothing.
async fn answered_for(
    client: &Client,
    caller: Caller<'_>,
    status: &Status,
    program: &str,
) -> Result<(), Error> {
    let layer = Layer::Preconfirmed;
    match asked(client, caller, status, program, Vec::new(), layer).await {
        Err(node_client::Error::Refused(refusal)) if refusal.reason == reason::UNAUTHORIZED => {
            Err(node_client::Error::Refused(refusal).into())
        }
        _ => Ok(()),
    }
}

async fn renames(
    dir: &Path,
    client: &Client,
    caller: Caller<'_>,
    status: &Status,
) -> Result<Vec<(String, String)>, Error> {
    let programs = status
        .roles
        .bound(role::PROGRAMS)
        .map_err(|refusal| refusal.sentence)?;
    let interface = interface(dir, client, programs).await?;
    let request = interface
        .encode_query(&asks::programs::renames(status.height))
        .map_err(|error| error.to_string())?;
    let layer = Layer::Preconfirmed;
    let answer = ask(client, caller, status, programs, request, layer).await?;
    let told = reply(&interface, programs, &answer)?;
    let renames = serde_json::from_value(told["renames"].clone())
        .map_err(|fault| format!("program {programs}'s renames do not read: {fault}"))?;
    Ok(renames)
}

fn successor<'a>(
    programs: &'a BTreeMap<String, BlobId>,
    renames: &[(String, String)],
    program: &str,
) -> Option<&'a BlobId> {
    renames
        .iter()
        .rfind(|(from, _)| from == program)
        .and_then(|(_, to)| programs.get(to))
}

pub fn unknown(program: &str) -> String {
    format!("no program named {program} runs on this network")
}

pub async fn interface_of(
    dir: &Path,
    client: &Client,
    program: &str,
    code: &BlobId,
) -> Result<Interface, Error> {
    let folder = schemas(dir);
    if let Some(interface) = kept(&folder, code).and_then(|kept| Interface::read(&kept).ok()) {
        return Ok(interface);
    }
    let section = fetched(client, program, code).await?;
    let interface = Interface::read(&section).map_err(|unreadable| {
        format!(
            "program {program}'s {} section {unreadable}",
            borsh_json::SECTION
        )
    })?;
    let _ = keep(&folder, code, &section);
    Ok(interface)
}

pub async fn guide(
    client: &Client,
    program: &str,
    code: &BlobId,
) -> Result<Option<Vec<u8>>, Error> {
    let guide = section(client, code, abi::section::tools::GUIDE_SECTION).await?;
    Ok(carried(program, code, guide)?)
}

async fn fetched(client: &Client, program: &str, code: &BlobId) -> Result<Vec<u8>, Error> {
    let schema = section(client, code, borsh_json::SECTION).await?;
    carried(program, code, schema)?.ok_or_else(|| Error::NoSchema(no_schema(program)))
}

fn no_schema(program: &str) -> String {
    format!(
        "program {program}'s code carries no {} section, so it has no schema",
        borsh_json::SECTION
    )
}

pub fn schema_of(program: &str, code: &BlobId, schema: Section) -> Result<Vec<u8>, String> {
    carried(program, code, schema)?.ok_or_else(|| no_schema(program))
}

pub fn carried(program: &str, code: &BlobId, section: Section) -> Result<Option<Vec<u8>>, String> {
    match section {
        Section::Held(section) => Ok(Some(section)),
        Section::NoSection => Ok(None),
        Section::NoBlob => Err(absent(program, code)),
        Section::Failed(refusal) => Err(format!("{program}'s code: {refusal}")),
    }
}

pub async fn section(client: &Client, code: &BlobId, name: &str) -> Result<Section, Error> {
    let mut read = sections(client, &[(*code, name)]).await?;
    Ok(read.pop().unwrap_or(Section::NoBlob))
}

pub async fn sections(client: &Client, asked: &[(BlobId, &str)]) -> Result<Vec<Section>, Error> {
    let a_node_from_before_the_route = |error: &node_client::Error| match error {
        node_client::Error::Failed { status, .. } => *status == 404,
        _ => false,
    };
    match client.blob_sections(asked).await {
        Err(error) if a_node_from_before_the_route(&error) => cut_from_whole(client, asked).await,
        answered => Ok(answered?),
    }
}

async fn cut_from_whole(client: &Client, asked: &[(BlobId, &str)]) -> Result<Vec<Section>, Error> {
    let codes: BTreeSet<BlobId> = asked.iter().map(|(code, _)| *code).collect();
    let codes: Vec<BlobId> = codes.into_iter().collect();
    let served = client.blobs(&codes).await?;
    let whole: BTreeMap<BlobId, Served> = codes.into_iter().zip(served).collect();
    let cut = asked.iter().map(|(code, name)| match whole.get(code) {
        None | Some(Served::Absent) => Section::NoBlob,
        Some(Served::Failed(refusal)) => Section::Failed(refusal.clone()),
        Some(Served::Held(framed)) => section_in(framed, name),
    });
    Ok(cut.collect())
}

fn section_in(framed: &[u8], name: &str) -> Section {
    let Some((_, module)) = blob::parse(framed) else {
        return Section::NoBlob;
    };
    for payload in wasmparser::Parser::new(0).parse_all(module) {
        match payload {
            Ok(wasmparser::Payload::CustomSection(custom)) if custom.name() == name => {
                return Section::Held(custom.data().to_vec());
            }
            Ok(_) => {}
            Err(error) => {
                let unread = Refusal::new(reason::INVALID_INPUT, error.to_string());
                return Section::Failed(unread);
            }
        }
    }
    Section::NoSection
}

pub fn schemas(dir: &Path) -> PathBuf {
    dir.join(SCHEMAS)
}

fn schema_name(code: &BlobId) -> String {
    code_text(code).replace(':', "-")
}

pub fn kept(folder: &Path, code: &BlobId) -> Option<Vec<u8>> {
    std::fs::read(folder.join(schema_name(code))).ok()
}

pub fn keep(folder: &Path, code: &BlobId, section: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let name = schema_name(code);
    let fresh = folder.join(format!("{name}.{}", std::process::id()));
    std::fs::write(&fresh, section)?;
    std::fs::rename(fresh, folder.join(name))
}

fn absent(program: &str, code: &BlobId) -> String {
    format!(
        "the node holds no code {} for program {program}",
        code_text(code)
    )
}

pub async fn ask(
    client: &Client,
    caller: Caller<'_>,
    status: &Status,
    program: &str,
    request: Vec<u8>,
    layer: Layer,
) -> Result<Vec<u8>, Error> {
    Ok(asked(client, caller, status, program, request, layer).await?)
}

pub async fn asked(
    client: &Client,
    caller: Caller<'_>,
    status: &Status,
    program: &str,
    request: Vec<u8>,
    layer: Layer,
) -> node_client::Result<Vec<u8>> {
    let frame = Frame::sign_query_as(
        caller.name,
        caller.key,
        status.network.as_bytes(),
        status.anchor(),
        program,
        request,
    );
    client.query(layer, frame.encode()).await
}

pub fn reply(interface: &Interface, program: &str, answer: &[u8]) -> Result<Value, String> {
    interface.decode_reply(answer).map_err(|fault| {
        format!(
            "the answer does not read as program {program}'s reply: {fault}; its bytes: {}",
            abi::hex(answer)
        )
    })
}

fn code_text(code: &BlobId) -> String {
    let hash = match code {
        BlobId::Sha1(_) => "sha1",
        BlobId::Sha256(_) => "sha256",
    };
    format!("{hash}:{}", abi::hex(code.digest()))
}

#[cfg(test)]
mod tests;
