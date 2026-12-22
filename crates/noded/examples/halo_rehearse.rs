//! A rehearsal's caller: real requests through the network's egress, each carried by the halo node
//! serving it as duckpond's would be, and how each was answered. `awaiter <path>` writes the caller
//! program a founding loads; `drive <node> <case>...` runs the cases and fails on any unanswered.
use abi::chain::Layer;
use abi::kernel::awaits::Answer;
use abi::role::halo::http::{Head, Method, Response};
use abi::{BlobId, Outcome, role};
use blob::contract::{Entry, Query as BlobQuery, Reply as BlobReply};
use commonware_cryptography::{Signer as _, ed25519};
use egress_contract::{DEFAULT_WAIT, Delivery, Op, Request};
use fixture_awaiter::{ANSWERS, Plan};
use futures::StreamExt as _;
use model_wire::{Message, UserBlock};
use node::{Frame, Signing as _};
use noded::Client;

const CALLER: &str = "awaiter";
const USAGE: &str = "halo_rehearse awaiter <path> | halo_rehearse drive <node-url> <case>...\n\
  case: turn:<service>:<model>:<kilobytes>  a harness-wire turn POSTed to <service>/turn\n\
        get:<service>:<target>              a GET of <target> (service http takes a full url)\n\
        post:<service>:<target>:<file>      a POST of the file's bytes to <target>";

struct Case {
    label: String,
    service: String,
    head: Head,
    body: Option<Vec<u8>>,
}

fn turn(service: &str, model: &str, kilobytes: usize) -> Result<Case, String> {
    let filler = "the quick brown fox jumps over the lazy dog ".repeat(kilobytes * 1024 / 44 + 1);
    let text = format!("{filler}\n\nAnswer with the single word ok.");
    let request = model_wire::Request {
        model: model.to_owned(),
        max_tokens: 64,
        messages: vec![Message::User {
            blocks: vec![UserBlock::Text { text }],
        }],
        ..model_wire::Request::default()
    };
    let body = serde_json::to_vec(&request).map_err(|error| error.to_string())?;
    Ok(Case {
        label: format!("turn {service} {model} {} bytes", body.len()),
        service: service.to_owned(),
        head: Head {
            method: Method::Post,
            target: model_wire::TURN.to_owned(),
            headers: vec![("content-type".into(), "application/json".into())],
        },
        body: Some(body),
    })
}

fn case(said: &str) -> Result<Case, String> {
    let mut words = said.splitn(4, ':');
    let kind = words.next().unwrap_or_default();
    let service = words.next().ok_or(USAGE)?;
    let rest = words.collect::<Vec<_>>().join(":");
    match kind {
        "turn" => {
            let (model, kilobytes) = rest.rsplit_once(':').ok_or(USAGE)?;
            let kilobytes = kilobytes.parse().map_err(|_| USAGE.to_owned())?;
            turn(service, model, kilobytes)
        }
        "get" => Ok(Case {
            label: format!("get {service} {rest}"),
            service: service.to_owned(),
            head: Head {
                method: Method::Get,
                target: rest,
                headers: Vec::new(),
            },
            body: None,
        }),
        "post" => {
            let (target, file) = rest.rsplit_once(':').ok_or(USAGE)?;
            let body = std::fs::read(file).map_err(|error| format!("{file}: {error}"))?;
            Ok(Case {
                label: format!("post {service} {target} {} bytes", body.len()),
                service: service.to_owned(),
                head: Head {
                    method: Method::Post,
                    target: target.to_owned(),
                    headers: vec![("content-type".into(), "application/json".into())],
                },
                body: Some(body),
            })
        }
        _ => Err(USAGE.to_owned()),
    }
}

async fn put(client: &Client, key: &ed25519::PrivateKey, body: &[u8]) -> Result<BlobId, String> {
    let framed = blob::frame("part", body).map_err(|error| error.to_string())?;
    let entry = Entry::of(&framed).ok_or("a part that frames to no entry")?;
    let status = client.status().await.map_err(|error| error.to_string())?;
    let blobs = status
        .roles
        .get(role::BLOBS)
        .ok_or("no program fills blobs")?;
    let op = blob::contract::Op::Put {
        blobs: vec![entry.clone()],
    };
    let salt = Some(u64::from_le_bytes(
        entry.id.digest()[..8].try_into().unwrap_or_default(),
    ));
    let anchor = status.anchor();
    let frame = Frame::sign(
        key,
        status.network.as_bytes(),
        anchor,
        salt,
        blobs,
        abi::encode(&op),
    );
    let (_, receipt) = client
        .land_framed(&frame, vec![framed])
        .await
        .map_err(|error| format!("the body's put: {error}"))?;
    match receipt.outcome {
        Outcome::Applied { .. } => Ok(entry.id),
        outcome => Err(format!("the body's put: {outcome:?}")),
    }
}

async fn held(client: &Client, key: &ed25519::PrivateKey, parts: &[BlobId]) -> Result<(), String> {
    let asker = client.clone().asking_as(key.clone());
    let status = client.status().await.map_err(|error| error.to_string())?;
    let blobs = status
        .roles
        .get(role::BLOBS)
        .ok_or("no program fills blobs")?
        .to_string();
    let mut waiting = parts.to_vec();
    let mut deadline = None;
    let mut heads = client.heads().await.map_err(|error| error.to_string())?;
    while let Some(head) = heads.next().await {
        let head = head.map_err(|error| error.to_string())?;
        let mut unheld = Vec::new();
        for part in waiting {
            let asked = abi::encode(&BlobQuery::Held { blob: part });
            let answer = asker
                .ask(Layer::Confirmed, &blobs, asked)
                .await
                .map_err(|error| error.to_string())?;
            match abi::decode(&answer).map_err(|refusal: abi::Refusal| refusal.sentence)? {
                BlobReply::Held(Some(_)) => {}
                BlobReply::Held(None) => unheld.push(part),
                BlobReply::Bundle(_) => return Err("blobs answered Held with a bundle".into()),
            }
        }
        if unheld.is_empty() {
            return Ok(());
        }
        let deadline = *deadline.get_or_insert(head.height + DEFAULT_WAIT);
        if head.height > deadline {
            return Err(format!(
                "{} body parts not held by block {deadline}",
                unheld.len()
            ));
        }
        waiting = unheld;
    }
    Err("the node's heads ended".into())
}

fn answered(answer: &Answer) -> Result<String, String> {
    let bytes = answer
        .as_ref()
        .map_err(|refusal| format!("refused: {refusal:?}"))?;
    let response: Response = abi::decode(bytes).map_err(|error| format!("{error:?}"))?;
    let head: String = String::from_utf8_lossy(&response.body)
        .chars()
        .take(160)
        .collect();
    let line = format!(
        "status {} body {} bytes: {head}",
        response.status,
        response.body.len()
    );
    match (200..300).contains(&response.status) {
        true => Ok(line),
        false => Err(line),
    }
}

async fn drive(node: &str, cases: Vec<Case>) -> Result<bool, String> {
    let client = Client::new(node.to_owned());
    let key = ed25519::PrivateKey::from_seed(909);
    let mut asks = Vec::new();
    let mut parts = Vec::new();
    for case in &cases {
        let body = match &case.body {
            Some(body) => vec![put(&client, &key, body).await?],
            None => Vec::new(),
        };
        let body_parts = body.clone();
        let request = Request::Http {
            service: case.service.clone(),
            head: case.head.clone(),
            body,
        };
        let op = Op::Request {
            request,
            delivery: Delivery::Whole,
            wait: None,
        };
        asks.push(abi::encode(&op));
        parts.extend(body_parts);
    }
    held(&client, &key, &parts).await?;
    let status = client.status().await.map_err(|error| error.to_string())?;
    let egress = status
        .roles
        .get(role::EGRESS)
        .ok_or("no program fills egress")?;
    let plan = Plan {
        target: egress.to_string(),
        acting: None,
        carried: false,
        asks,
        together: true,
        kept: 0,
        fail: false,
    };
    let mut changes = client
        .changes(CALLER)
        .await
        .map_err(|error| error.to_string())?;
    let status = client.status().await.map_err(|error| error.to_string())?;
    let anchor = status.anchor();
    let frame = Frame::sign(
        &key,
        status.network.as_bytes(),
        anchor,
        None,
        CALLER,
        abi::encode(&plan),
    );
    let (height, receipt) = client
        .land(&frame)
        .await
        .map_err(|error| error.to_string())?;
    if !matches!(receipt.outcome, Outcome::Applied { .. }) {
        return Err(format!(
            "the plan was rejected at {height}: {:?}",
            receipt.outcome
        ));
    }
    println!("plan landed at {height}");
    let deadline = height + 2 * DEFAULT_WAIT;
    let mut heads = client.heads().await.map_err(|error| error.to_string())?;
    let answers: Vec<Answer> = loop {
        let change = tokio::select! {
            change = changes.next() => match change {
                Some(Ok(change)) => change,
                Some(Err(error)) => return Err(error.to_string()),
                None => return Err("the caller's changes ended".into()),
            },
            head = heads.next() => match head {
                Some(Ok(head)) if head.height > deadline => {
                    return Err(format!("no answers by block {deadline}, two expiry windows after the plan"));
                }
                Some(Ok(_)) => continue,
                Some(Err(error)) => return Err(error.to_string()),
                None => return Err("the node's heads ended".into()),
            },
        };
        let kept = change
            .writes
            .into_iter()
            .find_map(|(key, value)| (key == ANSWERS).then_some(value).flatten());
        if let Some(kept) = kept {
            break abi::decode(&kept).map_err(|error| format!("{error:?}"))?;
        }
    };
    let mut passed = answers.len() == cases.len();
    for (case, answer) in cases.iter().zip(&answers) {
        match answered(answer) {
            Ok(line) => println!("PASS {}: {line}", case.label),
            Err(line) => {
                passed = false;
                println!("FAIL {}: {line}", case.label);
            }
        }
    }
    Ok(passed)
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ran = match args.first().map(String::as_str) {
        Some("awaiter") => match args.get(1) {
            Some(path) => std::fs::write(path, fixture_wasm::AWAITER)
                .map(|()| true)
                .map_err(|error| error.to_string()),
            None => Err(USAGE.to_owned()),
        },
        Some("drive") if args.len() > 2 => {
            let cases: Result<Vec<Case>, String> =
                args[2..].iter().map(|said| case(said)).collect();
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build();
            match (cases, runtime) {
                (Ok(cases), Ok(runtime)) => runtime.block_on(drive(&args[1], cases)),
                (Err(why), _) => Err(why),
                (_, Err(error)) => Err(error.to_string()),
            }
        }
        _ => Err(USAGE.to_owned()),
    };
    match ran {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::FAILURE,
        Err(why) => {
            eprintln!("{why}");
            std::process::ExitCode::FAILURE
        }
    }
}
