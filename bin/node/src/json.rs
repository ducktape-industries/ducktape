//! A program spoken to in JSON: the interface its live code's `ducktape.schema` section carries and
//! what its `ducktape.tools` section tells, read through programs' borsh-json as harness reads them
//! and kept in the workspace by code id, and an AddKey consent signed over identity's own admission.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use abi::{BlobId, Outcome, Receipt, Scheme, role};
use borsh_json::Interface;
use borsh_json::tools::Described;
use commonware_cryptography::{Signer as _, ed25519};
use host::Layer;
use node::{Frame, Preconfirm, Signing as _};
use noded::wire::{Status, Submitted};
use noded::{Client, Workspace};
use serde_json::{Map, Value, json};

use crate::{Sentence as _, blob_text};

const SCHEMAS: &str = "schemas";
const TOOLS: &str = "tools";
const UNTOLD: &[u8] = b"{}";

pub async fn of_role(
    workspace: &Workspace,
    client: &Client,
    status: &Status,
    role: &str,
) -> Result<Interface, String> {
    let program = status
        .roles
        .bound(role)
        .map_err(|refusal| refusal.sentence)?;
    interface(workspace, client, program).await
}

async fn interface(
    workspace: &Workspace,
    client: &Client,
    program: &str,
) -> Result<Interface, String> {
    let programs = client.programs().await.sentence()?;
    let code = programs.get(program).ok_or_else(|| unknown(program))?;
    interface_of(workspace, client, program, code).await
}

pub async fn followed(
    workspace: &Workspace,
    client: &Client,
    signer: impl Fn() -> Result<ed25519::PrivateKey, String>,
    program: &str,
) -> Result<Interface, String> {
    let code = running(workspace, client, signer, program).await?;
    interface_of(workspace, client, program, &code).await
}

pub async fn running(
    workspace: &Workspace,
    client: &Client,
    signer: impl Fn() -> Result<ed25519::PrivateKey, String>,
    program: &str,
) -> Result<BlobId, String> {
    let programs = client.programs().await.sentence()?;
    if let Some(code) = programs.get(program) {
        return Ok(*code);
    }
    let key = signer().map_err(|why| {
        let missing = unknown(program);
        format!("{missing}; whether it was renamed takes a signed query: {why}")
    })?;
    let renames = renames(workspace, client, &key).await?;
    successor(&programs, &renames, program)
        .copied()
        .ok_or_else(|| unknown(program))
}

async fn renames(
    workspace: &Workspace,
    client: &Client,
    key: &ed25519::PrivateKey,
) -> Result<Vec<(String, String)>, String> {
    let status = client.status().await.sentence()?;
    let programs = status
        .roles
        .bound(role::PROGRAMS)
        .map_err(|refusal| refusal.sentence)?;
    let interface = interface(workspace, client, programs).await?;
    let request = interface
        .encode_query(&json!({ "renames": status.height }))
        .sentence()?;
    let answer = ask(client, key, &status, programs, request, Layer::Preconfirmed).await?;
    let told = reply(&interface, programs, &answer)?;
    serde_json::from_value(told["renames"].clone())
        .map_err(|fault| format!("program {programs}'s renames do not read: {fault}"))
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

pub(crate) fn unknown(program: &str) -> String {
    format!("no program named {program} runs on this network")
}

async fn interface_of(
    workspace: &Workspace,
    client: &Client,
    program: &str,
    code: &BlobId,
) -> Result<Interface, String> {
    let folder = schemas(workspace.dir());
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
) -> Result<Option<Vec<u8>>, String> {
    let framed = held(client, program, code).await?;
    let (_, module) = blob::parse(&framed).ok_or_else(|| absent(program, code))?;
    Ok(section(module, programs_sdk::tools::GUIDE_SECTION)
        .sentence()?
        .map(<[u8]>::to_vec))
}

async fn held(client: &Client, program: &str, code: &BlobId) -> Result<Vec<u8>, String> {
    client
        .blob(*code)
        .await
        .sentence()?
        .ok_or_else(|| absent(program, code))
}

async fn fetched(client: &Client, program: &str, code: &BlobId) -> Result<Vec<u8>, String> {
    let framed = held(client, program, code).await?;
    let (_, module) = blob::parse(&framed).ok_or_else(|| absent(program, code))?;
    match section(module, borsh_json::SECTION).sentence()? {
        Some(section) => Ok(section.to_vec()),
        None => Err(format!(
            "program {program}'s code carries no {} section, so it has no schema",
            borsh_json::SECTION
        )),
    }
}

fn schemas(dir: &Path) -> PathBuf {
    dir.join(SCHEMAS)
}

fn schema_name(code: &BlobId) -> String {
    blob_text(code).replace(':', "-")
}

fn kept(folder: &Path, code: &BlobId) -> Option<Vec<u8>> {
    std::fs::read(folder.join(schema_name(code))).ok()
}

fn keep(folder: &Path, code: &BlobId, section: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let name = schema_name(code);
    let fresh = folder.join(format!("{name}.{}", std::process::id()));
    std::fs::write(&fresh, section)?;
    std::fs::rename(fresh, folder.join(name))
}

fn absent(program: &str, code: &BlobId) -> String {
    format!(
        "the node holds no code {} for program {program}",
        blob_text(code)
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

pub struct Code {
    pub interface: Result<Interface, String>,
    pub told: Result<Described, String>,
}

struct Sections {
    schema: Vec<u8>,
    tools: Vec<u8>,
}

impl Sections {
    fn read(&self, program: &str) -> Code {
        let interface = Interface::read(&self.schema).map_err(|unreadable| {
            format!(
                "program {program}'s {} section {unreadable}",
                borsh_json::SECTION
            )
        });
        let told = borsh_json::tools::read(&self.tools)
            .map_err(|unreadable| format!("program {program}'s code: {unreadable}"));
        Code { interface, told }
    }
}

pub async fn codes(
    workspace: &Workspace,
    client: &Client,
    programs: Vec<(String, BlobId)>,
) -> Result<Vec<(String, Result<Code, String>)>, String> {
    let schemas = schemas(workspace.dir());
    let tools = workspace.dir().join(TOOLS);
    let kept: Vec<Option<Code>> = programs
        .iter()
        .map(|(program, code)| {
            let sections = Sections {
                schema: kept(&schemas, code)?,
                tools: kept(&tools, code)?,
            };
            let read = sections.read(program);
            (read.interface.is_ok() && read.told.is_ok()).then_some(read)
        })
        .collect();
    let wanted: Vec<BlobId> = programs
        .iter()
        .zip(&kept)
        .filter(|(_, kept)| kept.is_none())
        .map(|((_, code), _)| *code)
        .collect();
    let fetched = match wanted.is_empty() {
        true => Vec::new(),
        false => client.blobs(&wanted).await.sentence()?,
    };
    let mut fetched = fetched.into_iter();
    let mut read = Vec::with_capacity(programs.len());
    for ((program, code), kept) in programs.into_iter().zip(kept) {
        let told = match kept {
            Some(code) => Ok(code),
            None => match fetched
                .next()
                .map_or(Ok(None), node_client::wire::Served::held)
            {
                Ok(framed) => sections_in(&program, &code, framed)
                    .inspect(|sections| {
                        let _ = keep(&schemas, &code, &sections.schema);
                        let _ = keep(&tools, &code, &sections.tools);
                    })
                    .map(|sections| sections.read(&program)),
                Err(refusal) => Err(format!("{program}'s code: {refusal}")),
            },
        };
        read.push((program, told));
    }
    Ok(read)
}

fn sections_in(program: &str, code: &BlobId, framed: Option<Vec<u8>>) -> Result<Sections, String> {
    let framed = framed.ok_or_else(|| absent(program, code))?;
    let (_, module) = blob::parse(&framed).ok_or_else(|| absent(program, code))?;
    let schema = section(module, borsh_json::SECTION)
        .sentence()?
        .ok_or_else(|| {
            format!(
                "program {program}'s code carries no {} section, so it has no schema",
                borsh_json::SECTION
            )
        })?;
    let tools = section(module, programs_sdk::tools::SECTION)
        .sentence()?
        .unwrap_or(UNTOLD);
    Ok(Sections {
        schema: schema.to_vec(),
        tools: tools.to_vec(),
    })
}

pub fn parse(text: &str, what: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|fault| format!("the {what} is no JSON: {fault}"))
}

pub fn print(value: &Value) {
    println!("{value}");
}

pub async fn ask(
    client: &Client,
    key: &ed25519::PrivateKey,
    status: &Status,
    program: &str,
    request: Vec<u8>,
    layer: Layer,
) -> Result<Vec<u8>, String> {
    asked(client, key, status, program, request, layer)
        .await
        .sentence()
}

pub async fn asked(
    client: &Client,
    key: &ed25519::PrivateKey,
    status: &Status,
    program: &str,
    request: Vec<u8>,
    layer: Layer,
) -> node_client::Result<Vec<u8>> {
    let frame = Frame::sign_query_as(
        crate::CLIENT,
        key,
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
            hex::encode(answer)
        )
    })
}

pub struct Sent<'a> {
    pub interface: &'a Interface,
    pub program: &'a str,
    pub payload: &'a [u8],
}

impl Sent<'_> {
    pub async fn land(&self, client: &Client, frame: &Frame) -> Result<Value, String> {
        self.landed(frame, client.land(frame).await)
    }

    pub async fn preconfirm_land(&self, client: &Client, frame: &Frame) -> Result<Value, String> {
        let pooled = client.pool(frame, Preconfirm::On).await.sentence()?;
        let predicted = self.predicted(pooled.prediction)?;
        let mut landed = self.landed(frame, client.landed(frame, pooled.blocks).await)?;
        landed["preconfirmed"] = predicted;
        Ok(landed)
    }

    fn predicted(&self, prediction: Option<Receipt>) -> Result<Value, String> {
        let Some(receipt) = prediction else {
            return Ok(Value::Null);
        };
        if let Outcome::Rejected(refusal) = &receipt.outcome {
            let why = format!("{}: {}", refusal.reason, refusal.sentence);
            return Ok(json!({ "rejected": why }));
        }
        self.told(receipt, "applied", json!(true))
    }

    pub async fn land_played(&self, client: &Client, body: &node::Body) -> Result<Value, String> {
        let frame = Frame {
            body: body.clone(),
            proof: Vec::new(),
        };
        self.landed(&frame, client.land_played(body).await)
    }

    pub fn landed(
        &self,
        frame: &Frame,
        landed: node_client::Result<(u64, Receipt)>,
    ) -> Result<Value, String> {
        let (height, receipt) = match landed {
            Ok(landed) => landed,
            Err(node_client::Error::Unlanded) => {
                return Err(format!(
                    "unlanded: no block carried frame {} before its anchor aged out",
                    hex::encode(frame.body.submission().id())
                ));
            }
            Err(error) => return Err(error.to_string()),
        };
        self.told(receipt, "landed", json!(height))
            .map_err(|why| format!("landed {height} {why}"))
    }

    pub async fn submit(
        &self,
        client: &Client,
        frame: &Frame,
        preconfirm: Preconfirm,
    ) -> Result<Value, String> {
        self.submitted(frame, client.submit(frame.encode(), preconfirm).await)
    }

    pub async fn play(
        &self,
        client: &Client,
        body: &node::Body,
        preconfirm: Preconfirm,
    ) -> Result<Value, String> {
        let frame = Frame {
            body: body.clone(),
            proof: Vec::new(),
        };
        self.submitted(&frame, client.play(body.clone(), preconfirm).await)
    }

    pub fn submitted(
        &self,
        frame: &Frame,
        submitted: node_client::Result<Submitted>,
    ) -> Result<Value, String> {
        match submitted.sentence()? {
            Submitted::Pooled => {
                let id = hex::encode(frame.body.submission().id());
                Ok(json!({ "pooled": id }))
            }
            Submitted::Preconfirmed(receipt) => self
                .told(receipt, "preconfirmed", json!(true))
                .map_err(|why| format!("preconfirmed {why}")),
        }
    }

    fn told(&self, receipt: Receipt, at: &str, mark: Value) -> Result<Value, String> {
        let output = match receipt.outcome {
            Outcome::Applied { output } => output,
            Outcome::Rejected(refusal) => {
                return Err(format!("rejected {}: {}", refusal.reason, refusal.sentence));
            }
        };
        let mut told = Map::new();
        told.insert(at.to_owned(), mark);
        let returned = self.interface.returned(self.program, self.payload, &output);
        if let Value::Object(returned) = returned {
            told.extend(returned);
        }
        if !receipt.events.is_empty() {
            let events: Vec<String> = receipt.events.iter().map(hex::encode).collect();
            told.insert("events".to_owned(), json!(events));
        }
        Ok(Value::Object(told))
    }
}

pub struct Consenting {
    pub account: u64,
    pub key: Option<Vec<u8>>,
    pub scheme: Scheme,
    pub network: Option<String>,
    pub expires: Option<u64>,
}

pub async fn consent(
    workspace: &Workspace,
    client: &Client,
    signer: &ed25519::PrivateKey,
    asked: Consenting,
) -> Result<Value, String> {
    let status = client.status().await.sentence()?;
    if let Some(network) = &asked.network
        && *network != status.network
    {
        return Err(format!(
            "the node runs network {}, not {network}",
            status.network
        ));
    }
    let key = asked
        .key
        .unwrap_or_else(|| signer.public_key().as_ref().to_vec());
    let program = status
        .roles
        .bound(role::IDENTITY)
        .map_err(|refusal| refusal.sentence)?
        .to_owned();
    let identity = interface(workspace, client, &program).await?;
    let request = identity
        .encode_query(&json!({"generation": {"key": hex::encode(&key)}}))
        .sentence()?;
    let answer = ask(
        client,
        signer,
        &status,
        &program,
        request,
        Layer::Preconfirmed,
    )
    .await?;
    let replied = reply(&identity, &program, &answer)?;
    let Some(generation) = replied["generation"].as_u64() else {
        return Err(format!(
            "program {program} answered {replied}, not a generation"
        ));
    };
    let expires_at = asked.expires.unwrap_or(u64::MAX);
    let admission = identity_contract::Admission {
        network: status.network.into_bytes(),
        scheme: asked.scheme,
        key,
        generation,
        account: asked.account,
        expires_at,
    };
    Ok(signed(signer, &admission))
}

pub fn signed(signer: &ed25519::PrivateKey, admission: &identity_contract::Admission) -> Value {
    let proof = signer.sign(identity_contract::CONSENT_NAMESPACE, &admission.preimage());
    json!({
        "key": hex::encode(signer.public_key().as_ref()),
        "account": admission.account,
        "expires_at": admission.expires_at,
        "proof": hex::encode(proof.as_ref()),
    })
}

#[cfg(test)]
mod tests {
    use abi::{Outcome, Receipt, Scheme};
    use borsh_json::Interface;
    use commonware_cryptography::{Signer as _, ed25519};
    use serde_json::{Value, json};

    use super::{Sent, keep, kept, schemas, section, signed, successor};

    fn module(customs: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = b"\0asm\x01\0\0\0".to_vec();
        for (name, payload) in customs {
            let mut body = vec![name.len() as u8];
            body.extend(name.as_bytes());
            body.extend(*payload);
            out.push(0);
            out.push(body.len() as u8);
            out.extend(body);
        }
        out
    }

    fn ops() -> Interface {
        let schema = borsh::schema::BorshSchemaContainer::for_type::<Roots>();
        Interface::read(&abi::encode(&schema)).unwrap()
    }

    #[derive(borsh::BorshSchema)]
    #[allow(dead_code)]
    struct Roots {
        op: Op,
        query: u8,
        reply: u64,
        returns: Returns,
    }

    #[derive(borsh::BorshSchema, borsh::BorshSerialize)]
    #[allow(dead_code)]
    enum Op {
        Count { by: u64 },
        Reset,
    }

    #[derive(borsh::BorshSchema)]
    #[allow(dead_code, non_snake_case)]
    struct Returns {
        Count: u64,
    }

    #[test]
    fn a_renamed_program_is_found_under_its_new_name_while_that_one_runs() {
        let code = abi::BlobId::Sha256([1; 32]);
        let programs =
            std::collections::BTreeMap::from([("ducktape-industries/arcade".to_owned(), code)]);
        let renames = vec![
            ("arcade".to_owned(), "ducktape-industries/arcade".to_owned()),
            ("board".to_owned(), "ducktape-industries/board".to_owned()),
        ];
        assert!(successor(&programs, &renames, "arcade") == Some(&code));
        assert!(successor(&programs, &renames, "board").is_none());
        assert!(successor(&programs, &renames, "chat").is_none());
        assert!(successor(&programs, &[], "arcade").is_none());
        let later = abi::BlobId::Sha256([2; 32]);
        let both =
            std::collections::BTreeMap::from([("b".to_owned(), code), ("c".to_owned(), later)]);
        let reused = [
            ("a".to_owned(), "b".to_owned()),
            ("a".to_owned(), "c".to_owned()),
        ];
        assert!(successor(&both, &reused, "a") == Some(&later));
    }

    #[test]
    fn a_kept_schema_reads_back_under_its_own_code_id_alone() {
        let dir = tempfile::tempdir().unwrap();
        let folder = schemas(dir.path());
        let code = abi::BlobId::Sha256([1; 32]);
        let other = abi::BlobId::Sha256([2; 32]);
        assert_eq!(kept(&folder, &code), None);
        keep(&folder, &code, b"schema").unwrap();
        assert_eq!(kept(&folder, &code), Some(b"schema".to_vec()));
        assert_eq!(kept(&folder, &other), None);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    }

    #[test]
    fn each_section_is_found_by_its_name_among_a_codes_custom_sections() {
        let code = module(&[
            ("ducktape.view", b"view"),
            (borsh_json::SECTION, b"schema"),
            (programs_sdk::tools::SECTION, b"{}"),
        ]);
        assert_eq!(
            section(&code, borsh_json::SECTION).unwrap(),
            Some(&b"schema"[..])
        );
        assert_eq!(
            section(&code, programs_sdk::tools::SECTION).unwrap(),
            Some(&b"{}"[..])
        );
        let viewed = module(&[("ducktape.view", b"view")]);
        assert_eq!(section(&viewed, borsh_json::SECTION).unwrap(), None);
        assert!(section(b"not a module", borsh_json::SECTION).is_err());
    }

    #[test]
    fn an_applied_op_reads_as_what_it_returns_and_a_rejected_one_is_an_error() {
        let interface = ops();
        let payload = abi::encode(&Op::Count { by: 2 });
        let sent = Sent {
            interface: &interface,
            program: "counter",
            payload: &payload,
        };
        let applied = Receipt {
            program: "counter".into(),
            outcome: Outcome::Applied {
                output: abi::encode(&5u64),
            },
            events: vec![vec![1, 2]],
            nested: Vec::new(),
        };
        assert_eq!(
            sent.told(applied, "landed", json!(9)).unwrap(),
            json!({ "landed": 9, "ok": true, "returned": 5, "events": ["0102"] })
        );
        let rejected = Receipt {
            program: "counter".into(),
            outcome: Outcome::Rejected(abi::Refusal::new("unauthorized", "not yours")),
            events: Vec::new(),
            nested: Vec::new(),
        };
        let refused = sent.told(rejected, "landed", json!(9)).unwrap_err();
        assert_eq!(refused, "rejected unauthorized: not yours");
    }

    #[test]
    fn a_prediction_reads_as_what_it_would_return_or_why_it_would_be_refused() {
        let interface = ops();
        let payload = abi::encode(&Op::Count { by: 2 });
        let sent = Sent {
            interface: &interface,
            program: "counter",
            payload: &payload,
        };
        let applied = Receipt {
            program: "counter".into(),
            outcome: Outcome::Applied {
                output: abi::encode(&5u64),
            },
            events: Vec::new(),
            nested: Vec::new(),
        };
        assert_eq!(
            sent.predicted(Some(applied)).unwrap(),
            json!({ "applied": true, "ok": true, "returned": 5 })
        );
        let rejected = Receipt {
            program: "counter".into(),
            outcome: Outcome::Rejected(abi::Refusal::new("unauthorized", "not yours")),
            events: Vec::new(),
            nested: Vec::new(),
        };
        assert_eq!(
            sent.predicted(Some(rejected)).unwrap(),
            json!({ "rejected": "unauthorized: not yours" })
        );
        assert_eq!(sent.predicted(None).unwrap(), Value::Null);
    }

    #[test]
    fn a_consent_verifies_over_identitys_admission_as_the_network_checks_it() {
        let signer = ed25519::PrivateKey::from_seed(7);
        let admission = identity_contract::Admission {
            network: b"sealpond".to_vec(),
            scheme: Scheme::Ed25519,
            key: signer.public_key().as_ref().to_vec(),
            generation: 0,
            account: 18,
            expires_at: u64::MAX,
        };
        let consent = signed(&signer, &admission);
        let key = hex::decode(consent["key"].as_str().unwrap()).unwrap();
        let proof = hex::decode(consent["proof"].as_str().unwrap()).unwrap();
        assert_eq!(key, admission.key);
        assert_eq!(consent["account"], json!(18));
        assert_eq!(consent["expires_at"], json!(u64::MAX));
        let verifies = |preimage: &[u8]| {
            keyscheme::KeyScheme::Ed25519.verify(
                &key,
                identity_contract::CONSENT_NAMESPACE,
                preimage,
                &proof,
            )
        };
        assert!(verifies(&admission.preimage()));
        let elsewhere = identity_contract::Admission {
            network: b"duckpond".to_vec(),
            ..admission
        };
        assert!(!verifies(&elsewhere.preimage()));
    }
}
