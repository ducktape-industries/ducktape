//! A program spoken to in JSON for the command line and `ducktape mcp`: program-client under this
//! binary's own name and workspace, what each op's outcome says, and an AddKey consent signed over
//! identity's own admission.
use abi::{BlobId, Outcome, Receipt, Scheme, role};
use borsh_json::Interface;
use borsh_json::tools::Described;
use host::Layer;
use keyscheme::Signer;
use node::{Frame, Preconfirm};
use noded::wire::{Status, Submitted};
use noded::{Client, Workspace};
use program_client::{Caller, absent, keep, kept, schemas};
pub use program_client::{guide, reply, section, unknown};
use serde_json::{Map, Value, json};

use crate::Sentence as _;

const TOOLS: &str = "tools";
const UNTOLD: &[u8] = b"{}";

fn caller(key: &dyn Signer) -> Caller<'_> {
    Caller {
        name: crate::CLIENT,
        key,
    }
}

pub async fn of_role(
    workspace: &Workspace,
    client: &Client,
    status: &Status,
    role: &str,
) -> Result<Interface, String> {
    let read = program_client::of_role(workspace.dir(), client, status, role).await;
    read.sentence()
}

pub async fn followed<K: Signer>(
    workspace: &Workspace,
    client: &Client,
    signer: impl Fn() -> Result<K, String>,
    program: &str,
) -> Result<Interface, String> {
    let read =
        program_client::followed(workspace.dir(), client, crate::CLIENT, signer, program).await;
    read.sentence()
}

pub async fn running<K: Signer>(
    workspace: &Workspace,
    client: &Client,
    signer: impl Fn() -> Result<K, String>,
    program: &str,
) -> Result<BlobId, String> {
    let read =
        program_client::running(workspace.dir(), client, crate::CLIENT, signer, program).await;
    read.sentence()
}

pub async fn ask(
    client: &Client,
    key: &dyn Signer,
    status: &Status,
    program: &str,
    request: Vec<u8>,
    layer: Layer,
) -> Result<Vec<u8>, String> {
    let answer = program_client::ask(client, caller(key), status, program, request, layer).await;
    answer.sentence()
}

pub async fn asked(
    client: &Client,
    key: &dyn Signer,
    status: &Status,
    program: &str,
    request: Vec<u8>,
    layer: Layer,
) -> node_client::Result<Vec<u8>> {
    program_client::asked(client, caller(key), status, program, request, layer).await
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
    let tools = section(module, abi::section::tools::SECTION)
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
    pub scheme: Option<Scheme>,
    pub network: Option<String>,
    pub expires: Option<u64>,
}

pub async fn consent(
    workspace: &Workspace,
    client: &Client,
    signer: &dyn Signer,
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
    let own = signer.scheme().scheme();
    let unsaid = asked.key.as_ref().map_or(own, |_| Scheme::Ed25519);
    let scheme = asked.scheme.unwrap_or(unsaid);
    let key = asked.key.unwrap_or_else(|| signer.public_key());
    let program = status
        .roles
        .bound(role::IDENTITY)
        .map_err(|refusal| refusal.sentence)?
        .to_owned();
    let identity = program_client::interface(workspace.dir(), client, &program)
        .await
        .sentence()?;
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
    let admission = abi::kernel::identity::Admission {
        network: status.network.into_bytes(),
        scheme,
        key,
        generation,
        account: asked.account,
        expires_at,
    };
    Ok(signed(signer, &admission))
}

pub fn signed(signer: &dyn Signer, admission: &abi::kernel::identity::Admission) -> Value {
    let proof = signer.sign(
        abi::kernel::identity::CONSENT_NAMESPACE,
        &admission.preimage(),
    );
    json!({
        "key": hex::encode(signer.public_key()),
        "account": admission.account,
        "expires_at": admission.expires_at,
        "proof": hex::encode(proof),
    })
}

#[cfg(test)]
mod tests {
    use abi::{Outcome, Receipt, Scheme};
    use borsh_json::Interface;
    use commonware_cryptography::{Signer as _, ed25519};
    use serde_json::{Value, json};

    use super::{Sent, signed};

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
        let admission = abi::kernel::identity::Admission {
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
                abi::kernel::identity::CONSENT_NAMESPACE,
                preimage,
                &proof,
            )
        };
        assert!(verifies(&admission.preimage()));
        let elsewhere = abi::kernel::identity::Admission {
            network: b"duckpond".to_vec(),
            ..admission
        };
        assert!(!verifies(&elsewhere.preimage()));
    }
}
