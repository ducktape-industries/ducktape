//! A program spoken to in JSON for the command line and `ducktape mcp`: program-client under this
//! binary's own name and workspace, what each op's outcome says, an AddKey consent signed over
//! identity's own admission, and the op that makes a key an account.
use abi::{BlobId, Outcome, Receipt, Scheme, role};
use borsh_json::Interface;
use borsh_json::tools::Described;
use host::Layer;
use keyscheme::Signer;
use node::{Frame, Preconfirm};
use node_seal::invite::Invite;
use noded::wire::{Status, Submitted, TxEnd};
use noded::{Client, Workspace};
use program_client::{Caller, Section, carried, keep, kept, schema_of, schemas};
pub use program_client::{guide, reply, unknown};
use serde_json::{Map, Value, json};

use crate::{Sentence as _, under_way};

const TOOLS: &str = node_home::names::TOOLS;
const UNTOLD: &[u8] = b"{}";
const TOLD_BY: [&str; 2] = [borsh_json::SECTION, abi::section::tools::SECTION];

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
    let wanted: Vec<(BlobId, &str)> = programs
        .iter()
        .zip(&kept)
        .filter(|(_, kept)| kept.is_none())
        .flat_map(|((_, code), _)| TOLD_BY.map(|section| (*code, section)))
        .collect();
    let fetched = match wanted.is_empty() {
        true => Vec::new(),
        false => program_client::sections(client, &wanted).await.sentence()?,
    };
    let mut fetched = fetched.into_iter();
    let mut next = || fetched.next().unwrap_or(Section::NoBlob);
    let mut read = Vec::with_capacity(programs.len());
    for ((program, code), kept) in programs.into_iter().zip(kept) {
        let told = match kept {
            Some(code) => Ok(code),
            None => sections_of(&program, &code, TOLD_BY.map(|_| next()))
                .inspect(|sections| {
                    let _ = keep(&schemas, &code, &sections.schema);
                    let _ = keep(&tools, &code, &sections.tools);
                })
                .map(|sections| sections.read(&program)),
        };
        read.push((program, told));
    }
    Ok(read)
}

fn sections_of(
    program: &str,
    code: &BlobId,
    [schema, tools]: [Section; 2],
) -> Result<Sections, String> {
    let schema = schema_of(program, code, schema)?;
    let tools = carried(program, code, tools)?.unwrap_or_else(|| UNTOLD.to_vec());
    Ok(Sections { schema, tools })
}

pub fn given(words: &str, what: &str) -> Result<Value, String> {
    match words {
        "-" => {
            let read = std::io::read_to_string(std::io::stdin());
            parse(&read.sentence()?, what)
        }
        json => parse(json, what),
    }
}

fn parse(text: &str, what: &str) -> Result<Value, String> {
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
        let landed = client.land(frame).await;
        self.over(client, frame, landed).await
    }

    pub async fn preconfirm_land(&self, client: &Client, frame: &Frame) -> Result<Value, String> {
        let pooled = client.pool(frame, Preconfirm::On).await.sentence()?;
        let predicted = self.predicted(pooled.prediction)?;
        let landed = client.landed(frame, pooled.heads).await;
        let mut landed = self.over(client, frame, landed).await?;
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
        let landed = client.land_played(body).await;
        self.over(client, &frame, landed).await
    }

    async fn over(
        &self,
        client: &Client,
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
        let id = frame.body.submission().id();
        let end = under_way::end(client, id, height, &receipt).await?;
        self.landed(height, &hex::encode(id), receipt, end)
    }

    /// The receipt of an op that goes on past its block says only that it began, so such an op is told
    /// as under way, or by its end where that has come by now.
    fn landed(
        &self,
        height: u64,
        id: &str,
        receipt: Receipt,
        end: Option<TxEnd>,
    ) -> Result<Value, String> {
        let (at, outcome) = match end {
            None => {
                return self
                    .told(receipt, "landed", json!(height))
                    .map_err(|why| format!("landed {height} {why}"));
            }
            Some(TxEnd::Waits) => {
                let under_way = under_way::by_command(id);
                return Ok(json!({ "landed": height, "id": id, "under_way": under_way }));
            }
            Some(TxEnd::Ended { height, outcome }) => (height, outcome),
        };
        let over = Receipt { outcome, ..receipt };
        let mut told = self
            .told(over, "landed", json!(height))
            .map_err(|why| format!("landed {height} ended {at} {why}"))?;
        told["ended"] = json!(at);
        Ok(told)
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

/// The op that makes `signer`'s key an account: by `invite`, or uninvited without one.
pub fn account(signer: &dyn Signer, network: &str, name: &str, invite: Option<Invite>) -> Value {
    let scheme = signer.scheme();
    let Some(invite) = invite else {
        return json!({ "create": { "name": name, "scheme": scheme } });
    };
    let used = abi::kernel::identity::InviteUse {
        network: network.as_bytes().to_vec(),
        scheme: scheme.scheme(),
        key: signer.public_key(),
    };
    json!({
        "create_invited": {
            "name": name,
            "scheme": scheme,
            "invite": hex::encode(invite.key()),
            "proof": hex::encode(invite.proves(&used)),
        }
    })
}

#[cfg(test)]
mod tests {
    use abi::{Outcome, Receipt, Scheme};
    use borsh_json::Interface;
    use commonware_cryptography::{Signer as _, ed25519};
    use noded::wire::TxEnd;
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
    fn an_op_that_goes_on_is_told_as_under_way_or_by_its_end_and_never_by_its_receipt() {
        let interface = ops();
        let payload = abi::encode(&Op::Count { by: 2 });
        let sent = Sent {
            interface: &interface,
            program: "counter",
            payload: &payload,
        };
        let began = || Receipt {
            program: "counter".into(),
            outcome: Outcome::Applied { output: Vec::new() },
            events: Vec::new(),
            nested: Vec::new(),
        };
        let waits = sent.landed(9, "0a", began(), Some(TxEnd::Waits));
        assert_eq!(
            waits.unwrap(),
            json!({ "landed": 9, "id": "0a", "under_way": "the op goes on past its block and can still be refused; `ducktape ended 0a` says how it stands" })
        );
        let ended = |outcome| {
            let height = 12;
            sent.landed(9, "0a", began(), Some(TxEnd::Ended { height, outcome }))
        };
        let output = abi::encode(&5u64);
        assert_eq!(
            ended(Outcome::Applied { output }).unwrap(),
            json!({ "landed": 9, "ended": 12, "ok": true, "returned": 5 })
        );
        let refusal = abi::Refusal::new("trap", "the run spent its fuel");
        assert_eq!(
            ended(Outcome::Rejected(refusal)).unwrap_err(),
            "landed 9 ended 12 rejected trap: the run spent its fuel"
        );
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
    fn an_account_comes_by_an_invite_proven_for_the_key_that_signs() {
        use super::{Invite, account};
        let invite = Invite::mint();
        let signer = ed25519::PrivateKey::from_seed(7);
        let op = account(&signer, "home", "Ada", Some(invite));
        let invited = &op["create_invited"];
        assert_eq!(invited["name"], json!("Ada"));
        assert_eq!(invited["scheme"], json!("ed25519"));
        let bytes = |field: &str| hex::decode(invited[field].as_str().unwrap()).unwrap();
        assert_eq!(bytes("invite"), invite.key());
        let used = abi::kernel::identity::InviteUse {
            network: b"home".to_vec(),
            scheme: Scheme::Ed25519,
            key: signer.public_key().as_ref().to_vec(),
        };
        assert!(keyscheme::KeyScheme::Ed25519.verify(
            &bytes("invite"),
            abi::kernel::identity::INVITE_NAMESPACE,
            &used.preimage(),
            &bytes("proof"),
        ));
        let uninvited = account(&signer, "home", "Ada", None);
        let create = json!({ "create": { "name": "Ada", "scheme": "ed25519" } });
        assert_eq!(uninvited, create);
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
