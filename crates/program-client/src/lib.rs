//! A running node's program spoken to through the interface its live code carries: the code found by
//! the program's id or the name it was renamed to, its `ducktape.schema` section fetched once and
//! kept by code id, and a query signed, sent and its reply read as JSON.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use abi::chain::Layer;
use abi::{BlobId, role};
use borsh_json::Interface;
use chain_frame::frame::{Frame, Signing as _};
use keyscheme::Signer;
use node_client::Client;
use node_client::wire::Status;
use serde_json::{Value, json};

const SCHEMAS: &str = "schemas";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Client(#[from] node_client::Error),
    #[error("{0}")]
    Said(String),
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
    let code = programs.get(program).ok_or_else(|| unknown(program))?;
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
    let renames = renames(dir, client, Caller { name, key: &key }).await?;
    let successor = successor(&programs, &renames, program).copied();
    Ok(successor.ok_or_else(|| unknown(program))?)
}

async fn renames(
    dir: &Path,
    client: &Client,
    caller: Caller<'_>,
) -> Result<Vec<(String, String)>, Error> {
    let status = client.status().await?;
    let programs = status
        .roles
        .bound(role::PROGRAMS)
        .map_err(|refusal| refusal.sentence)?;
    let interface = interface(dir, client, programs).await?;
    let request = interface
        .encode_query(&json!({ "renames": status.height }))
        .map_err(|error| error.to_string())?;
    let answer = ask(
        client,
        caller,
        &status,
        programs,
        request,
        Layer::Preconfirmed,
    )
    .await?;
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
    let framed = held(client, program, code).await?;
    let (_, module) = blob::parse(&framed).ok_or_else(|| absent(program, code))?;
    Ok(section(module, abi::section::tools::GUIDE_SECTION)
        .map_err(|error| error.to_string())?
        .map(<[u8]>::to_vec))
}

async fn held(client: &Client, program: &str, code: &BlobId) -> Result<Vec<u8>, Error> {
    let framed = client.blob(*code).await?;
    Ok(framed.ok_or_else(|| absent(program, code))?)
}

async fn fetched(client: &Client, program: &str, code: &BlobId) -> Result<Vec<u8>, Error> {
    let framed = held(client, program, code).await?;
    let (_, module) = blob::parse(&framed).ok_or_else(|| absent(program, code))?;
    match section(module, borsh_json::SECTION).map_err(|error| error.to_string())? {
        Some(section) => Ok(section.to_vec()),
        None => Err(Error::Said(format!(
            "program {program}'s code carries no {} section, so it has no schema",
            borsh_json::SECTION
        ))),
    }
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

pub fn absent(program: &str, code: &BlobId) -> String {
    format!(
        "the node holds no code {} for program {program}",
        code_text(code)
    )
}

pub fn section<'a>(
    module: &'a [u8],
    name: &str,
) -> Result<Option<&'a [u8]>, wasmparser::BinaryReaderError> {
    for payload in wasmparser::Parser::new(0).parse_all(module) {
        if let wasmparser::Payload::CustomSection(custom) = payload?
            && custom.name() == name
        {
            return Ok(Some(custom.data()));
        }
    }
    Ok(None)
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
